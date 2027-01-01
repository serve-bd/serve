//! Copies of services: one, or all of an environment. Nothing is deployed. Custom domains, host ports, backup
//! schedules and database names stay with the original.

use std::collections::HashMap;

use anyhow::{Context, bail};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection};

use super::{free_name, free_slug, without_host_access, without_outside};
use crate::{
    App, Shared,
    actions::services::random_secret,
    common::{
        activity::{self, Entry},
        ids::new_id,
    },
    dashboard::Service,
    databases::copy::settings_of_copy,
    domains,
    worker::queue::{Job, enqueue},
};

/// Who copies, and what they may take along.
#[derive(Clone, Copy, Default)]
pub struct By<'a> {
    pub user_id: Option<&'a str>,
    /// They may see secrets: only then do values keep the rows of other services they may read.
    pub sees_secrets: bool,
    /// They may give a service access to the machine.
    pub host_access: bool,
}

/// What the copy left out, each said once.
#[derive(Default)]
struct Notes(Vec<String>);

impl Notes {
    fn add(&mut self, on: bool, note: impl Into<String>) {
        let note = note.into();
        if on && !self.0.contains(&note) {
            self.0.push(note);
        }
    }
}

fn filled(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => true,
    }
}

fn has_volume(runtime: &Value, kind: &str) -> bool {
    runtime["volumes"].as_array().into_iter().flatten().any(|v| v["kind"] == kind)
}

/// What a copy loses when its maker may not give access to the machine.
fn host_loss(s: &Service) -> Option<String> {
    let r = &s.runtime;
    let lost: Vec<&str> = [
        (has_volume(r, "bind"), "bind mounts"),
        (filled(&r["privileged"]), "privileged mode"),
        (filled(&r["capAdd"]), "added capabilities"),
        (filled(&r["securityOpt"]), "security options"),
        (filled(&r["gpus"]), "GPUs"),
        (filled(&r["devices"]), "devices"),
        (filled(&r["swapLimit"]), "swap"),
        (r["cpuWeight"].as_f64().is_some_and(|w| w > 1024.0), "the CPU weight"),
        (s.compose.as_ref().is_some_and(|c| filled(&c["hostAccess"])), "the compose file's host access"),
    ]
    .into_iter()
    .filter_map(|(on, what)| on.then_some(what))
    .collect();
    (!lost.is_empty()).then(|| format!("Left out of the copy, because only Root admins set them: {}.", lost.join(", ")))
}

/// A row to add: what it takes from the original as it is, and what is its own.
struct Copy<'a> {
    from: &'a Service,
    id: String,
    project_id: &'a str,
    environment_id: &'a str,
    server_id: &'a str,
    name: String,
    slug: String,
    hostname: Option<&'a str>,
    database: Option<Value>,
    preview_database: Option<Value>,
}

impl Copy<'_> {
    /// `one`: a copy of one service, and whether it stays on its server. One of a whole environment starts without
    /// the other servers and the variables of replicas and previews.
    async fn insert(&self, tx: &mut PgConnection, by: By<'_>, one: Option<bool>) -> sqlx::Result<()> {
        let s = self.from;
        let mut source = s.source.clone().filter(Value::is_object);
        if let Some(source) = source.as_mut().filter(|s| s["type"] == "git") {
            // The hook of the repository leads to the original.
            source["webhook"] = Value::Null;
        }
        let mut build = s.build.clone().filter(Value::is_object);
        if let Some(b) = &mut build {
            b["noCacheOnce"] = json!(false);
        }
        let runtime = if by.host_access {
            let mut r = without_outside(&s.runtime);
            r["ports"] = json!([]);
            r
        } else {
            without_host_access(&s.runtime)
        };
        let mut compose = s.compose.clone().filter(Value::is_object);
        if let Some(c) = &mut compose {
            c["hostAccess"] = json!(by.host_access && c["hostAccess"] == true);
            c["subnet"] = Value::Null;
            c["ports"] = json!([]);
        }
        sqlx::query(
            "insert into service (id, project_id, environment_id, server_id, name, slug, hostname, type, icon, status, source, build, runtime, database, compose, proxy, proxy_custom,
               distribution, replica_vars, preview_vars, preview_database, auto_deploy, previews_enabled, webhook_secret)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'idle', $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, false, false, $21)",
        )
        .bind(&self.id)
        .bind(self.project_id)
        .bind(self.environment_id)
        .bind(self.server_id)
        .bind(&self.name)
        .bind(&self.slug)
        .bind(self.hostname)
        .bind(&s.r#type)
        .bind(&s.icon)
        .bind(source)
        .bind(build)
        .bind(runtime)
        .bind(&self.database)
        .bind(compose)
        .bind(&s.proxy)
        .bind(&s.proxy_custom)
        .bind(s.distribution.as_ref().filter(|_| one == Some(true)))
        .bind(s.replica_vars.as_ref().filter(|_| one.is_some()))
        .bind(s.preview_vars.as_ref().filter(|_| one.is_some()))
        .bind(&self.preview_database)
        .bind(random_secret(24))
        .execute(tx)
        .await
        .map(drop)
    }
}

/// The settings of a copied database, and what the copy says about it.
fn database_of(app: &App, s: &Service) -> Option<Value> {
    let cfg = s.database.as_ref().filter(|d| d.is_object())?;
    let mut out = settings_of_copy(app, cfg);
    if cfg["pooler"].is_object() {
        out["pooler"]["password"] = Value::Null;
        out["pooler"]["public"] = Value::Null;
    } else {
        out["pooler"] = Value::Null;
    }
    Some(out)
}

#[derive(FromRow)]
struct Var {
    id: String,
    service_id: String,
    key: String,
    value: String,
    build_time: bool,
    runtime: bool,
    literal: bool,
    multiline: bool,
    borrows: Vec<String>,
}

async fn vars_of(app: &App, services: &[&str]) -> sqlx::Result<Vec<Var>> {
    sqlx::query_as("select id, service_id, key, value, build_time, runtime, literal, multiline, borrows from env_var where service_id = any($1)")
        .bind(services)
        .fetch_all(&app.db)
        .await
}

async fn insert_var(tx: &mut PgConnection, v: &Var) -> sqlx::Result<()> {
    sqlx::query("insert into env_var (id, service_id, key, value, build_time, runtime, literal, multiline, borrows) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)")
        .bind(&v.id)
        .bind(&v.service_id)
        .bind(&v.key)
        .bind(&v.value)
        .bind(v.build_time)
        .bind(v.runtime)
        .bind(v.literal)
        .bind(v.multiline)
        .bind(&v.borrows)
        .execute(tx)
        .await
        .map(drop)
}

#[derive(FromRow)]
struct Domain {
    service_id: String,
    port: Option<i32>,
    compose_service: Option<String>,
    generated: bool,
}

async fn domains_of(app: &App, services: &[&str]) -> sqlx::Result<Vec<Domain>> {
    sqlx::query_as("select service_id, port, compose_service, generated from domain where service_id = any($1) order by created_at").bind(services).fetch_all(&app.db).await
}

async fn insert_domain(tx: &mut PgConnection, service_id: &str, name: &str, https: bool, like: &Domain) -> sqlx::Result<()> {
    sqlx::query(
        "insert into domain (id, service_id, hostname, port, compose_service, https, force_https, generated) values ($1, $2, $3, $4, $5, $6, $6, true) on conflict do nothing",
    )
    .bind(new_id())
    .bind(service_id)
    .bind(name)
    .bind(like.port)
    .bind(&like.compose_service)
    .bind(https)
    .execute(tx)
    .await
    .map(drop)
}

/// What every copy says about its original.
fn note_common(s: &Service, by: By<'_>, notes: &mut Notes) {
    let ports = filled(&s.runtime["ports"]) || s.compose.as_ref().is_some_and(|c| filled(&c["ports"]));
    notes.add(ports, "Published host ports are left out, so they do not clash with the original.");
    if !by.host_access
        && let Some(lost) = host_loss(s)
    {
        notes.add(true, lost);
    }
}

/* One service */

pub struct One<'a> {
    pub environment_id: &'a str,
    pub server_id: &'a str,
    pub name: Option<&'a str>,
    /// Databases: the data too.
    pub data: bool,
}

/// Copies one service into any environment and onto any server.
pub async fn service(app: &Shared, s: &Service, o: One<'_>, by: By<'_>) -> anyhow::Result<Value> {
    if s.parent_service_id.is_some() {
        bail!("Previews cannot be cloned.");
    }
    let db = &app.db;
    let mut notes = Notes::default();
    let name = free_name(db, o.environment_id, o.name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&s.name)).await?;
    let slug = free_slug(db, &name).await?;
    let (project_id, environment): (String, String) =
        sqlx::query_as("select project_id, name from environment where id = $1").bind(o.environment_id).fetch_optional(db).await?.context("Environment not found")?;
    let cfg = s.database();
    notes.add(cfg["replica"]["enabled"] == true, "Read replicas stay with the original.");
    notes.add(filled(&cfg["domain"]), "The database domain stays with the original.");
    notes.add(filled(&cfg["publicPort"]), "The public port is off in the copy, so it does not clash with the original.");
    notes.add(filled(&cfg["backupSchedule"]), "The backup schedule is off in the copy.");
    note_common(s, by, &mut notes);
    notes.add(by.host_access && has_volume(&s.runtime, "bind"), "Bind mounts still point at the same folders on the server.");
    notes.add(s.source()["type"] == "git" && s.auto_deploy, "Deploy on push is off in the copy. Turn it on in Settings → Source.");
    notes.add(s.source()["type"] == "upload", "The copy has no uploaded files yet: run serve deploy for it.");
    let same_server = o.server_id == s.server_id;
    notes.add(!same_server && s.servers().len() > 1, "Extra servers stay with the original: the copy runs on its own server only.");
    let domains = domains_of(app, &[&s.id]).await?;
    notes.add(domains.iter().any(|d| !d.generated), "Custom domains stay with the original.");
    let tasks: i64 = sqlx::query_scalar("select count(*) from scheduled_task where service_id = $1").bind(&s.id).fetch_one(db).await?;
    notes.add(tasks > 0, "Scheduled tasks are copied turned off: turn them on once the copy runs.");

    // Its private name, unless a service there has it.
    let taken: bool =
        sqlx::query_scalar("select exists (select 1 from service where environment_id = $1 and hostname = $2)").bind(o.environment_id).bind(&s.hostname).fetch_one(db).await?;
    let same_environment = o.environment_id == s.environment_id;
    let generated = domains.iter().find(|d| d.generated);
    let host = if generated.is_some() { domains::automatic(app, &slug, o.server_id).await? } else { None };
    let id = new_id();
    let copy = Copy {
        from: s,
        id: id.clone(),
        project_id: &project_id,
        environment_id: o.environment_id,
        server_id: o.server_id,
        name: name.clone(),
        slug,
        hostname: s.hostname.as_deref().filter(|h| !taken && !h.is_empty()),
        database: database_of(app, s),
        // One in another environment is not the copy's to use.
        preview_database: s.preview_database.clone().filter(|_| same_environment),
    };
    let mut tx = db.begin().await?;
    copy.insert(&mut tx, by, Some(same_server)).await?;
    for v in vars_of(app, &[&s.id]).await? {
        let borrows = if by.sees_secrets && same_environment { v.borrows } else { Vec::new() };
        insert_var(&mut tx, &Var { id: new_id(), service_id: id.clone(), borrows, ..v }).await?;
    }
    let all: Vec<(String, String, String, Option<String>, i32)> =
        sqlx::query_as("select name, schedule, command, compose_service, timeout_seconds from scheduled_task where service_id = $1").bind(&s.id).fetch_all(&mut *tx).await?;
    for (name, schedule, command, stack_service, seconds) in all {
        sqlx::query("insert into scheduled_task (id, service_id, name, schedule, command, compose_service, enabled, timeout_seconds) values ($1, $2, $3, $4, $5, $6, false, $7)")
            .bind(new_id())
            .bind(&id)
            .bind(name)
            .bind(schedule)
            .bind(command)
            .bind(stack_service)
            .bind(seconds)
            .execute(&mut *tx)
            .await?;
    }
    if let (Some(like), Some((name, https))) = (generated, &host) {
        insert_domain(&mut tx, &id, name, *https, like).await?;
    }
    sqlx::query("insert into service_tag (service_id, tag_id) select $1, tag_id from service_tag where service_id = $2").bind(&id).bind(&s.id).execute(&mut *tx).await?;
    tx.commit().await?;

    let data = o.data && s.r#type == "database";
    if data {
        copy_data(app, o.environment_id, &[(&s.id, &id)], by.user_id).await?;
    }
    notes.add(!data && s.r#type == "database", "The copy starts empty: its data is not copied.");
    let entry = Entry {
        user_id: by.user_id,
        project_id: Some(&project_id),
        target: Some(("service", &id)),
        action: "service.created",
        message: format!("Cloned {} to {name} in {environment}", s.name),
        ..Entry::default()
    };
    activity::log(db, entry).await;
    Ok(json!({ "id": id, "name": name, "notes": notes.0, "copyingData": data }))
}

/// Leaves the copy of data to a job: databases have to start for it.
async fn copy_data(app: &App, environment_id: &str, pairs: &[(&str, &str)], user_id: Option<&str>) -> sqlx::Result<()> {
    let pairs: Vec<Value> = pairs.iter().map(|(from, to)| json!({ "from": from, "to": to })).collect();
    let payload = json!({ "environmentId": environment_id, "pairs": pairs, "userId": user_id });
    enqueue(&app.db, Job { kind: "environment.copy-data", payload, key: Some(&format!("env-copy:{environment_id}")), ..Job::default() }).await.map(drop)
}

/* An environment */

/// Replaces a name where it stands alone: inside another one it is not it.
fn renamed(text: &str, from: &str, to: &str) -> String {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '-';
    let mut out = String::new();
    let mut at = 0;
    for (i, _) in text.match_indices(from) {
        let end = i + from.len();
        if !text[..i].ends_with(word) && !text[end..].starts_with(word) {
            out += &text[at..i];
            out += to;
            at = end;
        }
    }
    out + &text[at..]
}

/// Points a copied value at the copied services: their names in references and addresses, and passwords that
/// changed.
fn pointed(value: &str, slugs: &[(String, String)], passwords: &[(String, String)]) -> String {
    let mut out = value.to_owned();
    for (from, to) in slugs {
        out = renamed(&out, from, to);
    }
    // A short one could be a part of anything.
    for (from, to) in passwords.iter().filter(|(from, _)| from.len() >= 12) {
        out = out.replace(from.as_str(), to);
    }
    out
}

/// Copies every service of an environment into a new one of the same project, with its variables pointed at the
/// copies.
pub async fn environment(app: &Shared, source_id: &str, name: &str, automatic_names: bool, data: bool, by: By<'_>) -> anyhow::Result<Value> {
    let db = &app.db;
    let (project_id, source_name): (String, String) =
        sqlx::query_as("select project_id, name from environment where id = $1").bind(source_id).fetch_optional(db).await?.context("Environment not found")?;
    let ids: Vec<String> =
        sqlx::query_scalar("select id from service where environment_id = $1 and parent_service_id is null order by created_at").bind(source_id).fetch_all(db).await?;
    let mut services = Vec::new();
    for id in &ids {
        services.extend(Service::load(db, id).await?);
    }
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let (vars, domains) = (vars_of(app, &ids).await?, domains_of(app, &ids).await?);
    let shared: Vec<(String, String)> = sqlx::query_as("select key, value from shared_var where environment_id = $1").bind(source_id).fetch_all(db).await?;

    let environment_id = new_id();
    let mut notes = Notes::default();
    let new_ids: HashMap<&str, String> = services.iter().map(|s| (s.id.as_str(), new_id())).collect();
    let (mut slugs, mut passwords, mut copies) = (Vec::new(), Vec::new(), Vec::new());
    for s in &services {
        let slug = free_slug(db, &s.name).await?;
        slugs.push((s.slug.clone(), slug.clone()));
        let database = database_of(app, s);
        if let (Some(old), Some(new)) = (&s.database, &database) {
            for key in ["password", "token"] {
                let open = |v: &Value| v[key].as_str().filter(|v| !v.is_empty()).and_then(|v| app.cipher.decrypt(v));
                passwords.extend(open(old).zip(open(new)));
            }
        }
        let cfg = s.database();
        notes.add(cfg["replica"]["enabled"] == true, "Read replicas stay with the original environment: add them to the copy if it needs them.");
        notes.add(filled(&cfg["pooler"]["public"]), "The connection pooler of the copy is private: its public port and domain stay with the original.");
        notes.add(filled(&cfg["domain"]), "Database domains stay with the original environment.");
        notes.add(filled(&cfg["publicPort"]), "Public database ports are off in the copy, so they do not clash with the original.");
        notes.add(filled(&cfg["backupSchedule"]), "Backup schedules are off in the copy.");
        note_common(s, by, &mut notes);
        notes.add(by.host_access && has_volume(&s.runtime, "bind"), "Bind mounts still point at the same folders on the server as the original.");
        notes.add(s.source()["type"] == "git" && s.auto_deploy, "Deploy on push is off in the copy. Turn it on in Settings → Source.");
        notes.add(s.source()["type"] == "upload", "Apps deployed from the CLI have no uploaded files in the copy yet: run serve deploy for them.");
        // Previews copy a database: the copy's own, when that was copied too.
        let preview_database = s.preview_database.clone().filter(Value::is_object).and_then(|mut p| {
            p["sourceServiceId"] = json!(new_ids.get(p["sourceServiceId"].as_str()?)?);
            Some(p)
        });
        copies.push(Copy {
            from: s,
            id: new_ids[s.id.as_str()].clone(),
            project_id: &project_id,
            environment_id: &environment_id,
            server_id: &s.server_id,
            name: s.name.clone(),
            slug,
            hostname: s.hostname.as_deref(),
            database,
            preview_database,
        });
    }
    let mut names: Vec<(usize, &Domain, String, bool)> = Vec::new();
    if automatic_names {
        for d in domains.iter().filter(|d| d.generated) {
            let Some(at) = services.iter().position(|s| s.id == d.service_id) else { continue };
            if let Some((name, https)) = domains::automatic(app, &slugs[at].1, &services[at].server_id).await?
                && !names.iter().any(|(_, _, n, _)| *n == name)
            {
                names.push((at, d, name, https));
            }
        }
    }
    notes.add(domains.iter().any(|d| !d.generated), "Custom domains stay with the original environment.");
    let point = |value: &str| {
        let open = app.cipher.decrypt(value).context("A variable cannot be read: the encryption key is another one.")?;
        anyhow::Ok(app.cipher.encrypt(&pointed(&open, &slugs, &passwords)))
    };
    let rows: HashMap<&str, String> = vars.iter().map(|v| (v.id.as_str(), new_id())).collect();

    let mut tx = db.begin().await?;
    sqlx::query("insert into environment (id, project_id, name) values ($1, $2, $3)").bind(&environment_id).bind(&project_id).bind(name).execute(&mut *tx).await?;
    for c in &copies {
        c.insert(&mut tx, by, None).await?;
    }
    for v in &vars {
        let copy = Var {
            id: rows[v.id.as_str()].clone(),
            service_id: new_ids[v.service_id.as_str()].clone(),
            key: v.key.clone(),
            value: if v.literal { v.value.clone() } else { point(&v.value)? },
            build_time: v.build_time,
            runtime: v.runtime,
            literal: v.literal,
            multiline: v.multiline,
            borrows: if by.sees_secrets { v.borrows.iter().filter_map(|b| rows.get(b.as_str()).cloned()).collect() } else { Vec::new() },
        };
        insert_var(&mut tx, &copy).await?;
    }
    for (key, value) in &shared {
        sqlx::query("insert into shared_var (id, environment_id, key, value) values ($1, $2, $3, $4)")
            .bind(new_id())
            .bind(&environment_id)
            .bind(key)
            .bind(point(value)?)
            .execute(&mut *tx)
            .await?;
    }
    for (at, like, name, https) in &names {
        insert_domain(&mut tx, &copies[*at].id, name, *https, like).await?;
    }
    tx.commit().await?;

    let pairs: Vec<(&str, &str)> = copies.iter().filter(|c| data && c.from.r#type == "database").map(|c| (c.from.id.as_str(), c.id.as_str())).collect();
    if !pairs.is_empty() {
        copy_data(app, &environment_id, &pairs, by.user_id).await?;
    }
    notes.add(pairs.is_empty() && services.iter().any(|s| s.r#type == "database"), "Databases start empty. Volumes are not copied.");
    let n = services.len();
    let entry = Entry {
        user_id: by.user_id,
        project_id: Some(&project_id),
        target: Some(("environment", &environment_id)),
        action: "environment.cloned",
        message: format!("Cloned environment {source_name} to {name} ({n} service{})", if n == 1 { "" } else { "s" }),
        ..Entry::default()
    };
    activity::log(db, entry).await;
    let made: Vec<Value> = copies.iter().map(|c| json!({ "id": c.id, "name": c.name, "type": c.from.r#type, "from": c.from.id })).collect();
    Ok(json!({
        "environmentId": environment_id, "services": made, "variables": vars.len(), "sharedVariables": shared.len(), "domains": names.len(), "notes": notes.0,
        "copyingData": !pairs.is_empty(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_point_at_the_copies() {
        let slugs = [("db-1".to_owned(), "db-1-x9".to_owned()), ("web".to_owned(), "web-2".to_owned())];
        let passwords = [("a-long-password".to_owned(), "new".to_owned()), ("short".to_owned(), "no".to_owned())];
        for (from, to) in [
            ("${{db-1.DATABASE_URL}}", "${{db-1-x9.DATABASE_URL}}"),
            ("postgres://u:a-long-password@db-1:5432/short", "postgres://u:new@db-1-x9:5432/short"),
            ("my-web web,web webs", "my-web web-2,web-2 webs"),
            ("db-1", "db-1-x9"),
            ("db-10 xdb-1", "db-10 xdb-1"),
        ] {
            assert_eq!(pointed(from, &slugs, &passwords), to);
        }
    }
}
