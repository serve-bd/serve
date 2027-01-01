//! What is in a database: queries and tables.

use anyhow::bail;
use clap::Args;
use serde_json::{Value, json};

use super::{at, target};
use crate::{
    api::Json,
    app::App,
    commands::{Output, read_text},
    errors::{ERROR, Exit, Result, usage},
    text::clean_line,
    ui,
};

/// How much of one value a table shows. --json gives all of it.
const MOST_CELL: usize = 200;

/// The argument, or standard input for "-".
pub fn text_or_stdin(typed: &str, what: &str) -> Result<String> {
    if typed != "-" {
        return Ok(typed.to_owned());
    }
    let text = read_text("-")?.trim().to_owned();
    if text.is_empty() { Err(usage(format!("standard input held no {what}"))) } else { Ok(text) }
}

fn cell(v: &Value) -> String {
    let Some(text) = v.as_str() else { return if v.is_null() { ui::out_dim("NULL") } else { v.to_string() } };
    let text = clean_line(&text.replace("\r\n", r"\n").replace('\n', r"\n").replace('\r', r"\r").replace('\t', " "), false);
    if text.chars().count() > MOST_CELL { text.chars().take(MOST_CELL).collect::<String>() + "…" } else { text }
}

/// Run a query and print the result
///
/// Run a query in the database and print the result as a table. The query is SQL for PostgreSQL, MySQL, MariaDB and ClickHouse, and a
/// command for Redis and Valkey (like GET "my key"). For MongoDB it is the Extended JSON of an operation on --collection: a filter for find,
/// count and distinct (with --field), a pipeline for aggregate. - reads the query from standard input.
///
/// Queries run read only unless --write (which needs the right to manage services, and is written to the activity log). They stop after 30
/// seconds, and at most 1000 rows come back. --database picks the database inside the server (the main one by default; for Redis and Valkey a
/// number). The database service is the one named first, --service, or the linked one.
#[derive(Args)]
#[command(
    override_usage = "serve db query [OPTIONS] [DATABASE] <QUERY | ->",
    after_help = "Examples:\n  serve db query \"select id, email from users limit 5\"\n  serve db query postgres \"select count(*) from orders\"\n  cat report.sql | serve db query -\n  serve db query --write \"update users set plan = 'pro' where id = 7\"\n  serve db query cache 'GET \"session:42\"'\n  serve db query mongo --collection users '{\"plan\": \"pro\"}'"
)]
pub struct Query {
    /// The query, and before it the database's name if you like
    #[arg(num_args = 1..=2, required = true, value_name = "QUERY")]
    words: Vec<String>,
    /// The database inside the server (default: the main one)
    #[arg(long, short, value_name = "NAME")]
    database: Option<String>,
    /// Allow the query to change data
    #[arg(long)]
    write: bool,
    /// MongoDB: the collection
    #[arg(long, short, value_name = "NAME")]
    collection: Option<String>,
    /// MongoDB: find (default), count, distinct, aggregate, insert, update or delete
    #[arg(long, value_name = "OPERATION")]
    op: Option<String>,
    /// MongoDB distinct: the field to list the values of
    #[arg(long)]
    field: Option<String>,
    #[command(flatten)]
    out: Output,
}

impl Query {
    pub fn run(mut self, app: &App) -> Result {
        let query = text_or_stdin(&self.words.pop().unwrap_or_default(), "query")?;
        let s = target(app, self.words.pop())?;
        let info = &s["database"];
        let main = if matches!(info.s("engine"), "redis" | "valkey") { "0" } else { info.s("database") };
        let database = self.database.as_deref().filter(|d| !d.is_empty()).unwrap_or(main);
        if database.is_empty() {
            return Err(usage(format!("name the database inside {} with --database", s.s("name"))));
        }
        let mut body = json!({ "database": database, "query": query, "readOnly": !self.write });
        let for_mongo = [("collection", self.collection), ("operation", self.op), ("field", self.field)];
        if info.s("engine") == "mongodb" {
            if for_mongo[0].1.is_none() {
                return Err(usage("a MongoDB query needs --collection"));
            }
            for (key, value) in for_mongo {
                if let Some(v) = value {
                    body[key] = v.into();
                }
            }
        } else if for_mongo.iter().any(|(_, v)| v.is_some()) {
            return Err(usage("--collection, --op and --field are for MongoDB"));
        }
        let r = app.api()?.post(&at(&s, "data/query"), &body)?;
        if self.out.json {
            ui::json(&r)?;
            return if r["error"].is_null() { Ok(()) } else { Err(Exit(ERROR, String::new()).into()) };
        }
        if let Some(e) = r["error"].as_str() {
            bail!("{e}");
        }
        print(&r["result"], r.int("ms"))
    }
}

fn print(r: &Value, ms: i64) -> Result {
    let note = |text: &str| ui::line(&ui::dim(&format!("{text} ({ms} ms)")));
    match r.s("kind") {
        "rows" => {
            let (columns, rows) = (r.texts("columns"), r.list("rows"));
            if !columns.is_empty() {
                let lines = rows.iter().map(|row| row.as_array().into_iter().flatten().map(cell).collect()).collect();
                ui::table(&columns.iter().map(String::as_str).collect::<Vec<_>>(), lines);
            }
            match r["rowCount"].as_i64() {
                Some(n) if columns.is_empty() => note(&format!("{n} rows changed")),
                _ => note(&format!("{} row{}", rows.len(), if rows.len() == 1 { "" } else { "s" })),
            }
            if r.yes("truncated") {
                ui::warn("Only the first rows came back. Narrow the query, or add a limit.");
            }
        }
        "documents" => {
            let all = r.texts("documents");
            all.iter().for_each(|d| ui::out(d));
            note(&format!("{} documents", all.len()));
            if r.yes("truncated") {
                ui::warn("Only the first documents came back. Narrow the filter.");
            }
        }
        "done" => match (r.text("message"), r["affected"].as_i64()) {
            (Some(m), _) => note(m),
            (None, Some(n)) => note(&format!("{n} changed")),
            (None, None) => note("Done"),
        },
        "value" => ui::out(r.s("value")),
        "text" => ui::out(r.s("text")),
        "" => bail!("the server sent no result"),
        _ => return ui::json(r),
    }
    Ok(())
}

/// List the databases and tables of a database
///
/// List the databases on the server, then the tables (or collections) of the main one, or of --database, with estimated row counts and
/// sizes. For Redis and Valkey: the database numbers that hold keys.
#[derive(Args)]
#[command(visible_alias = "ls-tables", after_help = "Examples:\n  serve db tables\n  serve db tables postgres --database analytics\n  serve db tables --json")]
pub struct Tables {
    #[arg(value_name = "DATABASE")]
    name: Option<String>,
    /// List the tables of this database (default: the main one)
    #[arg(long, short, value_name = "NAME")]
    database: Option<String>,
    #[command(flatten)]
    out: Output,
}

impl Tables {
    pub fn run(self, app: &App) -> Result {
        let s = target(app, self.name)?;
        let query: Vec<(&str, String)> = self.database.filter(|d| !d.is_empty()).map(|d| ("database", d)).into_iter().collect();
        let r = app.api()?.get_with(&at(&s, "data"), &query)?;
        if self.out.json {
            return ui::json(&r);
        }
        let (shown, is_kv) = (r.s("database"), r.s("family") == "kv");
        let rows = r.list("databases").iter().map(|d| {
            let size = d["size"].as_i64().map(|n| if is_kv { format!("{n} keys") } else { ui::bytes(n) }).unwrap_or_default();
            vec![d.s("name").into(), size, if d.s("name") == shown && !is_kv { ui::out_dim("listed below") } else { String::new() }]
        });
        ui::table(&["DATABASE", "SIZE", ""], rows.collect());
        if is_kv {
            return Ok(());
        }
        ui::out("");
        if r.list("tables").is_empty() {
            ui::info(&format!("{shown} has no tables."));
            return Ok(());
        }
        let rows = r.list("tables").iter().map(|t| {
            let name = match t.s("schema") {
                "" | "public" => t.s("name").to_owned(),
                other => format!("{other}.{}", t.s("name")),
            };
            vec![name, t.s("kind").into(), t["rows"].as_i64().map(|n| n.to_string()).unwrap_or_default(), t["bytes"].as_i64().map(ui::bytes).unwrap_or_default()]
        });
        let what = format!("{} ({shown})", if r.s("family") == "mongo" { "COLLECTION" } else { "TABLE" });
        ui::table(&[&what, "KIND", "ROWS", "SIZE"], rows.collect());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_values_into_cells() {
        assert_eq!(cell(&json!("a\nb\tc\x1b[2Jd\r\ne")), r"a\nb cd\ne");
        assert_eq!((cell(&Value::Null), cell(&json!(3))), ("NULL".into(), "3".into()));
        assert_eq!(cell(&json!("é".repeat(300))).chars().count(), 201);
    }
}
