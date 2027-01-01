//! PostgreSQL through psql.

use std::{fmt::Write as _, sync::LazyLock};

use regex::Regex;
use serde_json::{Value, json};

use super::{
    Answer, Creds,
    Dialect::Postgres,
    MOST_COUNTED, MOST_ROWS, Page, Rows, SECONDS, Script, Structure, answered, bad, capped, counted, packed, piped, sh,
    text::{csv, split_statements, without_comments},
};
use crate::databases::commands::pg_name;

const SKIP: &str = r"n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\_toast%' AND n.nspname NOT LIKE 'pg\_temp\_%'";

pub(super) fn env(c: &Creds, read_only: bool) -> Vec<String> {
    let only = if read_only { " -c default_transaction_read_only=on" } else { "" };
    vec![
        format!("export PGPASSWORD={}", sh(&c.password)),
        "export PGCLIENTENCODING=UTF8".into(),
        format!("export PGOPTIONS={}", sh(&format!("-c statement_timeout={} -c standard_conforming_strings=on{only}", SECONDS * 1000))),
    ]
}

fn psql(c: &Creds, database: &str, flags: &str) -> String {
    format!("$T psql -X -q -v ON_ERROR_STOP=1 -v SHOW_ALL_RESULTS=off {flags} -U {} -d {}", sh(&c.username), sh(&pg_name(database)))
}

/// Lines on psql's input: one argument holds at most 128 KB. psql runs commands of its own and fills in
/// :variables there, so only SQL made here goes in, never a person's text. `single`: in one transaction.
pub(super) fn on_input(c: &Creds, database: &str, flags: &str, lines: &[String], single: bool) -> String {
    format!("{} | {}{} -f -", piped(&format!("{}\n", lines.join("\n"))), psql(c, database, flags), if single { " -1" } else { "" })
}

/// A shell variable with a text in it: one word between double quotes.
fn var(name: &str, text: &str) -> String {
    format!("{name}=$({})", piped(text))
}

/// A statement that prints one JSON value.
fn as_json(c: &Creds, database: &str, sql: &str) -> Vec<String> {
    let mut out = env(c, true);
    out.extend([var("S", sql), format!("{} -c \"$S\"", psql(c, database, "-At"))]);
    out
}

pub fn overview(c: &Creds, database: &str) -> Vec<String> {
    as_json(
        c,
        database,
        &format!(
            "SELECT json_build_object(
  'databases', (SELECT coalesce(json_agg(json_build_object('name', datname, 'size', pg_database_size(oid)) ORDER BY datname), '[]') FROM pg_database WHERE datallowconn AND NOT datistemplate AND has_database_privilege(oid, 'CONNECT')),
  'schemas', (SELECT coalesce(json_agg(n.nspname ORDER BY n.nspname), '[]') FROM pg_namespace n WHERE {SKIP}),
  'tables', (SELECT coalesce(json_agg(t ORDER BY t.schema, t.name), '[]') FROM (
    SELECT n.nspname AS schema, c.relname AS name, c.relkind AS kind, CASE WHEN c.reltuples < 0 THEN NULL ELSE c.reltuples::bigint END AS rows, pg_total_relation_size(c.oid) AS bytes
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND NOT c.relispartition AND {SKIP}
    ORDER BY n.nspname, c.relname LIMIT 5000) t)
)"
        ),
    )
}

pub fn read_overview(stdout: &str, database: &str) -> anyhow::Result<Value> {
    let mut j: Value = serde_json::from_str(stdout)?;
    for t in j["tables"].as_array_mut().into_iter().flatten() {
        let kind = match t["kind"].as_str().unwrap_or_default() {
            "r" | "p" => "table",
            "v" => "view",
            "m" => "materialized view",
            "f" => "foreign table",
            _ => continue,
        };
        t["kind"] = json!(kind);
    }
    Ok(json!({ "databases": j["databases"], "database": database, "schemas": j["schemas"], "tables": j["tables"] }))
}

pub fn structure(c: &Creds, database: &str, schema: &str, table: &str) -> Script {
    let table = format!(
        "(SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relname = {})",
        Postgres.value(schema)?,
        Postgres.value(table)?
    );
    Ok(as_json(
        c,
        database,
        &format!(
            "SELECT json_build_object(
  'found', EXISTS {table},
  'columns', (SELECT coalesce(json_agg(json_build_object('name', a.attname, 'type', format_type(a.atttypid, a.atttypmod), 'nullable', NOT a.attnotnull, 'default', pg_get_expr(d.adbin, d.adrelid), 'primaryKey', coalesce(a.attnum = ANY(pk.conkey), false)) ORDER BY a.attnum), '[]')
    FROM pg_attribute a
    LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
    LEFT JOIN pg_constraint pk ON pk.conrelid = a.attrelid AND pk.contype = 'p'
    WHERE a.attrelid = {table} AND a.attnum > 0 AND NOT a.attisdropped),
  'indexes', (SELECT coalesce(json_agg(json_build_object('name', i.relname, 'definition', pg_get_indexdef(x.indexrelid), 'unique', x.indisunique, 'primary', x.indisprimary) ORDER BY x.indisprimary DESC, i.relname), '[]')
    FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid WHERE x.indrelid = {table})
)"
        ),
    ))
}

pub fn read_structure(stdout: &str) -> anyhow::Result<Option<Structure>> {
    let j: Value = serde_json::from_str(stdout)?;
    if j["found"] != true {
        return Ok(None);
    }
    Ok(Some(serde_json::from_value(json!({ "columns": j["columns"], "indexes": j["indexes"] }))?))
}

fn table_flags(null: &str) -> String {
    format!("--csv -P {}", sh(&format!("null={null}")))
}

/// The count, then the page.
pub fn rows(c: &Creds, p: &Page<'_>, null: &str) -> Script {
    let from = format!("{}.{}{}", Postgres.name(p.schema)?, Postgres.name(p.table)?, p.condition(Postgres)?);
    let mut out = env(c, true);
    out.extend([
        var("C", &format!("SELECT count(*) AS serve_total FROM (SELECT 1 FROM {from} LIMIT {}) serve_c", MOST_COUNTED + 1)),
        var("R", &format!("SELECT * FROM {from}{} {}", p.sorted(Postgres)?, p.range())),
        format!("{} -c 'BEGIN READ ONLY' -c \"$C\" -c \"$R\" -c 'ROLLBACK'", psql(c, p.database, &table_flags(null))),
    ]);
    Ok(out)
}

pub fn read_rows(stdout: &str, null: &str, truncated: bool) -> Rows {
    let mut parts = stdout.splitn(3, '\n');
    let (_, count, rest) = (parts.next(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    let (mut records, whole) = csv(rest, null);
    let columns = if records.is_empty() { Vec::new() } else { records.remove(0) };
    let (total, total_capped) = counted(count.trim().parse().ok());
    Rows {
        columns: columns.into_iter().map(Option::unwrap_or_default).collect(),
        rows: records.into_iter().map(|r| r.into_iter().map(capped).collect()).collect(),
        total,
        total_capped,
        truncated: truncated || !whole,
    }
}

pub fn query(c: &Creds, database: &str, sql: &str, read_only: bool, null: &str) -> Script {
    static COPY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^copy\b").expect("the pattern is valid"));
    let statements = split_statements(sql, Postgres);
    if statements.is_empty() {
        return bad("Write a query first.");
    }
    if read_only && statements.len() > 1 {
        return bad("Read only mode runs one statement at a time. Run them one by one, or allow changes.");
    }
    // It reads and writes files and runs programs on the server, also in a transaction that only reads.
    if read_only && COPY.is_match(without_comments(&statements[0])) {
        return bad("COPY is not available in read only mode. Use SELECT to read rows.");
    }
    if sql.trim().starts_with('\\') {
        return bad("psql commands (like \\d) are not available here. Write SQL instead.");
    }
    // A large result comes in parts then; psql can do that for one statement only.
    let mut flags = table_flags(null);
    if statements.len() == 1 {
        let _ = write!(flags, " -v FETCH_COUNT={}", MOST_ROWS + 1);
    }
    // \gexec sends the text to the server as one query without psql reading it: no commands, no :variables. Not
    // quiet meanwhile, so a statement without rows prints its tag (UPDATE 3), the only count there is.
    let mut lines = Vec::new();
    if read_only {
        lines.push("BEGIN READ ONLY;".to_owned());
    }
    lines.extend([
        "\\set QUIET off".into(),
        format!("SELECT convert_from(decode('{}', 'base64'), 'UTF8') \\gexec", packed(sql.trim())),
        "\\set QUIET on".into(),
        "\\echo SERVE_DONE".into(),
    ]);
    if read_only {
        lines.push("ROLLBACK;".into());
    }
    let mut out = env(c, read_only);
    out.push(on_input(c, database, &flags, &lines, false));
    Ok(out)
}

pub fn read_query(stdout: &str, null: &str, truncated: bool) -> Answer {
    /// CREATE TABLE, UPDATE 3, INSERT 0 2.
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z]+(?: [A-Z]+)*((?: \d+)*)\n?$").expect("the pattern is valid"));
    let end = stdout.strip_suffix('\n').unwrap_or(stdout);
    let table = end.strip_suffix("SERVE_DONE").filter(|t| t.is_empty() || t.ends_with('\n'));
    let is_done = table.is_some();
    let table = table.unwrap_or(stdout);
    if is_done {
        // ponytail: a result without rows whose one column is named like a tag ("CREATE TABLE") reads as done.
        let tag = TAG.captures(table);
        if table.trim().is_empty() || tag.is_some() {
            let affected = tag.and_then(|t| t[1].split(' ').next_back()?.parse().ok());
            return Answer::Done { affected, message: None };
        }
    }
    let (mut records, whole) = csv(table, null);
    let columns = if records.is_empty() { Vec::new() } else { records.remove(0) };
    answered(columns.into_iter().map(Option::unwrap_or_default).collect(), records, whole && is_done && !truncated)
}
