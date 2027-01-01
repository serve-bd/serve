//! Copies of a database beside it.

use std::{collections::HashMap, time::Duration};

use anyhow::{Context, bail};

use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    branch_scripts::{self, Scripts, can_clean},
    commands::Creds,
    container, users,
};
use crate::{
    App, Shared,
    common::{
        activity::{self, Entry},
        crypto::{Cipher, sha256_hex},
        ids::new_id,
    },
    dashboard::Service,
    databases::engines::engine,
    deploy::queue::{self as deploys, New},
    docker::exec::{self, How},
    variables::vars::{self, Login, Reach, Vars, database_url, encoded},
    worker::queue::{Job, enqueue},
};

#[derive(Debug, Clone, FromRow)]
pub struct Branch {
    pub id: String,
    pub service_id: String,
    pub name: String,
    pub status: String,
    pub database: String,
    pub username: String,
    pub password: String,
    /// Every database of the server was copied, not only the main one.
    pub all_databases: bool,
    #[sqlx(json)]
    pub extra_databases: Vec<String>,
    pub preview_service_id: Option<String>,
    pub created_by: Option<String>,
    /// Personal data was taken out of the copy.
    pub scrubbed: bool,
    pub source_branch_id: Option<String>,
}

impl Branch {
    pub const SELECT: &str = "select b.id, b.service_id, b.name, b.status, b.database, b.username, b.password, b.all_databases, b.extra_databases, b.preview_service_id, b.created_by, b.scrubbed, b.source_branch_id
      from database_branch b join service s on s.id = b.service_id";

    pub async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{} where b.id = $1", Self::SELECT))).bind(id).fetch_optional(&app.db).await
    }

    pub async fn all_of(app: &App, service_id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{} where b.service_id = $1 order by b.created_at", Self::SELECT))).bind(service_id).fetch_all(&app.db).await
    }

    /// The names of its copies on the server.
    pub fn copies(&self) -> impl Iterator<Item = String> + '_ {
        std::iter::once(self.database.clone()).chain(self.extra_databases.iter().map(|d| copy_name(d, &self.name)))
    }
}

/// The name of the branch a pull request's preview gets.
pub fn preview_name(pr: i32) -> String {
    format!("pr-{pr}")
}

/// How many a database can have: Redis and Valkey have 15 numbers beside the first.
pub fn most(engine: &str) -> usize {
    if is_key_value(engine) { 15 } else { 20 }
}

pub fn are_possible(s: &Service) -> bool {
    s.r#type == "database" && matches!(s.database()["engine"].as_str(), Some("postgres" | "mysql" | "mariadb" | "mongodb" | "clickhouse" | "redis" | "valkey"))
}

/// A name that cannot be used: said to whoever chose it.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BadName(pub String);

/* Making one */

#[derive(Default)]
pub struct Make<'a> {
    pub user_id: Option<&'a str>,
    pub preview: Option<&'a str>,
    pub clean: bool,
    pub from: Option<&'a str>,
    pub all_databases: bool,
}

/// Notes a branch; a job fills it.
pub async fn create(app: &App, s: &Service, name: &str, new: Make<'_>) -> anyhow::Result<Branch> {
    let cfg = s.database();
    let engine = cfg["engine"].as_str().unwrap_or_default();
    if !are_possible(s) {
        bail!("Branches are available for database services.");
    }
    let number = is_key_value(engine);
    let mut database = copy_name(cfg["database"].as_str().unwrap_or_default(), name);
    let username = match engine {
        _ if number => "default".to_owned(),
        // MySQL's names are shorter.
        "mysql" | "mariadb" if database.len() > 32 => format!("{}_{}", &database[..27], &sha256_hex(&database)[..4]),
        _ => database.clone(),
    };
    if !number {
        let taken: bool =
            sqlx::query_scalar("select exists (select 1 from database_user where service_id = $1 and username = $2)").bind(&s.id).bind(&username).fetch_one(&app.db).await?;
        if taken {
            return Err(BadName(format!("The database user {username} uses this name. Choose another branch name.")).into());
        }
        // A copy replaces what has its name.
        if s.status == "running" && users::databases(app, s).await?.contains(&database) {
            return Err(BadName(format!("{} has a database named {database} already. Choose another branch name.", s.name)).into());
        }
    }
    let mut tx = app.db.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve-branch:' || $1))").bind(&s.id).execute(&mut *tx).await?;
    if number {
        let used: Vec<String> = sqlx::query_scalar("select database from database_branch where service_id = $1").bind(&s.id).fetch_all(&mut *tx).await?;
        database = (1..=15).map(|n| n.to_string()).find(|n| !used.contains(n)).context("All 15 database numbers are in use. Delete a branch first.")?;
    }
    let id = new_id();
    let password = if number { String::new() } else { crate::actions::services::random_secret(18) };
    let done = sqlx::query(
        "insert into database_branch (id, service_id, name, database, username, password, created_by, preview_service_id, scrubbed, source_branch_id, all_databases)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(&id)
    .bind(&s.id)
    .bind(name)
    .bind(&database)
    .bind(&username)
    .bind(app.cipher.encrypt(&password))
    .bind(new.user_id)
    .bind(new.preview)
    .bind(new.clean)
    .bind(new.from)
    .bind(new.all_databases)
    .execute(&mut *tx)
    .await;
    match done {
        Err(e) if e.as_database_error().is_some_and(|e| e.is_unique_violation()) => return Err(BadName(format!("A branch named {name} exists already.")).into()),
        done => done?,
    };
    tx.commit().await?;
    Branch::find(app, &id).await?.context("The branch is gone.")
}

/// Leaves the work to a job; one at a time for each database.
pub async fn queue(app: &App, id: &str, op: &str, service_id: &str, preview: Option<Value>) -> sqlx::Result<()> {
    let mut payload = json!({ "branchId": id, "op": op });
    if let Some(p) = preview {
        payload["preview"] = p;
    }
    enqueue(&app.db, Job { kind: "database.branch", payload, key: Some(&format!("branch:{service_id}")), ..Job::default() }).await.map(drop)
}

/// The branches that belong to previews go with them.
pub async fn remove_of_previews(app: &App, previews: &[String]) -> sqlx::Result<()> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("update database_branch set status = 'deleting' where preview_service_id = any($1) returning id, service_id").bind(previews).fetch_all(&app.db).await?;
    for (id, service) in rows {
        queue(app, &id, "delete", &service, None).await?;
    }
    Ok(())
}

/// The branch of a pull request's preview, made or filled again, with its address in the preview's variable. Also
/// whether it was there before.
pub async fn for_preview(app: &App, preview_id: &str, source: &Service, pr: i32, variable: &str) -> anyhow::Result<(Branch, bool)> {
    if is_key_value(source.database()["engine"].as_str().unwrap_or_default()) {
        bail!("Redis and Valkey branches share the main password, so previews cannot use them. Choose a separate copy for previews.");
    }
    let name = preview_name(pr);
    let old = Branch::all_of(app, &source.id).await?.into_iter().find(|b| b.name == name);
    let was_there = old.is_some();
    let branch = match old {
        Some(b) if b.created_by.is_some() && b.preview_service_id.is_none() => {
            bail!("{} has a branch named {name} that was not made for previews. Delete it so the preview can make its own.", source.name)
        }
        Some(b) => {
            sqlx::query("update database_branch set status = 'resetting', preview_service_id = $2 where id = $1").bind(&b.id).bind(preview_id).execute(&app.db).await?;
            b
        }
        None => create(app, source, &name, Make { preview: Some(preview_id), ..Make::default() }).await?,
    };
    set_reference(app, preview_id, variable, &format!("${{{{{}.branches.{name}.DATABASE_URL}}}}", source.slug)).await?;
    Ok((branch, was_there))
}

/// Puts a reference into a variable of a service.
pub async fn set_reference(app: &App, service_id: &str, key: &str, value: &str) -> sqlx::Result<()> {
    sqlx::query(
        "insert into env_var (id, service_id, key, value, build_time, runtime) values ($1, $2, $3, $4, false, true)
         on conflict (service_id, key) do update set value = excluded.value, literal = false, borrows = '{}'",
    )
    .bind(new_id())
    .bind(service_id)
    .bind(key)
    .bind(app.cipher.encrypt(value))
    .execute(&app.db)
    .await
    .map(drop)
}

/* The job */

/// Four hours for a copy.
async fn run(app: &App, s: &Service, script: &str, secrets: &[&str]) -> anyhow::Result<String> {
    let m = app.machine(&s.server_id).await?;
    let id = container::of(&m.docker, s).await?;
    let how = How { limit: Some(Duration::from_secs(4 * 3600)), long: script.len() > 100_000, ..How::default() };
    let out = exec::run_with(&m.docker, &id, script, how).await?;
    let text = secrets.iter().filter(|s| !s.is_empty()).fold(out.text, |t, s| t.replace(s, "***"));
    if out.timed_out {
        bail!("The copy took longer than 4 hours and was stopped.");
    }
    if out.code != 0 {
        let lines: Vec<&str> = text.trim().lines().collect();
        let end = lines[lines.len().saturating_sub(6)..].join("\n");
        bail!(if end.is_empty() { format!("Exited with code {}", out.code) } else { end });
    }
    Ok(text)
}

fn size_in(text: &str) -> Option<i64> {
    let rest = text.split_once("SERVE_SIZE=")?.1;
    rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())].parse().ok()
}

/// The branch a branch copies, when it was made from one. It must hold its data.
async fn source_of(app: &App, b: &Branch) -> anyhow::Result<Option<Branch>> {
    let Some(id) = &b.source_branch_id else { return Ok(None) };
    let from = Branch::find(app, id).await?;
    if let Some(f) = from.as_ref().filter(|f| f.status != "ready") {
        bail!("Branch {}, which this branch copies, is not ready. Try again when it is.", f.name);
    }
    Ok(from)
}

/// The SQL that takes personal data out of a copy: a preview's from its app, else the database's own when the
/// branch asks for it. One that should hide data and has no SQL for it fails: it would be a plain copy.
async fn cleaning(app: &App, s: &Service, b: &Branch, preview: Option<&str>) -> anyhow::Result<Option<String>> {
    let kind = s.database()["engine"].as_str().unwrap_or_default();
    if !can_clean(kind) {
        if b.scrubbed {
            bail!("{} branches cannot run clean-up SQL.", engine(kind).map_or(kind, |e| &e.label));
        }
        return Ok(None);
    }
    if let Some(preview) = b.preview_service_id.as_deref().or(preview) {
        let sql: Option<Option<String>> = sqlx::query_scalar("select p.preview_database->>'scrubSql' from service s join service p on p.id = s.parent_service_id where s.id = $1")
            .bind(preview)
            .fetch_optional(&app.db)
            .await?;
        return Ok(sql.flatten().filter(|s| !s.trim().is_empty()));
    }
    if !b.scrubbed {
        return Ok(None);
    }
    let sql = s.database()["branchCleanupSql"].as_str().map(str::trim).filter(|s| !s.is_empty());
    Ok(Some(sql.context("This branch hides personal data, but the database has no clean-up SQL. Add it on the Branches page, then reset the branch.")?.to_owned()))
}

/// The other databases a branch copies now. A copy never replaces a database that is none, and two never share one.
async fn others(app: &App, s: &Service, b: &Branch, main: &str) -> anyhow::Result<Vec<String>> {
    let found = users::databases(app, s).await?;
    let copies: Vec<String> = Branch::all_of(app, &s.id).await?.iter().flat_map(Branch::copies).collect();
    let extras: Vec<String> = found.iter().filter(|d| *d != main && !copies.contains(d)).cloned().collect();
    let mut names: HashMap<String, &str> = HashMap::new();
    for d in std::iter::once(main).chain(extras.iter().map(String::as_str)) {
        let copy = copy_name(d, &b.name);
        if let Some(other) = names.get(&copy) {
            bail!("{other} and {d} would both be copied as {copy}. Rename one of them.");
        }
        let own = if d == main { b.database.clone() } else { copy.clone() };
        names.insert(copy, d);
        if found.contains(&own) && !copies.contains(&own) {
            bail!("The copy of {d} would replace the database {own}, which is not a copy. Rename it, or choose another branch name.");
        }
    }
    Ok(extras)
}

async fn fill(app: &App, s: &Service, b: &Branch, c: &Creds, preview: Option<&str>) -> anyhow::Result<()> {
    if s.status != "running" {
        bail!("{} is not running. Start it, then reset the branch.", s.name);
    }
    let password = app.cipher.decrypt(&b.password).unwrap_or_default();
    let secrets = [c.password.as_str(), password.as_str()];
    let clean = cleaning(app, s, b, preview).await?;
    let from = source_of(app, b).await?;
    let copy = async |from: String, to: &str, clean: Option<&str>| {
        let c = Creds { database: from, ..c.clone() };
        let to = branch_scripts::Branch { database: to, username: &b.username, password: &password };
        anyhow::Ok(size_in(&run(app, s, &Scripts(&c).create(&to, clean), &secrets).await?))
    };
    let mut size = copy(from.as_ref().map_or(&c.database, |f| &f.database).clone(), &b.database, clean.as_deref()).await?;
    let mut extras = b.extra_databases.clone();
    if b.all_databases {
        extras = match &from {
            Some(f) => f.extra_databases.clone(),
            None => others(app, s, b, &c.database).await?,
        };
        // Noted before: a copy that stops half way is still removed with the branch.
        let mut noted = b.extra_databases.clone();
        noted.extend(extras.iter().filter(|d| !b.extra_databases.contains(d)).cloned());
        sqlx::query("update database_branch set extra_databases = $2 where id = $1").bind(&b.id).bind(json!(noted)).execute(&app.db).await?;
        for d in &extras {
            let more = copy(from.as_ref().map_or_else(|| d.clone(), |f| copy_name(d, &f.name)), &copy_name(d, &b.name), None).await?;
            size = size.zip(more).map(|(a, b)| a + b).or(size);
        }
        for d in b.extra_databases.iter().filter(|d| !extras.contains(d)) {
            run(app, s, &Scripts(c).remove_copy(&copy_name(d, &b.name)), &secrets).await?;
        }
        if c.engine == "mongodb" {
            let own = branch_scripts::Branch { database: &b.database, username: &b.username, password: &password };
            let copies: Vec<String> = extras.iter().map(|d| copy_name(d, &b.name)).collect();
            run(app, s, &Scripts(c).mongo_own_all(&own, &copies), &secrets).await?;
        }
    }
    sqlx::query(
        "update database_branch set status = 'ready', error = null, copied_at = now(), size_bytes = $2, scrubbed = $3, extra_databases = $4, updated_at = now() where id = $1",
    )
    .bind(&b.id)
    .bind(size)
    .bind(clean.is_some())
    .bind(json!(extras))
    .execute(&app.db)
    .await?;
    Ok(())
}

async fn empty(app: &App, s: &Service, b: &Branch, c: &Creds) -> anyhow::Result<()> {
    if s.status != "running" {
        bail!("The database is not running. Start it, then delete the branch again.");
    }
    let password = app.cipher.decrypt(&b.password).unwrap_or_default();
    let secrets = [c.password.as_str(), password.as_str()];
    for d in &b.extra_databases {
        run(app, s, &Scripts(c).remove_copy(&copy_name(d, &b.name)), &secrets).await?;
    }
    run(app, s, &Scripts(c).remove(&branch_scripts::Branch { database: &b.database, username: &b.username, password: &password }), &secrets).await.map(drop)
}

async fn failed(app: &App, id: &str, why: &str) -> sqlx::Result<()> {
    let why: String = why.chars().take(2000).collect();
    sqlx::query("update database_branch set status = 'failed', error = $2, updated_at = now() where id = $1").bind(id).bind(why).execute(&app.db).await.map(drop)
}

/// Makes, fills again or removes a branch: the job "database.branch".
pub async fn work(app: &Shared, payload: &Value) -> anyhow::Result<()> {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let Some(b) = Branch::find(app, payload["branchId"].as_str().unwrap_or_default()).await? else { return Ok(()) };
    let Some(s) = Service::load(&app.db, &b.service_id).await?.filter(|s| s.database.is_some()) else { return Ok(()) };
    let c = container::creds(app, &s);
    if payload["op"] == "delete" {
        return match empty(app, &s, &b, &c).await {
            Ok(()) => Ok(sqlx::query("delete from database_branch where id = $1").bind(&b.id).execute(&app.db).await.map(drop)?),
            Err(e) => Ok(failed(app, &b.id, &format!("Not deleted: {e:#}")).await?),
        };
    }
    let preview = text(&payload["preview"]["previewId"]);
    let done = fill(app, &s, &b, &c, preview.as_deref()).await;
    let log = async |action: &str, target: &str, message: String| {
        activity::log(&app.db, Entry { project_id: Some(&s.project_id), action, target: Some(("service", target)), message, ..Entry::default() }).await;
    };
    if let Err(e) = done {
        let why = format!("{e:#}");
        failed(app, &b.id, &why).await?;
        let Some(preview) = preview else { return Err(e) };
        let first: String = why.lines().next().unwrap_or_default().chars().take(300).collect();
        // Real data must not end up in a preview that was meant to have none, so it is not deployed.
        log("preview.database-failed", &preview, format!("The preview was not deployed: copying {} into branch {} failed ({first}).", s.name, b.name)).await;
        return Ok(());
    }
    let (action, what) = if payload["op"] == "reset" { ("database.branch-reset", "Reset") } else { ("database.branch-created", "Created") };
    log(action, &s.id, format!("{what} branch {} of {}", b.name, s.name)).await;
    if let Some(preview) = preview {
        let d = &payload["preview"]["deployment"];
        let new = New { commit_sha: text(&d["commitSha"]), commit_message: text(&d["commitMessage"]), branch: text(&d["branch"]), ..New::default() };
        deploys::queue(app, &preview, "webhook", new).await?;
    }
    Ok(())
}

/// A branch of these is another numbered database behind the same password.
pub fn is_key_value(engine: &str) -> bool {
    matches!(engine, "redis" | "valkey")
}

/// The name a branch gives its copy of a database: <database>__<branch>.
pub fn copy_name(database: &str, branch: &str) -> String {
    let base: String = database.to_lowercase().chars().map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' { c } else { '_' }).take(30).collect();
    let name = format!("{}__{}", if base.is_empty() { "db" } else { &base }, branch.replace('-', "_"));
    name.chars().take(63).collect()
}

/// What other services read as `${{db.branches.<name>.KEY}}`.
pub fn vars(cfg: &Value, host: &str, all: &[&Branch], cipher: &Cipher) -> Vars {
    let kind = cfg["engine"].as_str().unwrap_or_default();
    let port = engine(kind).map_or(0, |e| e.port);
    let mut out = Vars::new();
    for b in all.iter().filter(|b| matches!(b.status.as_str(), "ready" | "resetting")) {
        let key_value = is_key_value(kind);
        let password = cipher.decrypt(if key_value { cfg["password"].as_str().unwrap_or_default() } else { &b.password }).unwrap_or_default();
        let url_of = |database: &str| {
            if key_value {
                let main = Login { username: "", password: &password, database: "" };
                return format!("{}/{}", database_url(cfg, main, host, port, Reach::default()), b.database);
            }
            let mut own = cfg.clone();
            own["username"] = json!(b.username);
            own["database"] = json!(database);
            let url = database_url(&own, Login { username: &b.username, password: &password, database }, host, port, Reach::default());
            // The login of a MongoDB branch lives in the branch, not in admin.
            if kind == "mongodb" { url.replacen("authSource=admin", &format!("authSource={}", encoded(&b.database)), 1) } else { url }
        };
        let prefix = format!("branches.{}.", b.name);
        let mut set = |key: &str, value: String| {
            out.insert(format!("{prefix}{key}"), value);
        };
        if b.all_databases && !key_value {
            let main = cfg["database"].as_str().unwrap_or_default();
            for original in std::iter::once(main).chain(b.extra_databases.iter().map(String::as_str)) {
                let copy = if original == main { b.database.clone() } else { copy_name(original, &b.name) };
                set(&format!("databases.{original}.DATABASE_URL"), url_of(&copy));
                set(&format!("databases.{original}.DATABASE"), copy);
            }
        }
        let url = url_of(&b.database);
        if let Some(alias) = vars::url_alias(kind) {
            set(alias, url.clone());
        }
        for (key, value) in
            [("DATABASE_URL", url), ("HOST", host.into()), ("PORT", port.to_string()), ("USERNAME", b.username.clone()), ("PASSWORD", password), ("DATABASE", b.database.clone())]
        {
            set(key, value);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_of_branches() {
        assert_eq!((copy_name("My App", "feat-x").as_str(), copy_name("", "a").as_str()), ("my_app__feat_x", "db__a"));
        let cipher = Cipher::new("x");
        let b = Branch {
            id: "b".into(),
            service_id: "s".into(),
            name: "dev".into(),
            status: "ready".into(),
            database: "app__dev".into(),
            username: "app_dev".into(),
            password: cipher.encrypt("pw"),
            all_databases: true,
            extra_databases: vec!["other".into()],
            preview_service_id: None,
            created_by: None,
            scrubbed: false,
            source_branch_id: None,
        };
        let got = vars(&json!({ "engine": "mongodb", "username": "app", "database": "app", "password": "" }), "db", &[&b], &cipher);
        assert_eq!(got["branches.dev.DATABASE_URL"], "mongodb://app_dev:pw@db:27017/app__dev?authSource=app__dev");
        assert_eq!(got["branches.dev.databases.other.DATABASE_URL"], "mongodb://app_dev:pw@db:27017/other__dev?authSource=app__dev");
        let redis = vars(&json!({ "engine": "redis", "password": cipher.encrypt("main") }), "kv", &[&Branch { database: "3".into(), ..b }], &cipher);
        assert_eq!(redis["branches.dev.REDIS_URL"], "redis://default:main@kv:6379/3");
    }
}
