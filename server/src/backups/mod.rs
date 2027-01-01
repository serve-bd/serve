//! Backups. A backup is a file on Serve's own machine, copied to the storages its service
//! has set up. Databases, database containers of a stack, volumes and folders are all kept the same way.

pub mod crypt;
pub mod database;
pub mod filter;
pub mod import;
pub mod outside;
pub mod pipe;
pub mod restore;
pub mod storage;
pub mod take;
pub mod verify;
pub mod volumes;

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use tokio::io::AsyncReadExt;

use self::database::Database;
use crate::{
    App, Shared,
    backups::storage::{Found, Storage},
    common::ids::new_id,
    dashboard::Service,
    deploy::{Cancel, Run},
    instance::data_dir,
    notify::{Event, notify_later},
};

#[derive(Debug, Clone, FromRow)]
pub struct Backup {
    pub id: String,
    pub service_id: String,
    pub status: String,
    pub filename: Option<String>,
    pub size: Option<i64>,
    pub checksum: Option<String>,
    pub key_hint: Option<String>,
    pub copies: Option<Value>,
    pub verify_status: Option<String>,
    /// The main storage it is in, or "local".
    pub destination: String,
    pub trigger: String,
    /// A part of a stack: db:postgres, volume:data. None: the database service itself.
    pub target: Option<String>,
    pub databases: Option<Value>,
    pub restore_status: Option<String>,
    pub restore_stopped: Option<Vec<String>>,
    pub created_at: DateTime<Utc>,
}

impl Backup {
    pub async fn load(db: &PgPool, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as("select * from backup where id = $1").bind(id).fetch_optional(db).await
    }

    /// Its file on this machine.
    pub fn file(&self) -> Option<PathBuf> {
        self.filename.as_ref().map(|f| file_of(&self.service_id, f))
    }

    /// Storages that have a copy: the main one, then the others.
    pub fn stored(&self) -> Vec<String> {
        let more = self.copies.iter().filter_map(Value::as_array).flatten().filter(|c| c["status"] == "uploaded").filter_map(|c| c["destinationId"].as_str());
        Some(self.destination.as_str()).filter(|d| *d != "local").into_iter().chain(more).map(str::to_owned).collect()
    }

    pub fn chosen(&self) -> Option<Vec<String>> {
        names(self.databases.as_ref()?)
    }

    fn page(&self, s: &Service) -> String {
        format!("/projects/{}/services/{}/backups", s.project_id, s.id)
    }
}

fn names(v: &Value) -> Option<Vec<String>> {
    Some(v.as_array()?.iter().filter_map(|d| d.as_str().map(str::to_owned)).collect())
}

pub fn folder() -> PathBuf {
    data_dir().join("backups")
}

pub fn file_of(service_id: &str, filename: &str) -> PathBuf {
    folder().join(service_id).join(filename)
}

/// Where a file is in a storage.
fn key(storage: &Storage, slug: &str, filename: &str) -> String {
    let prefix = storage.path_prefix.trim_matches('/');
    [prefix, slug, filename].iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join("/")
}

/// The time in a file's name.
fn stamp() -> String {
    Utc::now().format("%Y-%m-%dT%H-%M-%S").to_string()
}

pub async fn checksum(file: &Path) -> anyhow::Result<String> {
    let mut from = tokio::fs::File::open(file).await?;
    let (mut hash, mut part) = (Sha256::new(), vec![0; 256 * 1024]);
    loop {
        match from.read(&mut part).await? {
            0 => return Ok(hex::encode(hash.finalize())),
            n => hash.update(&part[..n]),
        }
    }
}

/// The log of a backup, shown under it.
#[derive(Clone)]
pub struct Journal {
    db: PgPool,
    id: Option<String>,
}

impl Journal {
    pub fn of(app: &App, id: &str) -> Self {
        Self { db: app.db.clone(), id: Some(id.to_owned()) }
    }

    pub fn nowhere(app: &App) -> Self {
        Self { db: app.db.clone(), id: None }
    }

    /// A line that cannot be written stops nothing.
    pub async fn line(&self, text: &str) {
        let Some(id) = &self.id else { return };
        let line = format!("{} {}\n", Utc::now().format("%H:%M:%S"), text.replace('\0', ""));
        if let Err(e) = sqlx::query("update backup set log = right(coalesce(log, '') || $2, 20000) where id = $1").bind(id).bind(line).execute(&self.db).await {
            tracing::warn!("The log of backup {id}: {e}");
        }
    }
}

/// How the backups of a database, or of one part of a stack, are kept.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    pub destination: Option<String>,
    pub copies: Vec<String>,
    pub keep: i64,
    pub keep_stored: i64,
    /// A file stays here too. Without it, it goes once it is uploaded.
    pub local: bool,
    pub passphrase: Option<String>,
    pub minutes: Option<i64>,
    pub low_priority: bool,
}

impl Rules {
    pub fn of(app: &App, s: &Service, target: Option<&str>) -> anyhow::Result<Self> {
        // A database has its settings among others; a part of a stack has them alone.
        let (cfg, [destination, copies, local, passphrase, keep, stored, minutes, low]) = match target {
            None => (
                s.database(),
                [
                    "s3DestinationId",
                    "backupCopyDestinationIds",
                    "backupLocal",
                    "backupPassphrase",
                    "backupRetention",
                    "backupRetentionS3",
                    "backupTimeoutMinutes",
                    "backupLowPriority",
                ],
            ),
            Some(t) => (
                s.compose_backups.as_ref().map_or(&Value::Null, |b| &b[t]),
                ["s3DestinationId", "copyDestinationIds", "local", "passphrase", "retention", "retentionS3", "timeoutMinutes", "lowPriority"],
            ),
        };
        let main = cfg[destination].as_str().filter(|d| !d.is_empty()).map(str::to_owned);
        let keep = cfg[keep].as_i64().unwrap_or(7);
        Ok(Self {
            copies: names(&cfg[copies]).unwrap_or_default().into_iter().filter(|c| Some(c) != main.as_ref()).collect(),
            local: main.is_none() || cfg[local] != false,
            destination: main,
            keep,
            keep_stored: cfg[stored].as_i64().unwrap_or(keep),
            passphrase: match cfg[passphrase].as_str().filter(|p| !p.is_empty()) {
                Some(p) => Some(app.cipher.decrypt(p).context("The backup passphrase cannot be read: the encryption key is another one.")?),
                None => None,
            },
            minutes: cfg[minutes].as_i64(),
            low_priority: cfg[low] == true,
        })
    }
}

/// What a backup is made of and goes back into.
pub enum Source {
    Database(Box<Database>),
    Volume { docker: bollard::Docker, kind: &'static str, source: String },
}

pub struct Part {
    pub source: Source,
    /// What to call it.
    pub label: String,
    /// Start of its file names.
    pub stem: String,
    pub extension: &'static str,
}

/// The name of a part in a file name.
fn file_safe(name: &str) -> String {
    let name: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let name = name.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let end = name[name.len().saturating_sub(40)..].to_owned();
    if end.is_empty() { "data".into() } else { end }
}

impl Part {
    /// `databases`: the ones a backup takes when they are more, or others, than the main one.
    pub async fn open(app: &App, cancel: &Cancel, s: &Service, target: Option<&str>, databases: Option<&[String]>) -> anyhow::Result<Self> {
        let Some(target) = target else {
            let d = Database::of_service(app, s, databases, true).await?;
            return Ok(Self { extension: d.backup.1, source: Source::Database(Box::new(d)), label: s.name.clone(), stem: s.slug.clone() });
        };
        let Some((kind, name)) = outside::parse_key(target).filter(|_| matches!(s.r#type.as_str(), "compose" | "app")) else {
            bail!("This backup does not belong to this service.");
        };
        let label = format!("{} / {name}", s.name);
        // Names that look the same in a file name still get files of their own.
        let stem = format!("{}-{}-{}", s.slug, file_safe(name), &crate::common::crypto::sha256_hex(target)[..6]);
        if kind == "db" {
            if s.r#type != "compose" {
                bail!("Database backups of containers are for compose stacks.");
            }
            let d = Database::of_stack(app, cancel, s, name).await?;
            return Ok(Self { extension: database::extension(&d.creds.engine), source: Source::Database(Box::new(d)), label, stem });
        }
        // Only what the service's own containers mount.
        let m = app.machine(&s.server_id).await?;
        let Some(found) = volumes::of_service(&m, &s.id).await?.into_iter().find(|v| v.kind == kind && v.source == name) else {
            bail!("{name} is not mounted by {} any more.", s.name);
        };
        Ok(Self { source: Source::Volume { docker: m.docker.clone(), kind: found.kind, source: found.source }, label, stem, extension: "tar.gz" })
    }

    async fn save(&self, cancel: &Cancel, file: &Path, rules: &Rules) -> anyhow::Result<u64> {
        match &self.source {
            Source::Database(d) => d.save(cancel, file, rules.minutes, rules.low_priority).await,
            Source::Volume { docker, source, .. } => volumes::save(cancel, docker, source, file).await,
        }
    }
}

/// Deletes the copies in storages. True when none is left.
async fn delete_stored(app: &App, b: &Backup, slug: &str) -> bool {
    let mut all = true;
    for id in b.stored() {
        if let (Ok(Some(storage)), Some(name)) = (Storage::load(app, &id).await, &b.filename) {
            all &= storage.delete(&key(&storage, slug, name)).await.is_ok();
        }
    }
    all
}

/// Deletes a backup's file, here and in the storages that have it. A file of the same name in another storage of
/// the service is not its own.
pub async fn delete_files(app: &App, b: &Backup) -> anyhow::Result<()> {
    let Some(file) = b.file() else { return Ok(()) };
    let _ = tokio::fs::remove_file(file).await;
    let slug: Option<String> = sqlx::query_scalar("select slug from service where id = $1").bind(&b.service_id).fetch_optional(&app.db).await?;
    if let Some(slug) = slug {
        delete_stored(app, b, &slug).await;
    }
    Ok(())
}

/// Opens a backup that is only in a storage: one that is down does not lose it, when another has a copy.
pub async fn open_stored(app: &App, b: &Backup) -> anyhow::Result<Option<Found>> {
    let slug: Option<String> = sqlx::query_scalar("select slug from service where id = $1").bind(&b.service_id).fetch_optional(&app.db).await?;
    let (Some(slug), Some(name)) = (slug, &b.filename) else { return Ok(None) };
    for id in b.stored() {
        if let Ok(Some(storage)) = Storage::load(app, &id).await
            && let Ok(Some(found)) = storage.open(&key(&storage, &slug, name)).await
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn tell(app: &Shared, s: &Service, event: &'static str, e: Event) {
    notify_later(app, s.organization_id.clone(), event, Event { service_id: Some(s.id.clone()), ..e });
}

/// Backs up databases before a deployment. One that fails stops it before anything changes.
pub async fn before_deploy(run: &Run, ids: &[Value]) -> anyhow::Result<()> {
    let (app, log) = (&run.app, &run.log);
    for id in ids.iter().filter_map(Value::as_str) {
        let Some(s) = Service::load(&app.db, id).await?.filter(|s| s.r#type == "database") else { continue };
        if s.status != "running" {
            log.line(format!("Not backing up {}: it is not running", s.name));
            continue;
        }
        log.step(format!("Backing up {}", s.name));
        let backup = new_id();
        sqlx::query("insert into backup (id, service_id, trigger) values ($1, $2, 'pre-deploy')").bind(&backup).bind(id).execute(&app.db).await?;
        if let Err(e) = take::take(app, &run.cancel, &backup, None, &Value::Null).await {
            run.cancel.check()?;
            bail!("The backup of {} failed, so nothing was deployed: {e:#}", s.name);
        }
        let name: Option<String> = sqlx::query_scalar("select filename from backup where id = $1").bind(&backup).fetch_one(&app.db).await?;
        log.line(format!("Backed up {}: {}", s.name, name.unwrap_or_default()));
    }
    Ok(())
}

/// Copies the data of a database container made outside Serve into a service of the same engine and account: it
/// is dumped while it runs, and restored as an import.
pub async fn copy_outside(run: &Run, m: &crate::machine::Machine, s: &Service, from: &crate::deploy::handoff::Handoff) -> anyhow::Result<()> {
    use crate::databases::{commands::Creds, users};
    let (app, log) = (&run.app, &run.log);
    let creds = Creds { tls: false, ..crate::databases::container::creds(app, s) };
    let all = if creds.backup_databases(std::slice::from_ref(&creds.database), false).is_some() && users::has_users(&creds.engine) {
        let found = users::listed(&m.docker, &from.container_id, &creds, &format!("Could not list the databases of {}", from.name)).await?;
        let mut all = found.databases;
        all.push(creds.database.clone());
        all.sort();
        all.dedup();
        Some(all)
    } else {
        None
    };
    log.line(format!("Copying {} from {}, which keeps running", all.as_ref().map_or_else(|| "the data".into(), |a| a.join(", ")), from.name));
    let dump = all.as_ref().and_then(|a| creds.backup_databases(a, false)).unwrap_or_else(|| creds.backup());
    let filename = format!("{}-copy-{}.{}", s.slug, stamp(), dump.1);
    let file = file_of(&s.id, &filename);
    tokio::fs::create_dir_all(folder().join(&s.id)).await?;
    let source = Database::with(m.docker.clone(), from.container_id.clone(), creds, dump);
    let size = match source.save(&run.cancel, &file, None, false).await {
        Ok(size) => size,
        Err(e) => {
            let _ = tokio::fs::remove_file(&file).await;
            return Err(e);
        }
    };
    log.line(format!("Dumped {}", crate::deploy::size(size)));
    let id = new_id();
    sqlx::query("insert into backup (id, service_id, trigger, status, filename, size, checksum, databases, log) values ($1, $2, 'import', 'success', $3, $4, $5, $6, $7)")
        .bind(&id)
        .bind(&s.id)
        .bind(&filename)
        .bind(i64::try_from(size)?)
        .bind(checksum(&file).await?)
        .bind(all.filter(|a| a.len() > 1).map(|a| json!(a)))
        .bind(format!("Copied from the container {}\n", from.name))
        .execute(&app.db)
        .await?;
    restore::restore(app, &run.cancel, &id, database::Options::default(), &database::Touched::new()).await?;
    log.line("Restored the copy");
    Ok(())
}

/// Backups that Serve's own end cut off: failed, and what they left half done is put right. `waiting`: the ones
/// whose job is still to run. `ran`: restores that were running.
pub async fn recover(app: &App, waiting: &[String], ran: &[String]) -> anyhow::Result<()> {
    #[derive(FromRow)]
    struct Cut {
        id: String,
        service_id: String,
        filename: Option<String>,
        trigger: String,
        size: Option<i64>,
    }
    let cut: Vec<Cut> = sqlx::query_as(
        "update backup set status = 'failed', error = 'The worker restarted during this backup.', finished_at = now() where status = 'running' and id <> all($1) returning id, service_id, filename, trigger, size",
    )
    .bind(waiting)
    .fetch_all(&app.db)
    .await?;
    for b in cut {
        remove_partial(app, &b.id, &b.service_id, b.filename.as_deref().filter(|_| b.trigger != "import" || b.size.is_none())).await?;
    }
    // Opened copies of encrypted backups.
    let mut dirs = tokio::fs::read_dir(folder()).await.ok();
    while let Some(dir) = match &mut dirs {
        Some(d) => d.next_entry().await?,
        None => None,
    } {
        let Ok(mut files) = tokio::fs::read_dir(dir.path()).await else { continue };
        while let Some(f) = files.next_entry().await? {
            if f.file_name().to_string_lossy().starts_with(".restoring-") {
                let _ = tokio::fs::remove_file(f.path()).await;
            }
        }
    }
    let restores: Vec<String> =
        sqlx::query_scalar("update backup set restore_status = 'failed', restored_at = now() where restore_status = 'running' and id <> all($1) returning id")
            .bind(waiting)
            .fetch_all(&app.db)
            .await?;
    for id in restores.iter().filter(|r| ran.contains(r)) {
        start_stopped(app, id).await?;
    }
    Ok(())
}

/// The file of a backup that did not end goes, and the plain one beside it that was being encrypted.
async fn remove_partial(app: &App, id: &str, service_id: &str, filename: Option<&str>) -> anyhow::Result<()> {
    let Some(name) = filename else { return Ok(()) };
    for name in [name, name.trim_end_matches(crypt::SUFFIX)] {
        let _ = tokio::fs::remove_file(file_of(service_id, name)).await;
    }
    sqlx::query("update backup set filename = null where id = $1").bind(id).execute(&app.db).await?;
    Ok(())
}

/// Containers that the restore of a volume had stopped.
async fn start_stopped(app: &App, id: &str) -> anyhow::Result<()> {
    let Some(b) = Backup::load(&app.db, id).await? else { return Ok(()) };
    if let (Some(ids), Some(s)) = (b.restore_stopped.filter(|i| !i.is_empty()), Service::load(&app.db, &b.service_id).await?) {
        if let Ok(m) = app.machine(&s.server_id).await {
            volumes::start_again(&m.docker, &ids).await;
        }
        sqlx::query("update backup set restore_stopped = null where id = $1").bind(id).execute(&app.db).await?;
    }
    Ok(())
}

/// A backup, restore or import whose job ended without it: stopped, or past its time.
pub async fn settle(app: &App, id: &str, why: &str) -> anyhow::Result<()> {
    let Some(b) = Backup::load(&app.db, id).await? else { return Ok(()) };
    if b.status == "running" {
        sqlx::query("update backup set status = 'failed', error = $2, finished_at = now() where id = $1 and status = 'running'").bind(id).bind(why).execute(&app.db).await?;
        remove_partial(app, id, &b.service_id, b.filename.as_deref().filter(|_| b.trigger != "import" || b.size.is_none())).await?;
    }
    if b.restore_status.as_deref() == Some("running") {
        sqlx::query("update backup set restore_status = 'failed', restored_at = now() where id = $1 and restore_status = 'running'").bind(id).execute(&app.db).await?;
        start_stopped(app, id).await?;
    }
    Ok(())
}

#[cfg(test)]
mod live;
