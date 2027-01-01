//! Files from elsewhere that go into a database or a part of a stack, and restores with a safety backup first.

use std::{collections::HashSet, path::Path, time::Duration};

use anyhow::{Context, anyhow, bail};
use axum::{body::Body, http::StatusCode};
use chrono::{TimeDelta, Utc};
use futures_util::StreamExt;
use reqwest::{Url, header::HeaderMap};
use serde_json::{Value, json};
use tokio::{fs, io::AsyncWriteExt};

use super::{
    Backup, Journal, checksum, crypt,
    database::{Options, Touched, is_free_name, wrong_engine},
    delete_files, file_of, folder, outside,
    restore::{local_file, restore},
    stamp,
    take::{ALL, take},
};
use crate::{
    App, Shared,
    backups::storage::Storage,
    common::{
        activity::{self, Entry},
        ids::new_id,
        net,
    },
    dashboard::Service,
    deploy::Cancel,
    docker,
    worker::queue::{Job, enqueue},
};

/// The largest file Serve takes.
const LARGEST: u64 = 20 * 1024 * 1024 * 1024;
const TOO_LARGE: &str = "The file is larger than 20 GB.";

/// The file types an engine takes back.
pub fn file_types(engine: &str) -> &'static [&'static str] {
    match engine {
        "postgres" => &[".dump", ".dmp", ".backup", ".sql", ".sql.gz", ".dump.gz", ".dmp.gz"],
        "mongodb" => &[".archive.gz", ".gz"],
        "redis" | "valkey" => &[".rdb"],
        "influxdb" => &[".tar", ".tar.gz", ".tgz"],
        _ => &[".sql", ".sql.gz"],
    }
}

/// What an import can go into: the file types it takes, and the start of its file names.
pub async fn target(app: &App, s: &Service, target: Option<&str>) -> anyhow::Result<(&'static [&'static str], String)> {
    let Some(target) = target else {
        let engine = s.database.as_ref().and_then(|d| d["engine"].as_str()).context("Not a database.")?;
        return Ok((file_types(engine), s.slug.clone()));
    };
    let set_up = s.compose_backups.as_ref().is_some_and(|b| b[target].is_object());
    let (kind, name) = outside::parse_key(target).filter(|_| set_up).context("Set up this backup of the stack first.")?;
    let stem = format!("{}-{name}", s.slug);
    if kind != "db" {
        return Ok((&[".tar.gz", ".tgz"], stem));
    }
    let m = app.machine(&s.server_id).await?;
    let found = docker::of_service(&m.docker, &s.id, false).await?;
    let image = found.into_iter().find(|c| c.labels.as_ref().and_then(|l| l.get("com.docker.compose.service")).is_some_and(|n| n == name)).and_then(|c| c.image);
    let engine = image.as_deref().and_then(outside::engine).with_context(|| format!("The {name} container is not there or is not a database Serve can restore."))?;
    Ok((file_types(engine), stem))
}

/// Names a service's backups have already, listed or on the disk.
pub async fn taken(app: &App, service_id: &str) -> anyhow::Result<HashSet<String>> {
    let mut all: HashSet<String> =
        sqlx::query_scalar("select filename from backup where service_id = $1 and filename is not null").bind(service_id).fetch_all(&app.db).await?.into_iter().collect();
    if let Ok(mut files) = fs::read_dir(folder().join(service_id)).await {
        while let Some(f) = files.next_entry().await? {
            all.insert(f.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(all)
}

/// A safe name for a file of one of these types: its own, or with the service and the time in front when a backup
/// has it. An encrypted one is taken as it is.
pub fn file_name(types: &[&str], stem: &str, original: &str, taken: &HashSet<String>) -> anyhow::Result<String> {
    let base = original.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_lowercase();
    let base: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).collect();
    let base = &base[base.len().saturating_sub(80)..];
    let plain = base.strip_suffix(crypt::SUFFIX).unwrap_or(base);
    if !types.iter().any(|t| plain.ends_with(t)) {
        bail!("Upload a {} file.", types.join(", "));
    }
    Ok(if taken.contains(base) { format!("{}-import-{}-{base}", file_part(stem), stamp()) } else { base.to_owned() })
}

/// A folder of a stack has slashes in its name.
fn file_part(stem: &str) -> String {
    stem.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).collect()
}

/// Writes what comes in to a file; no more than the limit.
async fn received<E: std::fmt::Display>(mut parts: impl futures_util::Stream<Item = Result<axum::body::Bytes, E>> + Unpin, file: &Path) -> anyhow::Result<u64> {
    let mut to = fs::File::create(file).await?;
    let mut size = 0;
    // A sender that says nothing for this long is gone.
    while let Some(part) = tokio::time::timeout(Duration::from_secs(120), parts.next()).await.context("Nothing came any more.")? {
        let part = part.map_err(|e| anyhow!("{e}"))?;
        size += part.len() as u64;
        if size > LARGEST {
            bail!(TOO_LARGE);
        }
        to.write_all(&part).await?;
    }
    to.flush().await?;
    Ok(size)
}

/* An upload */

pub struct Upload<'a> {
    pub service: &'a Service,
    pub target: Option<String>,
    pub filename: String,
    pub declared: Option<u64>,
    /// Keep the safety backup that is made first.
    pub backup_first: bool,
    /// Only take the file: someone chooses later where its databases go.
    pub receive_only: bool,
    pub into_database: Option<String>,
    pub users: bool,
    pub passphrase: Option<String>,
    pub user_id: &'a str,
}

/// Takes an uploaded file, and leaves the restore to the worker. Errors have the status to answer with.
pub async fn receive(app: &App, body: Body, u: Upload<'_>) -> Result<String, (StatusCode, String)> {
    let s = u.service;
    let bad = |e: anyhow::Error| (StatusCode::BAD_REQUEST, format!("{e:#}"));
    if s.status != "running" {
        return Err((StatusCode::CONFLICT, format!("Start the {} before importing.", if s.database.is_some() { "database" } else { "stack" })));
    }
    let (types, stem) = target(app, s, u.target.as_deref()).await.map_err(bad)?;
    let filename = file_name(types, &stem, &u.filename, &taken(app, &s.id).await.map_err(bad)?).map_err(bad)?;
    if u.into_database.as_deref().is_some_and(|d| !is_free_name(d)) {
        return Err((StatusCode::BAD_REQUEST, "Choose a database name of letters, digits, _, $ and -, not a system one.".into()));
    }
    if u.declared.is_some_and(|d| d > LARGEST) {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE.into()));
    }
    let file = file_of(&s.id, &filename);
    fs::create_dir_all(folder().join(&s.id)).await.map_err(|e| bad(e.into()))?;
    let size = match received(body.into_data_stream(), &file).await {
        Ok(size) if size > 0 => size,
        other => {
            let _ = fs::remove_file(&file).await;
            return Err((StatusCode::BAD_REQUEST, other.err().map_or_else(|| "The file is empty.".into(), |e| format!("Upload failed: {e:#}"))));
        }
    };
    let id = new_id();
    let queued = async {
        sqlx::query("insert into backup (id, service_id, target, trigger, status, filename, size, log) values ($1, $2, $3, 'import', 'running', $4, $5, $6)")
            .bind(&id)
            .bind(&s.id)
            .bind(&u.target)
            .bind(&filename)
            .bind(i64::try_from(size)?)
            .bind(format!("Uploaded {filename} ({size} bytes)\n"))
            .execute(&app.db)
            .await?;
        let mut payload = json!({ "backupId": id, "backupFirst": u.backup_first, "users": u.users });
        if u.receive_only {
            payload["receiveOnly"] = json!(true);
        }
        if let Some(d) = &u.into_database {
            payload["intoDatabase"] = json!(d);
        }
        if let Some(p) = u.passphrase.as_deref().filter(|p| !p.is_empty()) {
            payload["passphrase"] = json!(app.cipher.encrypt(p));
        }
        let key = if u.receive_only { format!("import:{id}") } else { format!("backup:{}", s.id) };
        enqueue(&app.db, Job { kind: "backup.import", payload, key: Some(&key), ..Job::default() }).await?;
        anyhow::Ok(())
    };
    if let Err(e) = queued.await {
        let _ = fs::remove_file(&file).await;
        return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")));
    }
    activity::log(
        &app.db,
        Entry {
            user_id: Some(u.user_id),
            organization_id: None,
            project_id: Some(&s.project_id),
            target: Some(("service", &s.id)),
            action: "backup.import",
            message: format!("Importing a backup into {}", s.name),
        },
    )
    .await;
    Ok(id)
}

/* The job */

/// What a job says of a restore.
pub fn options(app: &App, payload: &Value) -> Options {
    let text = |key: &str| payload[key].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    Options {
        users: payload["users"] == true,
        keep_names: payload["keepNames"] == true,
        databases: super::names(&payload["databases"]).unwrap_or_default(),
        renames: payload["renames"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect(),
        tables: super::names(&payload["tables"]).unwrap_or_default(),
        into: text("into"),
        into_database: text("intoDatabase"),
        passphrase: text("passphrase").and_then(|p| app.cipher.decrypt(&p)),
        ..Options::default()
    }
}

/// Gets the file of an import: an address, a storage, or what is here already.
async fn fetch(app: &App, cancel: &Cancel, b: &Backup, s: &Service, payload: &Value) -> anyhow::Result<()> {
    let log = Journal::of(app, &b.id);
    let file = b.file().context("Import not found")?;
    fs::create_dir_all(folder().join(&s.id)).await?;
    if let Some(url) = payload["url"].as_str() {
        log.line(&format!("Downloading {}", Url::parse(url)?.host_str().unwrap_or_default())).await;
        // Each hop and the address it leads to is looked at, not only what someone typed.
        let answer = tokio::time::timeout(Duration::from_secs(60), net::get(url, HeaderMap::new(), 10, Duration::from_secs(24 * 3600)));
        let res = cancel.or(async { answer.await.context("The server did not answer in time.")? }).await?;
        if !res.status().is_success() {
            bail!("Download failed: HTTP {}", res.status().as_u16());
        }
        if res.content_length().is_some_and(|n| n > LARGEST) {
            bail!(TOO_LARGE);
        }
        cancel.or(received(res.bytes_stream(), &file)).await?;
    } else if let Some(key) = payload["s3"]["key"].as_str() {
        let storage = Storage::load(app, payload["s3"]["destinationId"].as_str().unwrap_or_default()).await?.context("Backup storage not found.")?;
        log.line(&format!("Downloading {key} from {}", storage.label())).await;
        cancel.or(storage.download(key.trim_start_matches('/'), &file)).await?;
    }
    if !file.exists() && b.status == "success" {
        local_file(app, b, &s.slug).await?;
    }
    let size = fs::metadata(&file).await?.len();
    if size == 0 {
        bail!("The file is empty.");
    }
    if b.status != "success" {
        sqlx::query("update backup set status = 'success', size = $2, checksum = $3, finished_at = now() where id = $1")
            .bind(&b.id)
            .bind(i64::try_from(size)?)
            .bind(checksum(&file).await?)
            .execute(&app.db)
            .await?;
        log.line(&format!("Received {} ({size} bytes)", b.filename.as_deref().unwrap_or_default())).await;
    }
    Ok(())
}

/// A restore that stopped before it began: it was marked when it was queued.
async fn not_run(app: &App, id: &str, why: &str) -> sqlx::Result<()> {
    sqlx::query("update backup set restore_status = 'failed', restored_at = now() where id = $1 and restore_status = 'running'").bind(id).execute(&app.db).await?;
    Journal::of(app, id).line(why).await;
    Ok(())
}

/// Gets a file when it is not here yet, backs up what is there now, and restores. A restore that fails is undone
/// from that safety backup. Without `backupFirst` the safety backup goes once it is not needed.
pub async fn import(app: &Shared, cancel: &Cancel, id: &str, payload: &Value) -> anyhow::Result<()> {
    let b = Backup::load(&app.db, id).await?.filter(|b| b.filename.is_some()).context("Import not found")?;
    let s = Service::load(&app.db, &b.service_id).await?.filter(|s| b.target.is_some() || s.database.is_some()).context("Import not found")?;
    let log = Journal::of(app, id);
    let file = b.file().context("Import not found")?;
    if let Err(e) = fetch(app, cancel, &b, &s, payload).await {
        let why: String = format!("{e:#}").chars().take(2000).collect();
        if b.status == "success" {
            not_run(app, id, &format!("Restore failed: {why}")).await?;
        } else {
            let _ = fs::remove_file(&file).await;
            sqlx::query("update backup set status = 'failed', error = $2, finished_at = now() where id = $1").bind(id).bind(why).execute(&app.db).await?;
        }
        return Err(e);
    }
    if payload["receiveOnly"] == true {
        log.line("Ready: restore it to choose where each database goes").await;
        return Ok(());
    }
    sqlx::query("update backup set restore_status = 'running' where id = $1").bind(id).execute(&app.db).await?;
    let o = options(app, payload);
    let engine = s.database()["engine"].as_str().unwrap_or_default();
    let is_open = b.target.is_none() && o.into.is_none() && file.extension().is_none_or(|e| e != "enc");
    // A dump of another engine fails before anything is backed up or replaced.
    if is_open && let Some(why) = wrong_engine(engine, &file).await {
        not_run(app, id, &why).await?;
        bail!(why);
    }

    // The whole server as it is, with its users where the engine has them.
    let safety = new_id();
    let with_users = b.target.is_none() && matches!(engine, "postgres" | "mysql" | "mariadb");
    // Under an import that just came in: what was there before it.
    let is_fresh = b.trigger == "import" && o.into.is_none() && Utc::now() - b.created_at < TimeDelta::minutes(10);
    sqlx::query("insert into backup (id, service_id, target, trigger, databases, created_at) values ($1, $2, $3, 'pre-import', $4, coalesce($5, now()))")
        .bind(&safety)
        .bind(o.into.as_ref().unwrap_or(&s.id))
        .bind(b.target.as_ref().filter(|_| o.into.is_none()))
        .bind(if b.target.is_none() || o.into.is_some() { Some(json!([ALL])) } else { b.databases.clone() })
        .bind(is_fresh.then(|| b.created_at - TimeDelta::seconds(1)))
        .execute(&app.db)
        .await?;
    log.line("Backing up the current database first (every database, table and user), so a failed restore can be undone").await;
    let choice = if with_users { json!({ "users": true }) } else { Value::Null };
    if let Err(e) = take(app, cancel, &safety, Some(id), &choice).await {
        not_run(app, id, &format!("The safety backup failed, so nothing was restored: {e:#}")).await?;
        bail!("The safety backup failed, so nothing was restored.");
    }
    let drop_safety = async || {
        if payload["backupFirst"] == true {
            return anyhow::Ok(());
        }
        if let Some(b) = Backup::load(&app.db, &safety).await? {
            delete_files(app, &b).await?;
            sqlx::query("delete from backup where id = $1").bind(&safety).execute(&app.db).await?;
        }
        Ok(())
    };
    let touched = Touched::new();
    let users = o.users;
    let Err(e) = restore(app, cancel, id, o, &touched).await else { return drop_safety().await };
    let Some(changed) = touched.get() else {
        log.line("Nothing was changed: the database is as it was.").await;
        drop_safety().await?;
        return Err(e);
    };
    let what = changed.as_ref().map_or_else(|| "the database".into(), |c| c.join(", "));
    log.line(&format!("Putting {what} back as it was before this restore, from the safety backup")).await;
    let back = Options {
        users: with_users && (changed.is_none() || users),
        rollback: true,
        databases: changed.clone().unwrap_or_default(),
        also_empty: changed.clone().unwrap_or_default(),
        ..Options::default()
    };
    match restore(app, cancel, &safety, back, &Touched::new()).await {
        Ok(()) => {
            log.line("Put back: the database is as it was before this restore.").await;
            drop_safety().await?;
        }
        // It has the only copy of what was there: it stays, whatever was asked.
        Err(e) => {
            log.line(&format!("Putting it back failed too: {e:#}. The safety backup (Before restore) is kept in the list: restore it to get the data back.")).await;
        }
    }
    Err(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn file_names_as_with_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/sql-filter.json")).unwrap();
        let time = regex::Regex::new(r"\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d").unwrap();
        for c in cases.iter().filter(|c| c["kind"] == "name") {
            let types: Vec<&str> = c["extensions"].as_array().unwrap().iter().map(|e| e.as_str().unwrap()).collect();
            let got = file_name(&types, "db", c["name"].as_str().unwrap(), &HashSet::from(["taken.sql".to_owned()])).unwrap_or_else(|e| e.to_string());
            assert_eq!(time.replace(&got, "TIME"), time.replace(c["answer"].as_str().unwrap(), "TIME"));
        }
    }
}
