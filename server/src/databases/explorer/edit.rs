//! Changing rows, each found by its whole primary key.

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde::Deserialize;

use super::{Bad, Cell, Creds, Dialect, Script, bad, is_capped, is_fixed_type, mysql, piped, postgres, units};

#[derive(Debug, Clone, Deserialize)]
pub struct Part {
    pub column: String,
    pub value: String,
}

/// A value as the row showed it, with its column's type: a row that changed since is not overwritten.
#[derive(Debug, Clone, Deserialize)]
pub struct Shown {
    pub value: Cell,
    pub r#type: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CellEdit {
    pub database: String,
    pub schema: Option<String>,
    pub table: String,
    pub key: Vec<Part>,
    pub column: String,
    /// None sets NULL.
    pub value: Cell,
    pub original: Option<Shown>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    pub key: Vec<Part>,
    pub values: IndexMap<String, Cell>,
    #[serde(default)]
    pub original: IndexMap<String, Shown>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Insert {
    pub values: IndexMap<String, Cell>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Delete {
    pub key: Vec<Part>,
    #[serde(default)]
    pub original: IndexMap<String, Shown>,
}

/// Changes of one table that are saved together, or not at all.
#[derive(Debug, Clone, Deserialize)]
pub struct Changes {
    pub database: String,
    pub schema: Option<String>,
    pub table: String,
    pub updates: Vec<Update>,
    pub inserts: Vec<Insert>,
    pub deletes: Vec<Delete>,
}

fn dialect(c: &Creds) -> Dialect {
    if c.engine == "postgres" { Dialect::Postgres } else { Dialect::My }
}

fn value(d: Dialect, v: &Cell) -> Result<String, Bad> {
    v.as_ref().map_or_else(|| Ok("NULL".into()), |v| d.value(v))
}

/// That a row still holds what it showed. Values whose text does not compare are left out: bytes, what was cut, and
/// MySQL's floating numbers, which read back rounded. Long ones compare by their hash: the script stays short.
fn unchanged(d: Dialect, original: &IndexMap<String, Shown>) -> Result<Vec<String>, Bad> {
    static PADDED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(character|char|bpchar)\b").expect("the pattern is valid"));
    let has = |kind: &str, any: &[&str]| any.iter().any(|a| kind.to_lowercase().contains(a));
    let md5 = |v: &str| hex::encode(<md5::Md5 as md5::Digest>::digest(v));
    let mut out = Vec::new();
    for (column, Shown { value, r#type: kind }) in original {
        if is_fixed_type(kind) || is_capped(value) || (d == Dialect::My && has(kind, &["float", "double", "real"])) {
            continue;
        }
        let id = d.name(column)?;
        let Some(v) = value else {
            out.push(format!("{id} IS NULL"));
            continue;
        };
        let long = units(v) > 1000;
        out.push(match d {
            // char(n) loses its padding as text.
            Dialect::Postgres if long && !(PADDED.is_match(kind) && !kind.to_lowercase().starts_with("character varying")) => format!("md5({id}::text) = '{}'", md5(v)),
            // These have no =; their text is what was shown.
            Dialect::Postgres if has(kind, &["json", "xml"]) => format!("{id}::text = {}", d.value(v)?),
            Dialect::Postgres => format!("{id} = {}", d.value(v)?),
            _ if long => format!("MD5(CAST({id} AS CHAR)) = '{}'", md5(v)),
            _ if has(kind, &["json"]) => format!("CAST({id} AS CHAR) = {}", d.value(v)?),
            _ => format!("{id} = {}", d.value(v)?),
        });
    }
    Ok(out)
}

fn condition(d: Dialect, key: &[Part], original: &IndexMap<String, Shown>) -> Result<String, Bad> {
    if key.is_empty() {
        return bad("Only rows of a table with a primary key can be changed here.");
    }
    let mut all = key.iter().map(|k| Ok(format!("{} = {}", d.name(&k.column)?, d.value(&k.value)?))).collect::<Result<Vec<_>, Bad>>()?;
    all.extend(unchanged(d, original)?);
    Ok(all.join(" AND "))
}

fn set(d: Dialect, values: &IndexMap<String, Cell>) -> Result<String, Bad> {
    let all = values.iter().map(|(c, v)| Ok(format!("{} = {}", d.name(c)?, value(d, v)?))).collect::<Result<Vec<_>, Bad>>()?;
    Ok(all.join(", "))
}

fn added(d: Dialect, table: &str, values: &IndexMap<String, Cell>) -> Result<String, Bad> {
    let names = values.keys().map(|c| d.name(c)).collect::<Result<Vec<_>, _>>()?.join(", ");
    let own = values.values().map(|v| value(d, v)).collect::<Result<Vec<_>, _>>()?.join(", ");
    Ok(format!("INSERT INTO {table} ({names}) VALUES ({own});"))
}

fn table(d: Dialect, database: &str, schema: Option<&str>, table: &str) -> Result<String, Bad> {
    let first = if d == Dialect::Postgres { schema.unwrap_or("public") } else { database };
    Ok(format!("{}.{}", d.name(first)?, d.name(table)?))
}

fn my_run(c: &Creds, lines: &[String]) -> Vec<String> {
    let (mut out, client) = mysql::client(c, "-N -B -r", None);
    out.push(format!("{} | {client}", piped(&lines.join("\n"))));
    out
}

fn pg_run(c: &Creds, database: &str, lines: &[String], single: bool) -> Vec<String> {
    let mut out = postgres::env(c, false);
    out.push(postgres::on_input(c, database, "-At", lines, single));
    out
}

/// Sets one value of one row. It prints how many rows it found: none means that the row changed or is gone.
pub fn cell(c: &Creds, e: &CellEdit) -> Script {
    let d = dialect(c);
    let original = e.original.iter().map(|o| (e.column.clone(), o.clone())).collect();
    let (table, of) = (table(d, &e.database, e.schema.as_deref(), &e.table)?, condition(d, &e.key, &original)?);
    let set = format!("UPDATE {table} SET {} = {} WHERE {of}", d.name(&e.column)?, value(d, &e.value)?);
    if d == Dialect::Postgres {
        return Ok(pg_run(c, &e.database, &[format!("{set};"), "\\echo SERVE_ROWS :ROW_COUNT".into()], false));
    }
    Ok(my_run(
        c,
        &[
            mysql::limit(c),
            "START TRANSACTION;".into(),
            // Rows that were found, not changed: a value set to what it was counts.
            format!("SELECT CONCAT('SERVE_ROWS ', COUNT(*)) FROM {table} WHERE {of};"),
            format!("{set} LIMIT 1;"),
            "COMMIT;".into(),
        ],
    ))
}

pub fn found_rows(stdout: &str) -> i64 {
    static ROWS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"SERVE_ROWS (\d+)").expect("the pattern is valid"));
    ROWS.captures(stdout).and_then(|m| m[1].parse().ok()).unwrap_or(0)
}

/// All changes in one transaction. A row that is not there any more stops it before anything is saved; the error
/// names it as SERVE_STALE <n>, counted over the updates and then the deletes.
pub fn changes(c: &Creds, ch: &Changes) -> Script {
    let d = dialect(c);
    if ch.updates.is_empty() && ch.inserts.is_empty() && ch.deletes.is_empty() {
        return bad("There are no changes to save.");
    }
    if ch.updates.iter().any(|u| u.values.is_empty()) || ch.inserts.iter().any(|i| i.values.is_empty()) {
        return bad("A change has no values.");
    }
    let table = table(d, &ch.database, ch.schema.as_deref(), &ch.table)?;
    let mut steps: Vec<(String, String)> = Vec::new();
    for u in &ch.updates {
        let of = condition(d, &u.key, &u.original)?;
        steps.push((format!("UPDATE {table} SET {} WHERE {of}", set(d, &u.values)?), of));
    }
    for x in &ch.deletes {
        let of = condition(d, &x.key, &x.original)?;
        steps.push((format!("DELETE FROM {table} WHERE {of}"), of));
    }
    let inserts = ch.inserts.iter().map(|i| added(d, &table, &i.values)).collect::<Result<Vec<_>, _>>()?;
    if d == Dialect::Postgres {
        let checked: Vec<String> = steps.iter().enumerate().map(|(n, (sql, _))| format!("{sql};\n  IF NOT FOUND THEN RAISE EXCEPTION 'SERVE_STALE {}'; END IF;", n + 1)).collect();
        // A sign that no value holds, so that none can end the block.
        let mut tag = "serve".to_owned();
        while checked.iter().any(|x| x.contains(&format!("${tag}$"))) {
            tag = format!("serve_{}", hex::encode(rand::random::<[u8; 4]>()));
        }
        let mut lines = Vec::new();
        if !checked.is_empty() {
            lines.push(format!("DO ${tag}$ BEGIN\n  {}\nEND ${tag}$;", checked.join("\n  ")));
        }
        lines.extend(inserts);
        lines.push("\\echo SERVE_SAVED".into());
        return Ok(pg_run(c, &ch.database, &lines, true));
    }
    let mut lines = vec![mysql::limit(c), "START TRANSACTION;".to_owned()];
    for (n, (sql, of)) in steps.iter().enumerate() {
        let n = n + 1;
        // MySQL has no error on a condition outside of programs. Two rows where one value goes are one: a row that is
        // not there stops the script, and the transaction is undone.
        lines.extend([
            format!("SELECT 'SERVE_STEP {n}';"),
            format!("SELECT IF((SELECT COUNT(*) FROM {table} WHERE {of}) = 1, 'ok', (SELECT 'SERVE_STALE {n}' UNION ALL SELECT 'SERVE_STALE {n}')) INTO @serve_found;"),
            format!("{sql} LIMIT 1;"),
        ]);
    }
    lines.extend(inserts);
    lines.extend(["COMMIT;".into(), "SELECT 'SERVE_SAVED';".into()]);
    Ok(my_run(c, &lines))
}

/// Which change stopped a save.
pub fn stale(engine: &str, output: &str) -> Option<usize> {
    static STALE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"SERVE_STALE (\d+)").expect("the pattern is valid"));
    static STEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"SERVE_STEP (\d+)").expect("the pattern is valid"));
    if let Some(m) = STALE.captures(output) {
        return m[1].parse().ok();
    }
    // MySQL's own error, after the last step it told of.
    (engine != "postgres" && output.contains("ERROR 1242")).then(|| STEP.captures_iter(output).last().and_then(|m| m[1].parse().ok()).unwrap_or(1))
}
