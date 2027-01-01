//! The data page of databases. To look at data is like opening a shell on the database, so it needs that permission;
//! to change it, the one to manage services too.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Failure, Result, told};
use crate::{
    access::{permissions::Permission, session::Member},
    dashboard::Service,
    databases::explorer::{
        Family,
        edit::Part,
        open::{Asked, Cell, Changes, Document, Open, Query, Table},
    },
};

async fn database(call: &Call, writes: bool) -> Result<(Member, Service)> {
    let me = call.member_who_can(Permission::ConsoleAccess).await?;
    if writes {
        me.need(Permission::ServicesManage)?;
    }
    let s = Service::find(call.db(), &me, &call.text(0)?).await?;
    if !s.is_database() || s.database.is_none() {
        return Err(told("Not a database."));
    }
    // A query can run programs in the container (COPY … FROM PROGRAM), so the console's rule counts.
    if s.has_host_access() && !me.is_instance_admin {
        return Err(told("This database has host-level access: only admins of the Root organization can browse it here."));
    }
    Ok((me, s))
}

fn short(text: &str, field: &str, most: usize) -> Result<()> {
    if text.encode_utf16().count() > most { Err(told(format!("{field}: Use at most {most} characters"))) } else { Ok(()) }
}

fn name(text: &str, field: &str) -> Result<()> {
    short(text, field, 1024)
}

fn named(text: &str, field: &str) -> Result<()> {
    if text.is_empty() { Err(told(format!("{field}: This is required"))) } else { name(text, field) }
}

fn check_table(t: &Table) -> Result<()> {
    name(&t.database, "database")?;
    name(t.schema.as_deref().unwrap_or_default(), "schema")?;
    named(&t.table, "table")
}

fn check_key(key: &[Part]) -> Result<()> {
    if !(1..=32).contains(&key.len()) {
        return Err(told("key: Use 1 to 32 columns"));
    }
    key.iter().try_for_each(|k| named(&k.column, "column").and_then(|()| short(&k.value, "value", 10_000)))
}

pub async fn overview(call: &Call) -> Done {
    let (_, s) = database(call, false).await?;
    let wanted: Option<String> = call.arg(1)?;
    name(wanted.as_deref().unwrap_or_default(), "database")?;
    Open::new(&call.app, &s).overview(wanted).await
}

pub async fn structure(call: &Call) -> Done {
    let (_, s) = database(call, false).await?;
    let t: Table = call.arg(1)?;
    check_table(&t)?;
    Open::new(&call.app, &s).structure(&t).await
}

pub async fn rows(call: &Call) -> Done {
    let (_, s) = database(call, false).await?;
    let a: Asked = call.arg(1)?;
    check_table(&a.of)?;
    if a.page > 1_000_000 || a.order.len() > 32 {
        return Err(told("page: That is too far"));
    }
    a.order.iter().map(String::as_str).chain(a.sort.iter().map(|s| s.column.as_str())).try_for_each(|c| named(c, "column"))?;
    if let Some(f) = &a.filter {
        name(&f.column, "column")?;
        short(f.value.as_deref().unwrap_or_default(), "filter", 10_000)?;
    }
    short(a.mongo_sort.as_deref().unwrap_or_default(), "sort", 10_000)?;
    Open::new(&call.app, &s).rows(&a).await
}

pub async fn keys(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        database: String,
        pattern: Option<String>,
        cursor: Option<String>,
    }
    let (_, s) = database(call, false).await?;
    let i: Input = call.arg(1)?;
    let pattern = i.pattern.unwrap_or_else(|| "*".into());
    name(&pattern, "pattern")?;
    Open::new(&call.app, &s).keys(&i.database, &pattern, i.cursor.as_deref().unwrap_or("0")).await
}

pub async fn key(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        database: String,
        key: String,
        at: Option<String>,
    }
    let (_, s) = database(call, false).await?;
    let i: Input = call.arg(1)?;
    if i.key.is_empty() {
        return Err(told("key: This is required"));
    }
    Open::new(&call.app, &s).key(&i.database, &i.key, i.at.as_deref().unwrap_or("0")).await
}

/// The start of a text, on one line.
fn start_of(text: &str, most: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let start: String = line.chars().take(most).collect();
    if start.len() < line.len() { start + "…" } else { start }
}

/// Runs a query: SQL, a Redis command, or a MongoDB operation.
pub async fn query(call: &Call) -> Done {
    let q: Query = call.arg(1)?;
    let (me, s) = database(call, !q.read_only).await?;
    name(&q.database, "database")?;
    name(q.collection.as_deref().unwrap_or_default(), "collection")?;
    name(q.field.as_deref().unwrap_or_default(), "field")?;
    let open = Open::new(&call.app, &s);
    let mark = format!("serve_rc_{}", hex::encode(rand::random::<[u8; 8]>()));
    let body = open.prepared(&q, &mark)?;
    if !q.read_only {
        let on = if open.family == Family::Mongo { format!(" ({} on {})", q.operation(), q.collection.as_deref().unwrap_or_default()) } else { String::new() };
        call.log_on(&me, &s, "database.query", format!("Ran a query that can change data in {}{on}: {}", s.name, start_of(&q.query, 300))).await;
    }
    open.query(&body, &mark).await
}

pub async fn edit_cell(call: &Call) -> Done {
    let (me, s) = database(call, true).await?;
    let e: Cell = call.arg(1)?;
    check_table(&e.of)?;
    check_key(&e.key)?;
    named(&e.column, "column")?;
    Open::new(&call.app, &s).edit(&e).await?;
    let key: Vec<String> = e.key.iter().map(|k| format!("{} = {}", k.column, start_of(&k.value, 60))).collect();
    call.log_on(&me, &s, "database.row-edited", format!("Changed {} of the row {} in {} ({})", e.column, key.join(", "), e.of.table, s.name)).await;
    Ok(Value::Null)
}

pub async fn save_changes(call: &Call) -> Done {
    let (me, s) = database(call, true).await?;
    let c: Changes = call.arg(1)?;
    check_table(&c.of)?;
    c.updates.iter().map(|u| &u.key).chain(c.deletes.iter().map(|d| &d.key)).try_for_each(|k| check_key(k))?;
    c.updates.iter().map(|u| &u.values).chain(c.inserts.iter().map(|i| &i.values)).flat_map(|v| v.keys()).try_for_each(|n| named(n, "column"))?;
    let (updated, inserted, deleted) = (c.updates.len(), c.inserts.len(), c.deletes.len());
    match updated + inserted + deleted {
        0 => return Err(told("There are no changes to save.")),
        501.. => return Err(told("Save at most 500 changes at once.")),
        _ => {}
    }
    let table = c.of.table.clone();
    Open::new(&call.app, &s).save(c).await?;
    let changed = format!("changed {updated} row{}", if updated == 1 { "" } else { "s" });
    let parts = [(updated, changed), (inserted, format!("added {inserted}")), (deleted, format!("deleted {deleted}"))];
    let parts: Vec<String> = parts.into_iter().filter(|(n, _)| *n > 0).map(|(_, said)| said).collect();
    call.log_on(&me, &s, "database.rows-changed", format!("In {table} ({}): {}", s.name, parts.join(", "))).await;
    Ok(json!({ "updated": updated, "inserted": inserted, "deleted": deleted }))
}

pub async fn edit_document(call: &Call) -> Done {
    let (me, s) = database(call, true).await?;
    let d: Document = call.arg(1)?;
    name(&d.database, "database")?;
    named(&d.collection, "collection")?;
    if d.id.is_empty() || d.version.as_deref() == Some("") {
        return Err::<Value, Failure>(told("id: This is required"));
    }
    short(&d.id, "id", 10_000)?;
    short(d.version.as_deref().unwrap_or_default(), "version", 100)?;
    Open::new(&call.app, &s).replace(&d).await?;
    let id: String = d.id.chars().filter(|c| !c.is_whitespace()).take(80).collect();
    call.log_on(&me, &s, "database.document-edited", format!("Changed the document {id} in {} ({})", d.collection, s.name)).await;
    Ok(Value::Null)
}
