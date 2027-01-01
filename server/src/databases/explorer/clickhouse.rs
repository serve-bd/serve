//! ClickHouse through its client, which prints JSON.

use serde_json::{Value, json};

use super::{
    Answer, Column, Creds,
    Dialect::Click,
    Index, MOST_COUNTED, MOST_ROWS, Page, Rows, SECONDS, Script, Structure, answered, bad, capped, counted, number, piped, sh,
    text::{cell, exact},
};

fn run(c: &Creds, database: &str, sql: &str, read_only: bool, limit: bool) -> Vec<String> {
    let most = if limit { format!(" --max_result_rows={} --result_overflow_mode=break", MOST_ROWS + 1) } else { String::new() };
    // 2: it only reads, but settings may still change, this one not.
    let only = if read_only { " --readonly=2" } else { "" };
    vec![format!(
        "{} | $T clickhouse-client -u {} --password {} -d {} --format=JSONCompact --output_format_json_quote_64bit_integers=1 --output_format_json_quote_decimals=1 --output_format_json_quote_64bit_floats=1 --max_execution_time={SECONDS}{most}{only}",
        piped(sql),
        sh(&c.username),
        sh(&c.password),
        sh(database)
    )]
}

pub fn overview(c: &Creds, database: &str) -> Script {
    let sql = format!(
        "SELECT d.name, toString(p.b) FROM system.databases AS d LEFT JOIN (SELECT database, sum(bytes_on_disk) AS b FROM system.parts WHERE active GROUP BY database) AS p ON p.database = d.name WHERE d.name NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') ORDER BY d.name;
SELECT name, engine, toString(total_rows), toString(total_bytes) FROM system.tables WHERE database = {} AND NOT is_temporary AND name NOT LIKE '.inner%' ORDER BY name LIMIT 5000;",
        Click.value(database)?
    );
    Ok(run(c, database, &sql, true, false))
}

#[derive(Default)]
struct Set {
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
    whole: bool,
}

/// One result for each query. Each row has a line of its own, so output that was cut still gives the rows before.
/// None: it is no such output.
fn sets(text: &str) -> Option<Vec<Set>> {
    let mut out = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        if line != "{" {
            return None;
        }
        let mut set = Set::default();
        while let Some(line) = lines.next() {
            match line.trim() {
                _ if line == "}" => {
                    set.whole = true;
                    break;
                }
                "\"meta\":" => {
                    let list: Vec<&str> = lines.by_ref().take_while(|l| l.trim() != "],").collect();
                    let meta: Value = serde_json::from_str(&format!("{}]", list.join("\n"))).ok()?;
                    set.columns = meta.as_array()?.iter().filter_map(|m| m["name"].as_str().map(str::to_owned)).collect();
                }
                "\"data\":" => {
                    lines.next();
                    while let Some(row) = lines.next_if(|l| !matches!(l.trim(), "]," | "]")) {
                        let Ok(Value::Array(row)) = exact(row.trim().trim_end_matches(',')) else { break };
                        set.rows.push(row);
                    }
                }
                _ => {}
            }
        }
        out.push(set);
    }
    Some(out)
}

fn text(v: Option<&Value>) -> String {
    v.and_then(cell).unwrap_or_default()
}

pub fn read_overview(stdout: &str, database: &str) -> Value {
    let mut all = sets(stdout).unwrap_or_default().into_iter();
    let (databases, tables) = (all.next().unwrap_or_default(), all.next().unwrap_or_default());
    let databases: Vec<Value> = databases.rows.iter().map(|r| json!({ "name": text(r.first()), "size": r.get(1).and_then(number) })).collect();
    let tables: Vec<Value> = tables
        .rows
        .iter()
        .map(|r| json!({ "schema": null, "name": text(r.first()), "kind": text(r.get(1)), "rows": r.get(2).and_then(number), "bytes": r.get(3).and_then(number) }))
        .collect();
    json!({ "databases": databases, "database": database, "schemas": [], "tables": tables })
}

pub fn structure(c: &Creds, database: &str, table: &str) -> Script {
    let (d, t) = (Click.value(database)?, Click.value(table)?);
    let sql = format!(
        "SELECT name, type, default_kind, default_expression, is_in_primary_key, is_in_sorting_key FROM system.columns WHERE database = {d} AND table = {t} ORDER BY position;
SELECT engine, primary_key, sorting_key, partition_key FROM system.tables WHERE database = {d} AND name = {t};
SELECT name, type, expr, granularity FROM system.data_skipping_indices WHERE database = {d} AND table = {t} ORDER BY name;"
    );
    Ok(run(c, database, &sql, true, false))
}

pub fn read_structure(stdout: &str) -> Option<Structure> {
    let mut all = sets(stdout).unwrap_or_default().into_iter();
    let (columns, tables, skipping) = (all.next()?, all.next()?, all.next().unwrap_or_default());
    let table = tables.rows.first()?;
    let columns = columns
        .rows
        .iter()
        .map(|r| {
            let (kind, default) = (text(r.get(1)), text(r.get(2)));
            Column {
                name: text(r.first()),
                nullable: kind.starts_with("Nullable("),
                r#type: kind,
                default: (!default.is_empty()).then(|| format!("{default} {}", text(r.get(3)))),
                primary_key: r.get(4).and_then(number) == Some(1),
            }
        })
        .collect();
    let [engine, primary, sorting, partition] = [0, 1, 2, 3].map(|i| text(table.get(i)));
    let index = |name: &str, definition: String, primary| Index { name: name.into(), definition, unique: false, primary };
    let mut indexes = Vec::new();
    if !primary.is_empty() {
        indexes.push(index("Primary key", primary.clone(), true));
    }
    if !sorting.is_empty() && sorting != primary {
        indexes.push(index("Sorting key", sorting, false));
    }
    if !partition.is_empty() {
        indexes.push(index("Partition key", partition, false));
    }
    for r in &skipping.rows {
        indexes.push(index(&text(r.first()), format!("{} ({}) granularity {}", text(r.get(1)), text(r.get(2)), text(r.get(3))), false));
    }
    if indexes.is_empty() && !engine.is_empty() {
        indexes.push(index("Engine", engine, false));
    }
    Some(Structure { columns, indexes })
}

pub fn rows(c: &Creds, p: &Page<'_>) -> Script {
    let from = format!("{}.{}{}", Click.name(p.database)?, Click.name(p.table)?, p.condition(Click)?);
    let sql = format!("SELECT toString(count()) FROM (SELECT 1 FROM {from} LIMIT {});\nSELECT * FROM {from}{} {};", MOST_COUNTED + 1, p.sorted(Click)?, p.range());
    Ok(run(c, p.database, &sql, true, false))
}

pub fn read_rows(stdout: &str, truncated: bool) -> Rows {
    let mut all = sets(stdout).unwrap_or_default().into_iter();
    let count = all.next().and_then(|s| number(s.rows.first()?.first()?));
    let page = all.next().unwrap_or_default();
    let (total, total_capped) = counted(count);
    let rows = page.rows.iter().map(|r| r.iter().map(|v| capped(cell(v))).collect()).collect();
    Rows { columns: page.columns, rows, total, total_capped, truncated: truncated || !page.whole }
}

pub fn query(c: &Creds, database: &str, sql: &str, read_only: bool) -> Script {
    if sql.trim().is_empty() {
        return bad("Write a query first.");
    }
    Ok(run(c, database, sql, read_only, true))
}

pub fn read_query(stdout: &str, truncated: bool) -> Answer {
    if stdout.trim().is_empty() {
        return Answer::Done { affected: None, message: None };
    }
    // A query may choose another format: that is shown as it is.
    let Some(last) = sets(stdout).and_then(|mut s| s.pop()) else { return Answer::Text { text: stdout.into() } };
    let rows = last.rows.iter().map(|r| r.iter().map(cell).collect()).collect::<Vec<_>>();
    let (whole, more) = (last.whole, rows.len() > MOST_ROWS);
    match answered(last.columns, rows, whole) {
        Answer::Rows { columns, rows, row_count, .. } => Answer::Rows { columns, rows, truncated: truncated || !whole || more, row_count },
        other => other,
    }
}
