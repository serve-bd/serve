//! MySQL and MariaDB through their client.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{
    Answer, Column, Creds,
    Dialect::My,
    Index, MOST_COUNTED, MOST_ROWS, Page, Rows, SECONDS, Script, Structure, answered, bad, capped, counted, number, packed, piped, sh,
    text::{split_statements, xml},
};

/// What comes before, and the client itself.
pub(super) fn client(c: &Creds, flags: &str, database: Option<&str>) -> (Vec<String>, String) {
    let e = &c.engine;
    let env = vec![
        format!("export MYSQL_PWD={}", sh(&c.password)),
        // Bytes as 0x…; older clients cannot.
        format!("BH=; {e} --help 2>/dev/null | grep -q -- --binary-as-hex && BH=--binary-as-hex"),
    ];
    let to = database.map(|d| format!(" -D {}", sh(d))).unwrap_or_default();
    (env, format!("$T {e} -uroot --default-character-set=utf8mb4 {flags}{to}"))
}

pub(super) fn limit(c: &Creds) -> String {
    if c.engine == "mysql" { format!("SET SESSION max_execution_time = {};", SECONDS * 1000) } else { format!("SET SESSION max_statement_time = {SECONDS};") }
}

fn with(client: (Vec<String>, String), command: impl FnOnce(&str) -> String) -> Vec<String> {
    let (mut out, cli) = client;
    out.push(command(&cli));
    out
}

fn as_json(c: &Creds, sql: &str) -> Vec<String> {
    // MariaDB's lists of JSON stop at this length. MySQL keeps counts and sizes for a day: a table that was seen
    // empty once would show no rows all day.
    let fresh = if c.engine == "mysql" { "SET SESSION information_schema_stats_expiry = 0;\n" } else { "" };
    let text = format!("SET SESSION group_concat_max_len = 67108864;\n{fresh}{}\n{sql}", limit(c));
    with(client(c, "-N -B -r", None), |cli| format!("{} | {cli}", piped(&text)))
}

pub fn overview(c: &Creds, database: &str) -> Script {
    Ok(as_json(
        c,
        &format!(
            "SELECT JSON_OBJECT(
  'databases', (SELECT JSON_ARRAYAGG(JSON_OBJECT('name', s.schema_name, 'size', (SELECT SUM(t.data_length + t.index_length) FROM information_schema.tables t WHERE t.table_schema = s.schema_name))) FROM information_schema.schemata s WHERE s.schema_name NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')),
  'tables', (SELECT JSON_ARRAYAGG(JSON_OBJECT('name', table_name, 'kind', table_type, 'rows', table_rows, 'bytes', data_length + index_length)) FROM information_schema.tables WHERE table_schema = {})
);",
            My.value(database)?
        ),
    ))
}

fn by_name(list: &Value) -> Vec<Value> {
    let mut all = list.as_array().cloned().unwrap_or_default();
    all.sort_by_key(|v| v["name"].as_str().unwrap_or_default().to_lowercase());
    all
}

pub fn read_overview(stdout: &str, database: &str) -> anyhow::Result<Value> {
    let text = stdout.trim();
    let j: Value = serde_json::from_str(if text.is_empty() { "{}" } else { text })?;
    let databases: Vec<Value> = by_name(&j["databases"]).iter().map(|d| json!({ "name": d["name"], "size": number(&d["size"]) })).collect();
    let tables: Vec<Value> = by_name(&j["tables"])
        .iter()
        .map(|t| {
            let kind = match t["kind"].as_str().unwrap_or_default() {
                "BASE TABLE" => "table".to_owned(),
                "VIEW" | "SYSTEM VIEW" => "view".into(),
                other => other.to_lowercase(),
            };
            json!({ "schema": null, "name": t["name"], "kind": kind, "rows": t["rows"], "bytes": t["bytes"] })
        })
        .collect();
    Ok(json!({ "databases": databases, "database": database, "schemas": [], "tables": tables }))
}

pub fn structure(c: &Creds, database: &str, table: &str) -> Script {
    let of = format!("table_schema = {} AND table_name = {}", My.value(database)?, My.value(table)?);
    Ok(as_json(
        c,
        &format!(
            "SELECT JSON_OBJECT(
  'found', (SELECT COUNT(*) FROM information_schema.tables WHERE {of}),
  'columns', (SELECT JSON_ARRAYAGG(JSON_OBJECT('position', ordinal_position, 'name', column_name, 'type', column_type, 'nullable', is_nullable = 'YES', 'default', column_default, 'primaryKey', column_key = 'PRI', 'extra', extra)) FROM information_schema.columns WHERE {of}),
  'indexes', (SELECT JSON_ARRAYAGG(JSON_OBJECT('name', index_name, 'unique', non_unique = 0, 'seq', seq_in_index, 'column', column_name, 'sub', sub_part, 'type', index_type)) FROM information_schema.statistics WHERE {of})
);"
        ),
    ))
}

/// MariaDB says 1 for true.
fn is_on(v: &Value) -> bool {
    v == true || v.as_i64().is_some_and(|n| n != 0)
}

pub fn read_structure(stdout: &str) -> anyhow::Result<Option<Structure>> {
    let j: Value = serde_json::from_str(stdout.trim())?;
    if !is_on(&j["found"]) {
        return Ok(None);
    }
    let text = |v: &Value| v.as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    let mut columns = j["columns"].as_array().cloned().unwrap_or_default();
    columns.sort_by_key(|c| number(&c["position"]));
    let columns = columns
        .iter()
        .map(|c| {
            let kind = text(&c["type"]).unwrap_or_default();
            Column {
                name: text(&c["name"]).unwrap_or_default(),
                r#type: text(&c["extra"]).map_or(kind.clone(), |e| format!("{kind} {e}")),
                nullable: is_on(&c["nullable"]),
                default: c["default"].as_str().map(str::to_owned),
                primary_key: is_on(&c["primaryKey"]),
            }
        })
        .collect();
    let mut parts: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for p in j["indexes"].as_array().into_iter().flatten() {
        parts.entry(text(&p["name"]).unwrap_or_default()).or_default().push(p);
    }
    let mut indexes: Vec<Index> = parts
        .into_iter()
        .map(|(name, mut parts)| {
            parts.sort_by_key(|p| number(&p["seq"]));
            let one = |p: &&Value| {
                let sub = number(&p["sub"]).filter(|s| *s != 0).map(|s| format!("({s})")).unwrap_or_default();
                format!("{}{sub}", p["column"].as_str().unwrap_or("(expression)"))
            };
            let columns = parts.iter().map(one).collect::<Vec<_>>().join(", ");
            Index { definition: format!("{} ({columns})", text(&parts[0]["type"]).unwrap_or_default()), unique: is_on(&parts[0]["unique"]), primary: name == "PRIMARY", name }
        })
        .collect();
    indexes.sort_by_key(|i| (!i.primary, i.name.to_lowercase()));
    Ok(Some(Structure { columns, indexes }))
}

pub fn rows(c: &Creds, p: &Page<'_>) -> Script {
    let from = format!("{}.{}{}", My.name(p.database)?, My.name(p.table)?, p.condition(My)?);
    let text = [
        limit(c),
        "START TRANSACTION READ ONLY;".into(),
        format!("SELECT COUNT(*) AS serve_total FROM (SELECT 1 FROM {from} LIMIT {}) AS serve_c;", MOST_COUNTED + 1),
        format!("SELECT * FROM {from}{} {};", p.sorted(My)?, p.range()),
        "ROLLBACK;".into(),
    ]
    .join("\n");
    Ok(with(client(c, "--xml --quick $BH", None), |cli| format!("{} | {cli}", piped(&text))))
}

pub fn read_rows(stdout: &str, truncated: bool) -> Rows {
    let mut sets = xml(stdout).into_iter();
    let count = sets.next().and_then(|s| s.rows.into_iter().next()?.into_iter().next()?);
    let page = sets.next();
    let (total, total_capped) = counted(count.and_then(|c| c.parse().ok()));
    let truncated = truncated || page.is_none();
    let (columns, rows) = page.map(|p| (p.columns, p.rows)).unwrap_or_default();
    Rows { columns, rows: rows.into_iter().map(|r| r.into_iter().map(capped).collect()).collect(), total, total_capped, truncated }
}

/// Each statement goes to the server prepared, from packed text: the client never reads it, so there are none of its
/// commands, and the server takes exactly one statement at a time.
pub fn query(c: &Creds, database: &str, sql: &str, read_only: bool, mark: &str) -> Script {
    let statements = split_statements(sql, My);
    if statements.is_empty() {
        return bad("Write a query first.");
    }
    if read_only && statements.len() > 1 {
        return bad("Read only mode runs one statement at a time. Run them one by one, or allow changes.");
    }
    let mut lines = vec![limit(c), format!("SET SESSION sql_select_limit = {};", MOST_ROWS + 1)];
    if read_only {
        // Of the session too: a procedure that commits starts its next transaction the same way.
        lines.extend(["SET SESSION TRANSACTION READ ONLY;".into(), "START TRANSACTION READ ONLY;".into()]);
    }
    for s in statements {
        lines.extend([
            format!("SET @serve_q = CONVERT(FROM_BASE64('{}') USING utf8mb4);", packed(&s)),
            "PREPARE serve_q FROM @serve_q;".into(),
            "EXECUTE serve_q;".into(),
            format!("SELECT ROW_COUNT() AS {mark};"),
            "DEALLOCATE PREPARE serve_q;".into(),
        ]);
    }
    if read_only {
        lines.push("ROLLBACK;".into());
    }
    Ok(with(client(c, "--xml --quick $BH", Some(database)), |cli| format!("printf '%s\\n' {} | {cli}", sh(&lines.join("\n")))))
}

pub fn read_query(stdout: &str, mark: &str, truncated: bool) -> Answer {
    // The rows of the last statement, if it has any, are right before its count.
    let (mut last, mut before, mut affected) = (None, None, None);
    for set in xml(stdout) {
        if set.statement.contains(mark) {
            last = before.take();
            affected = set.rows.first().and_then(|r| r.first()?.as_ref()?.parse::<i64>().ok());
        } else {
            before = Some(set);
        }
    }
    match before.or(last) {
        None => Answer::Done { affected: affected.filter(|a| *a >= 0), message: None },
        Some(set) => {
            let more = set.rows.len() > MOST_ROWS;
            match answered(set.columns, set.rows, true) {
                Answer::Rows { columns, rows, row_count, .. } => Answer::Rows { columns, rows, truncated: truncated || more, row_count },
                other => other,
            }
        }
    }
}
