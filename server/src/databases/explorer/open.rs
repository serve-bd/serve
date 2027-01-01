//! A person looks at the data of a running database, or changes it.

use std::time::{Duration, Instant};

use anyhow::anyhow;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Answer, Bad, Family, Filter, MOST_COUNTED, MOST_OUTPUT, MOST_ROWS, PAGE, Page, SECONDS, Script, Sort, Sql, Structure, clean_error, edit, framed, is_capped, is_fixed_type, kv,
    mongo, unframe,
};
use crate::{
    App,
    actions::{Failure, told},
    dashboard::Service,
    databases::{commands::Creds, container},
    docker::exec::{How, run_with},
};

type Result<T> = std::result::Result<T, Failure>;

impl From<Bad> for Failure {
    fn from(b: Bad) -> Self {
        told(b.0)
    }
}

const TOO_LARGE: &str = "The answer was too large to show. Narrow the filter or use a projection.";

pub struct Open<'a> {
    app: &'a App,
    service: &'a Service,
    creds: Creds,
    pub family: Family,
}

struct Said {
    stdout: String,
    stderr: String,
    code: Option<i64>,
    truncated: bool,
    ms: u128,
}

impl Said {
    fn is_late(&self) -> bool {
        matches!(self.code, Some(124 | 143))
    }

    fn refused(&self, engine: &str) -> Option<String> {
        if self.code == Some(0) {
            return None;
        }
        let why = clean_error(engine, &self.stderr);
        Some(if why.is_empty() { format!("The database refused (exit code {}).", self.code.map_or("unknown".into(), |c| c.to_string())) } else { why })
    }
}

#[derive(Debug, Deserialize)]
pub struct Table {
    pub database: String,
    pub schema: Option<String>,
    pub table: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    #[serde(flatten)]
    pub of: Table,
    #[serde(default)]
    pub page: usize,
    pub sort: Option<Sort>,
    pub filter: Option<Filter>,
    #[serde(default)]
    pub order: Vec<String>,
    /// MongoDB: a filter and a sort as Extended JSON.
    pub mongo_filter: Option<String>,
    pub mongo_sort: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Query {
    pub database: String,
    pub query: String,
    /// On unless turned off: the query runs where it cannot change data.
    #[serde(default = "yes")]
    pub read_only: bool,
    /// MongoDB: the collection, the operation and, for distinct, the field.
    pub collection: Option<String>,
    pub operation: Option<String>,
    pub field: Option<String>,
}

impl Query {
    pub fn operation(&self) -> &str {
        self.operation.as_deref().unwrap_or("find")
    }
}

type Values = IndexMap<String, Option<String>>;

#[derive(Debug, Deserialize)]
pub struct Cell {
    #[serde(flatten)]
    pub of: Table,
    pub key: Vec<edit::Part>,
    pub column: String,
    pub value: Option<String>,
    /// What the row showed: when it holds something else now, nothing is changed.
    #[serde(default, deserialize_with = "crate::actions::given")]
    pub original: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
pub struct Update {
    pub key: Vec<edit::Part>,
    pub values: Values,
    #[serde(default)]
    pub original: Values,
}

#[derive(Debug, Deserialize)]
pub struct Delete {
    pub key: Vec<edit::Part>,
    #[serde(default)]
    pub original: Values,
}

#[derive(Debug, Deserialize)]
pub struct Changes {
    #[serde(flatten)]
    pub of: Table,
    #[serde(default)]
    pub updates: Vec<Update>,
    #[serde(default)]
    pub inserts: Vec<edit::Insert>,
    #[serde(default)]
    pub deletes: Vec<Delete>,
}

#[derive(Debug, Deserialize)]
pub struct Document {
    pub database: String,
    pub collection: String,
    pub id: String,
    pub document: String,
    pub version: Option<String>,
}

fn number(database: &str) -> Result<u8> {
    if database.is_empty() { Ok(0) } else { database.parse().map_err(|_| told("Unknown database number.")) }
}

/// The values a row showed, with the types of their columns. One that was shown cut cannot be changed.
fn typed(original: &Values, s: &Structure, changed: &[&String]) -> Result<IndexMap<String, edit::Shown>> {
    for name in changed {
        if original.get(*name).is_some_and(is_capped) {
            return Err(told(format!("The value of {name} is too long to change here. Change it in the Query tab.")));
        }
    }
    let one = |(name, value): (&String, &Option<String>)| {
        let c = s.columns.iter().find(|c| c.name == *name)?;
        Some((name.clone(), edit::Shown { value: value.clone(), r#type: c.r#type.clone() }))
    };
    Ok(original.iter().filter_map(one).collect())
}

/// That a key names the whole primary key.
fn check_key(s: &Structure, key: &[edit::Part], wrong: &str) -> Result<()> {
    let primary: Vec<_> = s.columns.iter().filter(|c| c.primary_key).collect();
    if primary.is_empty() {
        return Err(told("Only rows of a table with a primary key can be changed here. Use the Query tab."));
    }
    let names: std::collections::BTreeSet<&str> = key.iter().map(|k| k.column.as_str()).collect();
    if names.len() != primary.len() || primary.iter().any(|c| !names.contains(c.name.as_str())) {
        return Err(told(format!("{wrong} does not match the primary key of the table. Refresh the rows.")));
    }
    if primary.iter().any(|c| is_fixed_type(&c.r#type)) {
        return Err(told("Rows with a binary primary key are changed in the Query tab."));
    }
    Ok(())
}

fn check_value(s: &Structure, name: &str, value: Option<&String>, is_new: bool) -> Result<()> {
    let Some(c) = s.columns.iter().find(|c| c.name == name) else { return Err(told(format!("There is no column named {name}."))) };
    if !is_new && c.primary_key {
        return Err(told("Values of the primary key are changed in the Query tab."));
    }
    if is_fixed_type(&c.r#type) {
        return Err(told(format!("Values of type {} are changed in the Query tab.", c.r#type)));
    }
    if value.is_none() && !c.nullable { Err(told(format!("{name} cannot be NULL."))) } else { Ok(()) }
}

impl<'a> Open<'a> {
    pub fn new(app: &'a App, service: &'a Service) -> Self {
        let creds = container::creds(app, service);
        Self { app, service, family: Family::of(&creds.engine), creds }
    }

    /// Runs a script in the container. The password never shows in what comes back.
    async fn run(&self, body: &[String]) -> Result<Said> {
        if self.service.status != "running" {
            return Err(told(format!("{} is not running. Start it to see its data.", self.service.name)));
        }
        let started = Instant::now();
        let work = async {
            let m = self.app.machine(&self.service.server_id).await?;
            let id = container::of(&m.docker, self.service).await?;
            let how = How { limit: Some(Duration::from_secs(SECONDS + 15)), long: true, keep: MOST_OUTPUT * 14 / 10 + 65_536, ..How::default() };
            run_with(&m.docker, &id, &framed(body, SECONDS), how).await
        };
        let out = work.await.map_err(|e| told(format!("Could not reach the database container: {e:#}")))?;
        if out.timed_out {
            return Err(told(format!("The database did not answer within {SECONDS} seconds.")));
        }
        let Some(said) = unframe(&out.text) else {
            let lines: Vec<&str> = out.text.trim().lines().collect();
            let end: String = lines[lines.len().saturating_sub(2)..].join(" ").chars().take(300).collect();
            return Err(told(format!("The database container did not answer as expected: {end}")));
        };
        let hide = |text: String| if self.creds.password.is_empty() { text } else { text.replace(&self.creds.password, "***") };
        Ok(Said { stdout: hide(said.stdout), stderr: hide(said.stderr), code: said.code, truncated: said.truncated, ms: started.elapsed().as_millis() })
    }

    /// Runs a script that must succeed.
    async fn ok(&self, body: Script) -> Result<Said> {
        let said = self.run(&body?).await?;
        if said.is_late() {
            return Err(told(format!("The database did not answer within {SECONDS} seconds.")));
        }
        match said.refused(&self.creds.engine) {
            Some(why) => Err(told(why)),
            None => Ok(said),
        }
    }

    async fn mongo(&self, input: Value) -> Result<Value> {
        let said = self.ok(Ok(mongo::script(&self.creds, input))).await?;
        if said.truncated {
            return Err(told(TOO_LARGE));
        }
        mongo::read(&said.stdout)?.map_err(told)
    }

    fn sql(&self) -> Result<Sql<'_>> {
        if self.family == Family::Sql && ["postgres", "mysql", "mariadb", "clickhouse"].contains(&self.creds.engine.as_str()) {
            Ok(Sql(&self.creds))
        } else {
            Err(told("Not a SQL database."))
        }
    }

    /// The databases, and the tables or collections of one of them.
    pub async fn overview(&self, database: Option<String>) -> Result<Value> {
        let name = database.filter(|d| !d.is_empty());
        let mut found = match self.family {
            Family::KeyValue => {
                let said = self.ok(kv::keyspace(&self.creds)).await?;
                if let kv::Reply::Error(e) = kv::reply(&said.stdout) {
                    return Err(told(e));
                }
                let n = number(&name.unwrap_or_default())?;
                json!({ "databases": kv::read_keyspace(&said.stdout), "database": n.to_string(), "schemas": [], "tables": [] })
            }
            Family::Mongo => {
                let name = name.unwrap_or_else(|| self.creds.database.clone());
                let mut data = self.mongo(json!({ "op": "overview", "db": name })).await?;
                let sorted = |v: &mut Value| {
                    let mut all = v.as_array().cloned().unwrap_or_default();
                    all.sort_by_key(|x| x["name"].as_str().unwrap_or_default().to_lowercase());
                    all
                };
                let databases: Vec<Value> = sorted(&mut data["databases"]).into_iter().filter(|d| d["name"] != "local" && d["name"] != "config").collect();
                let mut tables = sorted(&mut data["tables"]);
                tables.iter_mut().for_each(|t| t["schema"] = Value::Null);
                json!({ "databases": databases, "database": name, "schemas": [], "tables": tables })
            }
            Family::Sql => {
                let (sql, name) = (self.sql()?, name.unwrap_or_else(|| self.creds.database.clone()));
                sql.read_overview(&self.ok(sql.overview(&name)).await?.stdout, &name)?
            }
        };
        found["engine"] = json!(self.creds.engine);
        found["family"] = json!(self.family.id());
        Ok(found)
    }

    async fn table(&self, t: &Table) -> Result<Structure> {
        let sql = self.sql()?;
        let said = self.ok(sql.structure(&t.database, t.schema.as_deref().unwrap_or("public"), &t.table)).await?;
        sql.read_structure(&said.stdout)?.ok_or_else(|| told(format!("There is no table named {}.", t.table)))
    }

    /// Columns and indexes; for MongoDB the fields of its first documents.
    pub async fn structure(&self, t: &Table) -> Result<Value> {
        if self.family != Family::Mongo {
            return Ok(json!(self.table(t).await?));
        }
        let data = self.mongo(json!({ "op": "structure", "db": t.database, "collection": t.table })).await?;
        if data["found"] != true {
            return Err(told(format!("There is no collection named {}.", t.table)));
        }
        let fields = data["fields"].as_object().into_iter().flatten().map(|(name, types)| {
            let types: Vec<&str> = types.as_object().into_iter().flatten().map(|(t, _)| t.as_str()).collect();
            json!({ "name": name, "type": types.join(", "), "nullable": types.contains(&"null"), "default": null, "primaryKey": name == "_id" })
        });
        let indexes = data["indexes"].as_array().into_iter().flatten().map(|i| {
            let is_id = i["name"] == "_id_";
            let key = mongo::readable(i["key"].as_str().unwrap_or_default()).split_whitespace().collect::<Vec<_>>().join(" ");
            json!({ "name": i["name"], "definition": key, "unique": is_id || i["unique"] == true, "primary": is_id })
        });
        Ok(json!({ "columns": fields.collect::<Vec<_>>(), "indexes": indexes.collect::<Vec<_>>() }))
    }

    pub async fn rows(&self, a: &Asked) -> Result<Value> {
        if self.family == Family::Mongo {
            let input =
                json!({ "op": "documents", "db": a.of.database, "collection": a.of.table, "filter": a.mongo_filter, "sort": a.mongo_sort, "skip": a.page * PAGE, "limit": PAGE });
            let data = self.mongo(input).await?;
            let documents: Vec<String> = data["docs"].as_array().into_iter().flatten().map(|d| mongo::readable(d.as_str().unwrap_or_default())).collect();
            let total = data["total"].as_i64().unwrap_or_default();
            return Ok(json!({ "documents": documents, "versions": data["versions"], "total": total.min(MOST_COUNTED), "totalCapped": total > MOST_COUNTED }));
        }
        let (sql, null) = (self.sql()?, format!("SERVE_NULL_{}", hex::encode(rand::random::<[u8; 8]>())));
        let page = Page {
            database: &a.of.database,
            schema: a.of.schema.as_deref().unwrap_or("public"),
            table: &a.of.table,
            page: a.page,
            sort: a.sort.as_ref(),
            order: &a.order,
            filter: a.filter.as_ref(),
        };
        let said = self.ok(sql.rows(&page, &null)).await?;
        Ok(json!(sql.read_rows(&said.stdout, &null, said.truncated)))
    }

    fn need_keys(&self) -> Result<()> {
        if self.family == Family::KeyValue { Ok(()) } else { Err(told("Keys are for Redis and Valkey.")) }
    }

    /// Keys like a pattern, some at a time. The cursor "0" starts, and means the end when it comes back.
    pub async fn keys(&self, database: &str, pattern: &str, cursor: &str) -> Result<Value> {
        self.need_keys()?;
        let said = self.ok(kv::scan(&self.creds, number(database)?, cursor, pattern)).await?;
        kv::read_scan(&said.stdout).map_err(|e| told(e.to_string()))
    }

    pub async fn key(&self, database: &str, key: &str, at: &str) -> Result<Value> {
        self.need_keys()?;
        let said = self.ok(kv::key(&self.creds, number(database)?, &kv::bytes(key), at)).await?;
        kv::read_key(&said.stdout, key).map(|k| json!(k)).map_err(|e| told(e.to_string()))
    }

    /// The commands of a query, after a check that it may run.
    pub fn prepared(&self, q: &Query, mark: &str) -> Result<Vec<String>> {
        match self.family {
            Family::KeyValue => {
                let args = kv::arguments(&q.query)?;
                if let Some(why) = kv::refusal(&args, q.read_only) {
                    return Err(told(why));
                }
                Ok(kv::command(&self.creds, number(&q.database)?, &args)?)
            }
            Family::Mongo => {
                let op = q.operation();
                let Some(collection) = q.collection.as_deref().filter(|c| !c.is_empty()) else { return Err(told("Choose a collection.")) };
                if !mongo::READS.contains(&op) {
                    if !mongo::WRITES.contains(&op) {
                        return Err(told("Unknown operation."));
                    }
                    if q.read_only {
                        return Err(told(format!("{op} changes data, so it is not allowed in read only mode. Allow changes to run it.")));
                    }
                }
                if op == "aggregate" && q.read_only {
                    let text = if q.query.is_empty() { "[]" } else { &q.query };
                    let pipeline: Value = serde_json::from_str(text).map_err(|e| told(format!("The pipeline is not valid JSON: {e}")))?;
                    if mongo::writes(&pipeline) {
                        return Err(told("$out and $merge write to a collection, so they are not allowed in read only mode. Allow changes to use them."));
                    }
                }
                if op == "distinct" && q.field.as_deref().unwrap_or_default().is_empty() {
                    return Err(told("Name the field to list the values of."));
                }
                let input = json!({ "op": op, "db": q.database, "collection": collection, "query": q.query, "field": q.field, "limit": MOST_ROWS, "readOnly": q.read_only });
                Ok(mongo::script(&self.creds, input))
            }
            Family::Sql => Ok(self.sql()?.query(&q.database, &q.query, q.read_only, mark)?),
        }
    }

    /// Runs what `prepared` made. The database's own error is an answer, with the time it took.
    pub async fn query(&self, body: &[String], mark: &str) -> Result<Value> {
        let said = self.run(body).await?;
        let late = said.is_late().then(|| format!("The query did not finish within {SECONDS} seconds."));
        let answer = match late.or_else(|| said.refused(&self.creds.engine)) {
            Some(why) => Err(why),
            None => self.answer(&said, mark)?,
        };
        let (result, error) = answer.map_or_else(|e| (None, Some(e)), |a| (Some(a), None));
        Ok(json!({ "result": result, "error": error, "ms": u64::try_from(said.ms).unwrap_or_default() }))
    }

    fn answer(&self, said: &Said, mark: &str) -> Result<std::result::Result<Answer, String>> {
        Ok(match self.family {
            Family::KeyValue => match kv::reply(&said.stdout) {
                kv::Reply::Error(e) => Err(e),
                kv::Reply::Text(text) => Ok(Answer::Text { text }),
                kv::Reply::Value(v) => Ok(Answer::Value { value: serde_json::to_string_pretty(&v).unwrap_or_default() }),
            },
            Family::Mongo if said.truncated => Err("The answer was too large to show. Narrow the query or use a projection.".into()),
            Family::Mongo => mongo::read(&said.stdout)?.map(|data| {
                if let Some(docs) = data["docs"].as_array() {
                    let documents = docs.iter().map(|d| mongo::readable(d.as_str().unwrap_or_default())).collect();
                    return Answer::Documents { documents, truncated: data["more"] == true };
                }
                if !data["count"].is_null() {
                    return Answer::Value { value: data["count"].to_string() };
                }
                Answer::Done { affected: data["affected"].as_i64(), message: data["message"].as_str().map(str::to_owned) }
            }),
            Family::Sql => Ok(self.sql()?.read_query(&said.stdout, mark, said.truncated)),
        })
    }

    fn can_edit(&self) -> Result<()> {
        self.sql()?;
        if self.creds.engine == "clickhouse" { Err(told("Rows of ClickHouse tables are changed with ALTER TABLE … UPDATE, in the Query tab.")) } else { Ok(()) }
    }

    /// Sets one value of one row, found by its primary key.
    pub async fn edit(&self, e: &Cell) -> Result<()> {
        self.can_edit()?;
        let s = self.table(&e.of).await?;
        check_key(&s, &e.key, "The key")?;
        check_value(&s, &e.column, e.value.as_ref(), false)?;
        let original = e.original.iter().map(|v| (e.column.clone(), v.clone())).collect();
        let shown = typed(&original, &s, &[&e.column])?.swap_remove(&e.column);
        let wanted = edit::CellEdit {
            database: e.of.database.clone(),
            schema: e.of.schema.clone(),
            table: e.of.table.clone(),
            key: e.key.clone(),
            column: e.column.clone(),
            value: e.value.clone(),
            original: shown,
        };
        let said = self.ok(edit::cell(&self.creds, &wanted)).await?;
        if edit::found_rows(&said.stdout) > 0 {
            return Ok(());
        }
        Err(told(if e.original.is_some() {
            "This row changed or went since it was shown. Refresh the rows and try again."
        } else {
            "No row has this key any more. Refresh the rows and try again."
        }))
    }

    /// Saves changes of one table together: all of them, or none when one row changed or went since it was shown.
    pub async fn save(&self, c: Changes) -> Result<()> {
        self.can_edit()?;
        let s = self.table(&c.of).await?;
        for u in &c.updates {
            check_key(&s, &u.key, "A row's key")?;
            u.values.iter().try_for_each(|(n, v)| check_value(&s, n, v.as_ref(), false))?;
        }
        c.deletes.iter().try_for_each(|d| check_key(&s, &d.key, "A row's key"))?;
        for i in &c.inserts {
            i.values.iter().try_for_each(|(n, v)| check_value(&s, n, v.as_ref(), true))?;
        }
        let edits = c.updates.len();
        let updates = c.updates.into_iter().map(|u| {
            let original = typed(&u.original, &s, &u.values.keys().collect::<Vec<_>>())?;
            Ok(edit::Update { key: u.key, values: u.values, original })
        });
        let deletes = c.deletes.into_iter().map(|d| Ok(edit::Delete { original: typed(&d.original, &s, &[])?, key: d.key }));
        let changes = edit::Changes {
            updates: updates.collect::<Result<_>>()?,
            inserts: c.inserts,
            deletes: deletes.collect::<Result<_>>()?,
            database: c.of.database,
            schema: c.of.schema,
            table: c.of.table,
        };
        let said = self.run(&edit::changes(&self.creds, &changes)?).await?;
        if said.is_late() {
            return Err(told(format!("The database did not answer within {SECONDS} seconds. Nothing was saved.")));
        }
        let output = format!("{}\n{}", said.stdout, said.stderr);
        if let Some(n) = edit::stale(&self.creds.engine, &output) {
            let what = if n <= edits { format!("changed row {n}") } else { format!("deleted row {}", n - edits) };
            return Err(told(format!("Nothing was saved: the {what} changed or went since it was shown. Refresh the rows.")));
        }
        if said.code == Some(0) && said.stdout.contains("SERVE_SAVED") {
            return Ok(());
        }
        // MariaDB's client prints the statement first: the line with the error says why.
        let line = output.lines().find(|l| l.strip_prefix("ERROR ").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))).map(str::to_owned);
        let why = line.or_else(|| said.refused(&self.creds.engine)).unwrap_or_else(|| "The database refused (exit code 0).".into());
        Err(told(format!("Nothing was saved. {why}")))
    }

    /// Puts an edited document in the place of the one with its `_id`.
    pub async fn replace(&self, d: &Document) -> Result<()> {
        if self.family != Family::Mongo {
            return Err(told("Documents are for MongoDB."));
        }
        let input = json!({ "op": "replace", "db": d.database, "collection": d.collection, "id": d.id, "version": d.version, "query": d.document, "readOnly": false });
        let data = self.mongo(input).await?;
        if data["stale"] == true {
            return Err(told("This document changed since you loaded it. Reload the documents and make the edit again."));
        }
        match data["affected"].as_i64() {
            None => Err(anyhow!("MongoDB did not say what it changed.").into()),
            Some(0) => Err(told("This document is gone. Refresh the documents.")),
            Some(_) => Ok(()),
        }
    }
}
