//! The data page: commands that read a database from inside its container, and what they print. Nothing a person
//! writes reaches the shell: SQL, filters, names and Redis arguments go packed or in quotes, and names of tables and
//! columns are quoted the way each engine does.

pub mod clickhouse;
pub mod edit;
pub mod kv;
#[cfg(test)]
mod live;
pub mod mongo;
pub mod mysql;
pub mod open;
pub mod postgres;
mod text;

use std::sync::LazyLock;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::commands::Creds;
#[cfg(test)]
use text::split_statements;

/// Rows on a page.
pub const PAGE: usize = 50;
/// Rows a query gives at most.
pub const MOST_ROWS: usize = 1000;
/// Seconds a query may take.
pub const SECONDS: u64 = 30;
/// Bytes kept of what the database says.
pub const MOST_OUTPUT: usize = 4_000_000;
/// Characters kept of one value.
const MOST_CELL: usize = 20_000;
/// Rows counted for a total: counting all of a huge table takes long.
pub const MOST_COUNTED: i64 = 10_000;

/// Something in the request that cannot be: said to the person.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Bad(pub String);

type Script = Result<Vec<String>, Bad>;

fn bad<T>(why: impl Into<String>) -> Result<T, Bad> {
    Err(Bad(why.into()))
}

/// What the page can do with a database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Sql,
    Mongo,
    KeyValue,
}

impl Family {
    pub fn of(engine: &str) -> Self {
        match engine {
            "mongodb" => Self::Mongo,
            "redis" | "valkey" => Self::KeyValue,
            _ => Self::Sql,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::Mongo => "mongo",
            Self::KeyValue => "kv",
        }
    }
}

/* Quoting */

pub use crate::databases::engines::sh;

fn packed(text: &str) -> String {
    STANDARD.encode(text)
}

/// Text on a pipe.
fn piped(text: &str) -> String {
    format!("printf '%s' '{}' | base64 -d", packed(text))
}

fn no_nul(text: &str) -> Result<&str, Bad> {
    if text.contains('\0') { bad("Names and values cannot contain a NUL character.") } else { Ok(text) }
}

/// How an engine writes names and values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Postgres,
    My,
    Click,
}

impl Dialect {
    pub fn name(self, name: &str) -> Result<String, Bad> {
        let name = no_nul(name)?;
        Ok(match self {
            Self::Postgres => format!("\"{}\"", name.replace('"', "\"\"")),
            Self::My => format!("`{}`", name.replace('`', "``")),
            Self::Click => format!("`{}`", name.replace('\\', "\\\\").replace('`', "\\`")),
        })
    }

    pub fn value(self, value: &str) -> Result<String, Bad> {
        let value = no_nul(value)?;
        Ok(match self {
            // With a backslash the kind of text that takes them, right whatever the server is set to.
            Self::Postgres if value.contains('\\') => format!("E'{}'", value.replace('\'', "''").replace('\\', "\\\\")),
            Self::Postgres => format!("'{}'", value.replace('\'', "''")),
            // As hex there are no rules for escapes, and the column's own order counts.
            Self::My => format!("_utf8mb4 X'{}'", hex::encode(value)),
            Self::Click => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")),
        })
    }
}

/* Browsing */

#[derive(Debug, Clone, Deserialize)]
pub struct Filter {
    pub column: String,
    pub op: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Sort {
    pub column: String,
    pub desc: bool,
}

/// A table and which of its rows.
pub struct Page<'a> {
    pub database: &'a str,
    pub schema: &'a str,
    pub table: &'a str,
    pub page: usize,
    pub sort: Option<&'a Sort>,
    /// The order without a sort: the primary key, so that pages stay as they are.
    pub order: &'a [String],
    pub filter: Option<&'a Filter>,
}

impl Page<'_> {
    fn condition(&self, d: Dialect) -> Result<String, Bad> {
        let Some(f) = self.filter else { return Ok(String::new()) };
        let (column, value) = (d.name(&f.column)?, d.value(f.value.as_deref().unwrap_or_default())?);
        let op = match f.op.as_str() {
            "null" => return Ok(format!(" WHERE {column} IS NULL")),
            "notnull" => return Ok(format!(" WHERE {column} IS NOT NULL")),
            "contains" => {
                return Ok(match d {
                    Dialect::Postgres => format!(" WHERE strpos(lower({column}::text), lower({value})) > 0"),
                    Dialect::Click => format!(" WHERE positionCaseInsensitiveUTF8(toString({column}), {value}) > 0"),
                    Dialect::My => format!(" WHERE LOCATE(LOWER({value}), LOWER(CAST({column} AS CHAR))) > 0"),
                });
            }
            "eq" => "=",
            "ne" => "<>",
            "lt" => "<",
            "le" => "<=",
            "gt" => ">",
            "ge" => ">=",
            _ => return bad("Unknown filter."),
        };
        Ok(format!(" WHERE {column} {op} {value}"))
    }

    fn sorted(&self, d: Dialect) -> Result<String, Bad> {
        if let Some(s) = self.sort {
            return Ok(format!(" ORDER BY {} {}", d.name(&s.column)?, if s.desc { "DESC" } else { "ASC" }));
        }
        if self.order.is_empty() {
            return Ok(String::new());
        }
        let names = self.order.iter().map(|c| d.name(c)).collect::<Result<Vec<_>, _>>()?;
        Ok(format!(" ORDER BY {}", names.join(", ")))
    }

    fn range(&self) -> String {
        format!("LIMIT {PAGE} OFFSET {}", self.page * PAGE)
    }
}

/* What comes back */

pub type Cell = Option<String>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Column {
    pub name: String,
    pub r#type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Index {
    pub name: String,
    pub definition: String,
    pub unique: bool,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Structure {
    pub columns: Vec<Column>,
    pub indexes: Vec<Index>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub total: Option<i64>,
    pub total_capped: bool,
    pub truncated: bool,
}

/// A total as it is shown: None when it could not be read, and whether there are more.
fn counted(total: Option<i64>) -> (Option<i64>, bool) {
    (total.map(|t| t.min(MOST_COUNTED)), total.is_some_and(|t| t > MOST_COUNTED))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Answer {
    Rows { columns: Vec<String>, rows: Vec<Vec<Cell>>, truncated: bool, row_count: Option<usize> },
    Documents { documents: Vec<String>, truncated: bool },
    Done { affected: Option<i64>, message: Option<String> },
    Value { value: String },
    Text { text: String },
}

/// Rows of a query, up to the most it gives.
fn answered(columns: Vec<String>, mut rows: Vec<Vec<Cell>>, whole: bool) -> Answer {
    let more = rows.len() > MOST_ROWS;
    let row_count = (whole && !more).then_some(rows.len());
    rows.truncate(MOST_ROWS);
    Answer::Rows { columns, rows, truncated: more || !whole, row_count }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Cuts a long value.
fn capped(cell: Cell) -> Cell {
    cell.map(|v| {
        if v.len() <= MOST_CELL || units(&v) <= MOST_CELL {
            return v;
        }
        let mut left = MOST_CELL;
        let mut out: String = v
            .chars()
            .take_while(|c| {
                let fits = c.len_utf16() <= left;
                left = left.saturating_sub(c.len_utf16());
                fits
            })
            .collect();
        out.push('…');
        out
    })
}

/// A value that was shown cut: only its start is known, so it cannot be written back.
pub fn is_capped(cell: &Cell) -> bool {
    cell.as_ref().is_some_and(|v| v.ends_with('…') && (MOST_CELL..=MOST_CELL + 1).contains(&units(v)))
}

/* Running */

/// Wraps commands so that what they print comes back as it is: output and errors packed, the output cut, then the
/// exit code. `$T` stops a slow query with the request, where the image has the program for it.
pub fn framed(body: &[String], seconds: u64) -> String {
    let file = format!("/tmp/serve-explore-{}", hex::encode(rand::random::<[u8; 8]>()));
    format!(
        r#"T=; command -v timeout >/dev/null 2>&1 && T="timeout {}"
{{
{}
echo $? >{file}.rc; }} 2>{file}.err | head -c {} | base64
echo "SERVE_EXIT $(cat {file}.rc 2>/dev/null)"
head -c 16384 {file}.err 2>/dev/null | base64
rm -f {file}.rc {file}.err"#,
        seconds + 5,
        body.join("\n"),
        MOST_OUTPUT + 1
    )
}

pub struct Said {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i64>,
    pub truncated: bool,
}

/// None: the script did not end.
pub fn unframe(output: &str) -> Option<Said> {
    let lines: Vec<&str> = output.lines().collect();
    let at = lines.iter().position(|l| *l == "SERVE_EXIT" || l.starts_with("SERVE_EXIT "))?;
    let open = |lines: &[&str]| STANDARD.decode(lines.concat().trim()).unwrap_or_default();
    let mut out = open(&lines[..at]);
    let truncated = out.len() > MOST_OUTPUT;
    out.truncate(MOST_OUTPUT);
    Some(Said {
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&open(&lines[at + 1..])).into_owned(),
        code: lines[at]["SERVE_EXIT".len()..].trim().parse().ok(),
        truncated,
    })
}

/// An engine's own error, without what its client puts around it.
pub fn clean_error(engine: &str, stderr: &str) -> String {
    fn cut(text: &str, pattern: &str, with: &str, all: bool) -> String {
        let p = Regex::new(pattern).expect("the pattern is valid");
        if all { p.replace_all(text, with).into_owned() } else { p.replace(text, with).into_owned() }
    }
    let text = stderr.replace('\r', "").trim().to_owned();
    let text = match engine {
        // It names a line of the script, which says nothing to a person.
        "postgres" => cut(&text, r"(?m)^psql:<stdin>:\d+: ", "", true),
        "mysql" | "mariadb" => cut(&text, r"(?m)^ERROR (\d+) \(([0-9A-Z]+)\) at line \d+: ", "ERROR $1 ($2): ", false),
        "clickhouse" => {
            let t = cut(&text, r"(?m)^Received exception from server \(version [^)]*\):\n?", "", false);
            let t = cut(&t, r"(?s)\nStack trace.*$", "", false);
            let t = cut(&t, r"(?ms)^\(query: .*\)$", "", false);
            cut(&t, r"DB::Exception: Received from [^.]*\. DB::Exception: ", "DB::Exception: ", false).trim().to_owned()
        }
        "mongodb" => cut(&text, r"(?m)^Uncaught:?\s*", "", false),
        _ => text,
    };
    text.lines().filter(|l| !l.trim().is_empty()).take(12).collect::<Vec<_>>().join("\n").chars().take(4000).collect()
}

/* The SQL engines together */

/// Values that are not written back as they read: bytes and shapes.
pub fn is_fixed_type(kind: &str) -> bool {
    static FIXED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)blob|binary|^bit\b|geometry|point|polygon|linestring").expect("the pattern is valid"));
    FIXED.is_match(kind)
}

/// The commands of a SQL engine for the page.
pub struct Sql<'a>(pub &'a Creds);

impl Sql<'_> {
    pub fn overview(&self, database: &str) -> Script {
        match self.0.engine.as_str() {
            "postgres" => Ok(postgres::overview(self.0, database)),
            "clickhouse" => clickhouse::overview(self.0, database),
            _ => mysql::overview(self.0, database),
        }
    }

    pub fn structure(&self, database: &str, schema: &str, table: &str) -> Script {
        match self.0.engine.as_str() {
            "postgres" => postgres::structure(self.0, database, schema, table),
            "clickhouse" => clickhouse::structure(self.0, database, table),
            _ => mysql::structure(self.0, database, table),
        }
    }

    /// `null`: how NULL is written, where the output has no sign for it.
    pub fn rows(&self, p: &Page<'_>, null: &str) -> Script {
        match self.0.engine.as_str() {
            "postgres" => postgres::rows(self.0, p, null),
            "clickhouse" => clickhouse::rows(self.0, p),
            _ => mysql::rows(self.0, p),
        }
    }

    pub fn query(&self, database: &str, sql: &str, read_only: bool, mark: &str) -> Script {
        match self.0.engine.as_str() {
            "postgres" => postgres::query(self.0, database, sql, read_only, mark),
            "clickhouse" => clickhouse::query(self.0, database, sql, read_only),
            _ => mysql::query(self.0, database, sql, read_only, mark),
        }
    }

    /// The databases, schemas and tables.
    pub fn read_overview(&self, stdout: &str, database: &str) -> anyhow::Result<Value> {
        match self.0.engine.as_str() {
            "postgres" => postgres::read_overview(stdout, database),
            "clickhouse" => Ok(clickhouse::read_overview(stdout, database)),
            _ => mysql::read_overview(stdout, database),
        }
    }

    /// None: there is no such table.
    pub fn read_structure(&self, stdout: &str) -> anyhow::Result<Option<Structure>> {
        match self.0.engine.as_str() {
            "postgres" => postgres::read_structure(stdout),
            "clickhouse" => Ok(clickhouse::read_structure(stdout)),
            _ => mysql::read_structure(stdout),
        }
    }

    pub fn read_rows(&self, stdout: &str, null: &str, truncated: bool) -> Rows {
        match self.0.engine.as_str() {
            "postgres" => postgres::read_rows(stdout, null, truncated),
            "clickhouse" => clickhouse::read_rows(stdout, truncated),
            _ => mysql::read_rows(stdout, truncated),
        }
    }

    pub fn read_query(&self, stdout: &str, mark: &str, truncated: bool) -> Answer {
        match self.0.engine.as_str() {
            "postgres" => postgres::read_query(stdout, mark, truncated),
            "clickhouse" => clickhouse::read_query(stdout, truncated),
            _ => mysql::read_query(stdout, mark, truncated),
        }
    }
}

/// A number that may come as text.
fn number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_str()?.parse().ok())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn creds(engine: &str, tls: bool) -> Creds {
        Creds { engine: engine.into(), username: "app".into(), password: "pa'ss".into(), database: "shop".into(), tls, ..Creds::default() }
    }

    fn told<T: Serialize>(r: Result<T, Bad>) -> Value {
        r.map_or_else(|e| json!({ "refused": e.0 }), |v| json!(v))
    }

    /// What the Node version of Serve made from the same input.
    #[test]
    fn the_same_as_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../../tests/explorer.json")).unwrap();
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        assert!(cases.len() > 120, "{}", cases.len());
        for c in &cases {
            let kind = c["kind"].as_str().unwrap();
            let own = creds(c["engine"].as_str().unwrap_or("postgres"), c["tls"] == true);
            let (sql, i, out) = (Sql(&own), &c["input"], &c["stdout"]);
            let stdout = out.as_str().unwrap_or_default();
            let cut = c["truncated"] == true;
            let got = match kind {
                "overview" => told(sql.overview(&text(i))),
                "structure" => told(sql.structure("d'b", &text(&i["schema"]), &text(&i["table"]))),
                "rows" => {
                    let sort: Option<Sort> = serde_json::from_value(i["sort"].clone()).unwrap();
                    let filter: Option<Filter> = serde_json::from_value(i["filter"].clone()).unwrap();
                    let order: Vec<String> = serde_json::from_value(i["order"].clone()).unwrap();
                    let page = Page { database: "d`b", schema: "s\"x", table: "t`a\"b\\", page: 2, sort: sort.as_ref(), order: &order, filter: filter.as_ref() };
                    told(sql.rows(&page, "NULLMARK"))
                }
                "query" => told(sql.query("d'b", &text(&i["sql"]), i["readOnly"] == true, "marker1")),
                "split" => json!(split_statements(&text(i), if c["engine"] == "mysql" { Dialect::My } else { Dialect::Postgres })),
                "read-overview" => sql.read_overview(stdout, "shop").unwrap(),
                "read-structure" => json!(sql.read_structure(stdout).unwrap()),
                "read-rows" => json!(sql.read_rows(stdout, "NULLMARK", cut)),
                "read-query" => json!(sql.read_query(stdout, "marker1", cut)),
                "error" => json!(clean_error(&own.engine, stdout)),
                "mongo" => json!(mongo::script(&own, i.clone())),
                "ejson" => json!(mongo::readable(&text(i))),
                "kv-check" => told(kv::arguments(&text(&i["line"])).map(|a| kv::refusal(&a, i["readOnly"] == true))),
                "kv-run" => told(kv::arguments(&text(i)).and_then(|a| kv::command(&own, 3, &a))),
                "kv-scan" => told(kv::scan(&own, 0, &text(&i["cursor"]), &text(&i["pattern"]))),
                "kv-key" => told(kv::key(&own, 0, &kv::bytes(&text(&i["key"])), &text(&i["at"]))),
                "kv-reply" => match kv::reply(stdout) {
                    kv::Reply::Error(e) => json!({ "error": e }),
                    kv::Reply::Value(v) => json!({ "value": v }),
                    kv::Reply::Text(t) => json!({ "text": t }),
                },
                "kv-read-key" => json!(kv::read_key(stdout, "k").unwrap()),
                "kv-read-scan" => kv::read_scan(stdout).unwrap(),
                "keyspace" => kv::read_keyspace(stdout),
                "edit" => told(edit::cell(&own, &serde_json::from_value(i.clone()).unwrap())),
                "changes" => told(edit::changes(&own, &serde_json::from_value(i.clone()).unwrap())),
                "stale" => json!(edit::stale(&own.engine, stdout)),
                _ => panic!("{kind}"),
            };
            assert_eq!(got, c["result"], "{kind} {} {i} {out}", own.engine);
        }
    }

    #[test]
    fn frames() {
        let script = framed(&["printf 'a\\nb'".into(), "echo e >&2".into(), "(exit 3)".into()], 1);
        let out = std::process::Command::new("sh").arg("-c").arg(script).output().unwrap();
        let said = unframe(&String::from_utf8(out.stdout).unwrap()).unwrap();
        assert_eq!((said.stdout.as_str(), said.stderr.as_str(), said.code, said.truncated), ("a\nb", "e\n", Some(3), false));
        assert!(unframe("nothing").is_none());
        let long = capped(Some("é".repeat(MOST_CELL + 5)));
        assert!(is_capped(&long) && !is_capped(&Some("x…".into())) && units(long.as_ref().unwrap()) == MOST_CELL + 1);
    }
}
