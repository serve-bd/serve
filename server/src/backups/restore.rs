//! Putting a backup back.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use anyhow::{Context, bail};
use regex::Regex;
use serde::Serialize;
use serde_json::json;

use super::{
    Backup, Journal, Part, Rules, Source, checksum, crypt,
    database::{Database, Options, Touched, is_custom, is_packed, planned},
    filter::Sql,
    folder, key,
    pipe::Input,
    take::branch_databases,
    tell, volumes,
};
use crate::{App, Shared, backups::storage::Storage, dashboard::Service, databases::addons, deploy::Cancel, notify::Event};

const DAMAGED: &str = "The backup file is damaged: its checksum does not match the one recorded when it was made. Nothing was restored.";

/// The file of a backup, fetched from a storage when only the copy there is left.
pub async fn local_file(app: &App, b: &Backup, slug: &str) -> anyhow::Result<PathBuf> {
    let file = b.file().context("Backup not found")?;
    if file.exists() {
        return Ok(file);
    }
    let log = Journal::of(app, &b.id);
    tokio::fs::create_dir_all(folder().join(&b.service_id)).await?;
    for id in b.stored() {
        let Ok(Some(storage)) = Storage::load(app, &id).await else { continue };
        log.line(&format!("Downloading from {}", storage.label())).await;
        match storage.download(&key(&storage, slug, b.filename.as_deref().unwrap_or_default()), &file).await {
            Ok(()) => return Ok(file),
            Err(e) => log.line(&format!("Download failed: {e:#}")).await,
        }
    }
    bail!("The backup file is missing.")
}

/// Fails when the file is not the one that was written. Old backups have no checksum.
pub async fn check(app: &App, b: &Backup, file: &Path) -> anyhow::Result<()> {
    let Some(sum) = &b.checksum else { return Ok(()) };
    if checksum(file).await? != *sum {
        bail!(DAMAGED);
    }
    Journal::of(app, &b.id).line("Checksum verified").await;
    Ok(())
}

/// A file ready to read. An encrypted one is opened beside itself; that copy goes with this.
pub struct Opened {
    pub file: PathBuf,
    is_copy: bool,
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.is_copy {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// With the passphrase given, else the service's own when the backup was made with it.
pub async fn open(app: &App, b: &Backup, s: &Service, file: PathBuf, given: Option<&str>) -> anyhow::Result<Opened> {
    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let Some(name) = name.strip_suffix(crypt::SUFFIX) else { return Ok(Opened { file, is_copy: false }) };
    let own = Rules::of(app, s, b.target.as_deref())?.passphrase;
    let own = own.filter(|p| b.key_hint.as_ref().is_none_or(|h| *h == crypt::hint(&app.cipher, p)));
    let Some(passphrase) = given.filter(|g| !g.is_empty()).map(str::to_owned).or(own) else {
        bail!("This backup is encrypted with another passphrase. Enter it to restore.");
    };
    let copy = Opened { file: file.with_file_name(format!(".restoring-{}-{name}", hex::encode(rand::random::<[u8; 4]>()))), is_copy: true };
    Journal::of(app, &b.id).line("Decrypting").await;
    crypt::decrypt(&file, &copy.file, &passphrase).await?;
    Ok(copy)
}

/// A backup's file, looked at and opened: a changed one is never read.
pub async fn opened(app: &App, b: &Backup, s: &Service, passphrase: Option<&str>) -> anyhow::Result<Opened> {
    let file = local_file(app, b, &s.slug).await?;
    check(app, b, &file).await?;
    open(app, b, s, file, passphrase).await
}

/* What is in a backup */

#[derive(Debug, Clone, Default, Serialize)]
pub struct Contents {
    pub databases: Vec<Held>,
    /// Tables can be chosen.
    pub tables: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Held {
    /// As the dump calls it; "" when it says no name.
    pub name: String,
    /// What to show.
    pub label: String,
    pub tables: Vec<String>,
}

static SEEN: LazyLock<Mutex<HashMap<String, Contents>>> = LazyLock::new(Mutex::default);

/// The name and tables in what pg_restore lists.
fn listed(text: &str, main: &str) -> Held {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^;\s+dbname:\s+(.+)$").expect("the pattern is valid"));
    static TABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\d+;\s+\d+\s+\d+\s+TABLE\s+(\S+)\s+(\S+)\s").expect("the pattern is valid"));
    let mut tables: Vec<String> = Vec::new();
    // "TABLE DATA" lines are the rows of one.
    for t in TABLE.captures_iter(text).filter(|c| &c[1] != "DATA").map(|c| format!("{}.{}", &c[1], &c[2])) {
        if !tables.contains(&t) {
            tables.push(t);
        }
    }
    let label = NAME.captures(text).map_or(main, |c| c.get(1).map_or(main, |m| m.as_str().trim()));
    Held { name: String::new(), label: label.into(), tables }
}

/// The databases and tables in a backup of a database, to choose from. Nothing where there is no choice.
pub async fn contents(app: &App, cancel: &Cancel, id: &str, passphrase: Option<&str>) -> anyhow::Result<Contents> {
    if let Some(c) = SEEN.lock().expect("not poisoned").get(id) {
        return Ok(c.clone());
    }
    let Some(b) = Backup::load(&app.db, id).await?.filter(|b| b.filename.is_some() && b.target.is_none()) else { return Ok(Contents::default()) };
    let Some(s) = Service::load(&app.db, &b.service_id).await?.filter(|s| s.database.is_some()) else { return Ok(Contents::default()) };
    let cfg = s.database();
    let (engine, main) = (cfg["engine"].as_str().unwrap_or_default(), cfg["database"].as_str().unwrap_or_default());
    let held = |name: &str, label: &str, tables| Held { name: name.into(), label: label.into(), tables };
    let found = if engine == "mongodb" {
        let all = b.chosen().unwrap_or_default().into_iter().filter(|d| d != "*" && !d.starts_with('!'));
        Contents { databases: all.map(|d| held(&d, &d, Vec::new())).collect(), tables: false }
    } else if let Some(kind) = Sql::of(engine) {
        let from = opened(app, &b, &s, passphrase).await?;
        let gzip = is_packed(engine, &from.file);
        let databases = if kind == Sql::Postgres && is_custom(&from.file, gzip).await {
            let d = Database::of_service(app, &s, None, false).await?;
            let text = d.inside.list(cancel, "pg_restore -l", Input::File { path: &from.file, gzip, filter: None }).await?;
            vec![listed(&text, main)]
        } else {
            let mut plan = planned(kind, &from.file, gzip).await?;
            plan.databases.into_iter().map(|d| held(&d, if d.is_empty() { main } else { &d }, plan.tables.remove(&d).unwrap_or_default())).collect()
        };
        Contents { databases, tables: true }
    } else {
        Contents::default()
    };
    let mut seen = SEEN.lock().expect("not poisoned");
    if seen.len() > 200 {
        seen.clear();
    }
    seen.insert(id.to_owned(), found.clone());
    Ok(found)
}

/* The restore */

/// Another database service: of the same organization and engine.
async fn other_service(app: &App, from: &Service, id: &str) -> anyhow::Result<Service> {
    let s =
        Service::load(&app.db, id).await?.filter(|s| s.organization_id == from.organization_id && s.r#type == "database" && s.database()["engine"] == from.database()["engine"]);
    s.context("Restore into a database service of the same kind in this organization.")
}

/// Puts a backup back into its own service, or into another one.
pub async fn restore(app: &Shared, cancel: &Cancel, id: &str, o: Options, touched: &Touched) -> anyhow::Result<()> {
    let b = Backup::load(&app.db, id).await?.filter(|b| b.filename.is_some()).context("Backup not found")?;
    let from = Service::load(&app.db, &b.service_id).await?.filter(|s| b.target.is_some() || s.database.is_some()).context("Backup not found")?;
    let s = match &o.into {
        Some(other) => other_service(app, &from, other).await?,
        None => from.clone(),
    };
    sqlx::query("update backup set restore_status = 'running' where id = $1").bind(id).execute(&app.db).await?;
    let (rollback, log) = (o.rollback, Journal::of(app, id));
    let mut label = s.name.clone();
    let done = put_back(app, cancel, &b, &from, &s, o, touched, &log, &mut label).await;
    sqlx::query("update backup set restore_status = $2, restored_at = now() where id = $1").bind(id).bind(if done.is_ok() { "success" } else { "failed" }).execute(&app.db).await?;
    let what = if b.trigger == "import" { "Import" } else { "Restore" };
    let (url, data) = (Some(b.page(&s)), json!({ "backupId": id }));
    match &done {
        Ok(()) => {
            log.line("Restore finished").await;
            if !rollback {
                let e = Event { ok: true, title: format!("{what} into {label} finished"), body: b.filename.clone().unwrap_or_default(), url, data, ..Event::default() };
                tell(app, &s, "restore.success", e);
            }
        }
        Err(e) => {
            let why: String = format!("{e:#}").chars().take(2000).collect();
            log.line(&format!("Restore failed: {why}")).await;
            if !rollback {
                let e = Event { title: format!("{what} into {} failed", s.name), body: why.chars().take(400).collect(), url, error: Some(why), data, ..Event::default() };
                tell(app, &s, "restore.failed", e);
            }
        }
    }
    done
}

#[allow(clippy::too_many_arguments)]
async fn put_back(
    app: &Shared,
    cancel: &Cancel,
    b: &Backup,
    from: &Service,
    s: &Service,
    mut o: Options,
    touched: &Touched,
    log: &Journal,
    label: &mut String,
) -> anyhow::Result<()> {
    let target = b.target.as_deref().filter(|_| o.into.is_none());
    let part = Part::open(app, cancel, s, target, None).await?;
    label.clone_from(&part.label);
    log.line(&format!("Restoring into {label}")).await;
    let passphrase = o.passphrase.clone();
    let inside = async || contents(app, cancel, &b.id, passphrase.as_deref()).await.map(|c| c.databases);
    if let Some(to) = o.into_database.take() {
        let all = inside().await?;
        let [one] = all.as_slice() else {
            let names = all.iter().map(|d| d.label.as_str()).collect::<Vec<_>>().join(", ");
            let names = if names.is_empty() { names } else { format!(" ({names})") };
            bail!("The file holds {} databases{names}. Restore it from the backups list to choose where each one goes.", all.len());
        };
        o.renames = HashMap::from([(one.name.clone(), to)]);
        o.databases = vec![one.name.clone()];
    }
    // A backup of one PostgreSQL database goes back into the one it was taken of. The main one may be another by
    // now.
    let main = s.database()["database"].as_str().unwrap_or_default();
    if b.trigger != "import" && b.target.is_none() && o.into.is_none() && o.renames.get("").is_none_or(String::is_empty) && s.database()["engine"] == "postgres" {
        let own = inside().await.ok().and_then(|all| all.into_iter().find(|d| d.name.is_empty()));
        if let Some(own) = own.filter(|d| !d.label.is_empty() && d.label != main) {
            o.renames.insert(String::new(), own.label);
        }
    }
    // All of it: the server holds exactly what the backup does. In a stack Serve does not know what else is there.
    if b.target.is_none() && o.tables.is_empty() && o.databases.is_empty() {
        o.whole = true;
        o.keep = branch_databases(app, &s.id).await?;
    }
    if !o.tables.is_empty() && o.databases.is_empty() {
        let all = inside().await?;
        let [one] = all.as_slice() else { bail!("Choose the database the tables are in.") };
        o.databases = vec![one.name.clone()];
    }
    let file = opened(app, b, from, o.passphrase.as_deref()).await?;
    // Its own service gets every database under its name: the apps may use it. In another one, a single database
    // becomes that service's.
    o.keep_names = if o.into.is_some() { o.keep_names } else { b.target.is_none() };
    let now = match &part.source {
        Source::Database(d) => d.restore(cancel, &file.file, log, &o, touched).await?,
        Source::Volume { docker, kind, source } => {
            // It changes from the start, all of it.
            let _ = touched.set(None);
            let stopped = |ids: Vec<String>| async move {
                let ids = Some(ids).filter(|i| !i.is_empty());
                let _ = sqlx::query("update backup set restore_stopped = $2 where id = $1").bind(&b.id).bind(ids).execute(&app.db).await;
            };
            volumes::restore(cancel, docker, &s.id, (kind, source), &file.file, log, stopped).await?;
            None
        }
    };
    if let Some(now) = now.filter(|n| n != main && b.target.is_none()) {
        addons::save(app, &s.id, json!({ "database": now })).await?;
        log.line(&format!("{now} is the main database now: the connection URL names it. Redeploy the apps that use it.")).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_pg_restore() {
        let text = ";     dbname: my app\n;\n215; 1259 16385 TABLE public orders app\n3350; 0 16385 TABLE DATA public orders app\n216; 1259 16390 TABLE public b app\n";
        let held = listed(text, "main");
        assert_eq!((held.label.as_str(), held.tables), ("my app", vec!["public.orders".to_owned(), "public.b".to_owned()]));
        assert_eq!(listed("", "main").label, "main");
    }
}
