//! Backups of Serve itself: its database and its files, in one encrypted bundle.

use std::{
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use aes::Aes256;
use anyhow::{Context, bail};
use bollard::models::{ContainerCreateBody, HostConfig};
use chrono::{DateTime, Utc};
use ctr::cipher::{BlockCipherEncrypt, KeyInit as _, KeyIvInit, StreamCipher};
use ghash::{GHash, universal_hash::UniversalHash};
use serde_json::{Value, json};

use super::{data_dir, now_iso, version};
use crate::{
    App,
    backups::storage::Storage,
    common::{crypto::Cipher, ids::new_id, settings},
    docker::{self, label},
    notify::{Event, To, notify},
};

/// What of the data folder is in one. The rest is large, and made again at the next deploy or backed up on its own.
const PATHS: [&str; 6] = ["certs", "letsencrypt", "proxy", "ssh", "services", "docker-compose.yml"];
/// Left out of those. The `.env` files are variables in the clear, written again at every deploy.
const LEFT_OUT: [&str; 6] = ["proxy/logs", "services/*/repo", "services/*/builds", ".env", "services/*/.env", "services/*/*/.env"];
/// The list keeps so many.
const KEPT: usize = 50;

pub fn folder() -> PathBuf {
    data_dir().join("backups/instance")
}

/// A name from the list never leads out of the folder.
pub fn file(name: &str) -> PathBuf {
    folder().join(Path::new(name).file_name().unwrap_or_default())
}

/* The list */

async fn list(app: &App) -> anyhow::Result<Vec<Value>> {
    Ok(settings::get(&app.db, "instanceBackups").await?.and_then(|v| v.as_array().cloned()).unwrap_or_default())
}

pub async fn find(app: &App, id: &str) -> anyhow::Result<Option<Value>> {
    Ok(list(app).await?.into_iter().find(|b| b["id"] == id))
}

pub fn runs(all: &[Value]) -> bool {
    all.iter().any(|b| b["status"] == "running")
}

/// Changes the list. It is one row, so there is one writer at a time.
async fn change<T>(app: &App, f: impl FnOnce(&mut Vec<Value>) -> T) -> anyhow::Result<T> {
    let mut tx = app.db.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve:instance-backups'))").execute(&mut *tx).await?;
    let saved: Option<Value> = sqlx::query_scalar("select value from setting where key = 'instanceBackups'").fetch_optional(&mut *tx).await?;
    let mut all = saved.and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let out = f(&mut all);
    all.truncate(KEPT);
    settings::save(&mut *tx, "instanceBackups", Some(&json!(all))).await?;
    tx.commit().await?;
    Ok(out)
}

async fn patch(app: &App, id: &str, with: Value) -> anyhow::Result<()> {
    change(app, |all| {
        for b in all.iter_mut().filter(|b| b["id"] == id) {
            with.as_object().into_iter().flatten().for_each(|(k, v)| b[k] = v.clone());
        }
    })
    .await
}

/// Notes a backup that the job "instance.backup" then makes. None: one runs already, and `alone` was asked for.
pub async fn note(app: &App, trigger: &str, alone: bool) -> anyhow::Result<Option<String>> {
    let id = new_id();
    let new = json!({
        "id": id, "createdAt": now_iso(), "finishedAt": null, "status": "running", "trigger": trigger, "filename": null, "size": null,
        "s3Key": null, "s3Status": null, "error": null, "version": version(),
    });
    let added = change(app, |all| {
        let free = !(alone && runs(all));
        if free {
            all.insert(0, new);
        }
        free
    })
    .await?;
    Ok(added.then_some(id))
}

/// One the worker gave up on.
pub async fn fail(app: &App, id: &str, why: &str) -> anyhow::Result<()> {
    change(app, |all| all.iter_mut().filter(|b| b["id"] == id && b["status"] == "running").for_each(|b| give_up(b, why))).await
}

fn give_up(b: &mut Value, why: &str) {
    b["status"] = "failed".into();
    b["finishedAt"] = now_iso().into();
    b["error"] = why.into();
}

/// Those that a worker left when it stopped. Only the worker makes them, so at its start none runs. What one was
/// making goes too: the database and the keys of the certificates lie there in the clear.
pub async fn recover(app: &App) -> anyhow::Result<()> {
    if runs(&list(app).await?) {
        change(app, |all| all.iter_mut().filter(|b| b["status"] == "running").for_each(|b| give_up(b, "The worker restarted during this backup."))).await?;
    }
    if let Ok(mut all) = tokio::fs::read_dir(folder()).await {
        while let Some(entry) = all.next_entry().await? {
            if entry.file_name().to_string_lossy().starts_with(".tmp-") {
                tokio::fs::remove_dir_all(entry.path()).await?;
            }
        }
    }
    let m = app.machine(crate::machine::LOCAL).await?;
    for c in docker::of_kind(&m.docker, "instance-backup").await? {
        docker::remove_now(&m.docker, c.id.as_deref().unwrap_or_default()).await?;
    }
    Ok(())
}

pub async fn delete(app: &App, b: &Value) -> anyhow::Result<()> {
    remove_files(app, b).await;
    change(app, |all| all.retain(|x| x["id"] != b["id"])).await
}

async fn remove_files(app: &App, b: &Value) {
    if let Some(name) = b["filename"].as_str() {
        let _ = tokio::fs::remove_file(file(name)).await;
    }
    let Some(key) = b["s3Key"].as_str().filter(|_| b["s3Status"] == "uploaded") else { return };
    let gone = async {
        // Where it was sent, not where the next one goes. Older ones did not keep that.
        let id = match b["s3DestinationId"].as_str() {
            Some(id) => Some(id.to_owned()),
            None => settings::text(&app.db, "instanceBackupS3DestinationId").await?,
        };
        match Storage::load(app, id.as_deref().unwrap_or_default()).await? {
            Some(s) => s.delete(key).await,
            None => Ok(()),
        }
    };
    if let Err(e) = gone.await {
        tracing::warn!("The copy {key} of a backup of Serve: {e:#}");
    }
}

/// Those over the limit: failed ones older than the newest good one go too, one that runs never.
fn expired(all: &[Value], keep: usize) -> Vec<Value> {
    let at = |b: &Value| b["createdAt"].as_str().unwrap_or_default().to_owned();
    let mut sorted = all.to_vec();
    sorted.sort_by_key(|b| std::cmp::Reverse(at(b)));
    let newest = sorted.iter().find(|b| b["status"] == "success").map(at);
    let mut good = 0;
    sorted.retain(|b| match b["status"].as_str() {
        Some("running") => false,
        Some("success") => {
            good += 1;
            good > keep.max(1)
        }
        _ => newest.as_ref().is_some_and(|n| at(b) < *n),
    });
    sorted
}

/* Making one */

/// How the containers reach Serve's own database.
struct Own {
    env: Vec<String>,
    network: String,
}

fn own_database(network: String) -> anyhow::Result<Own> {
    let url: url::Url = std::env::var("DATABASE_URL")?.parse().context("DATABASE_URL")?;
    let decoded = |t: &str| percent_encoding::percent_decode_str(t).decode_utf8_lossy().into_owned();
    let host = url.host_str().unwrap_or("127.0.0.1").trim_matches(['[', ']']).to_owned();
    let name = decoded(url.path().trim_start_matches('/'));
    // One on this machine's own address, as in development, is reached from its network.
    let network = if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") { "host".into() } else { network };
    let env = [
        ("PGHOST", host),
        ("PGPORT", url.port().unwrap_or(5432).to_string()),
        ("PGUSER", decoded(url.username())),
        ("PGPASSWORD", decoded(url.password().unwrap_or_default())),
        ("PGDATABASE", if name.is_empty() { "postgres".into() } else { name }),
    ];
    Ok(Own { env: env.into_iter().map(|(k, v)| format!("{k}={v}")).collect(), network })
}

fn bundle_name(at: DateTime<Utc>, version: &str) -> String {
    let safe: String = version.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')).collect();
    format!("serve-{}-v{safe}.tar.gz.enc", at.format("%Y-%m-%dT%H-%M-%S"))
}

/// Dumps the database and packs it with the files, in one container: pg_dump has to be of the server's own version,
/// and root in it can read the keys that the proxy writes.
async fn write(app: &App, id: &str, log: &(dyn Fn(String) + Sync)) -> anyhow::Result<(String, u64)> {
    let (dir, data) = (folder(), data_dir());
    let work = dir.join(format!(".tmp-{id}"));
    tokio::fs::create_dir_all(&work).await?;
    let (at, own) = (Utc::now(), version());
    let mut files: Vec<&str> = PATHS.into_iter().filter(|p| data.join(p).exists()).collect();
    files.sort_unstable();
    let (server, number): (String, String) = sqlx::query_as("select current_setting('server_version'), current_setting('server_version_num')").fetch_one(&app.db).await?;
    let manifest = json!({
        "format": 1,
        "kind": "serve-instance-backup",
        "version": own,
        "commit": std::env::var("SERVE_COMMIT").ok().filter(|c| !c.is_empty()),
        "schemaVersion": crate::migrate::newest(),
        "createdAt": at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "database": { "file": "database.dump", "format": "pg_dump custom", "serverVersion": server },
        "files": files,
        "excluded": LEFT_OUT,
        "encryptionKeyIncluded": false,
    });
    tokio::fs::write(work.join("manifest.json"), serde_json::to_string_pretty(&manifest)? + "\n").await?;

    let m = app.machine(crate::machine::LOCAL).await?;
    let database = own_database(m.network())?;
    let own_folder = std::fs::metadata(&work)?;
    let owner = format!("{}:{}", own_folder.uid(), own_folder.gid());
    let mut script = vec![
        "set -e".to_owned(),
        "mkdir -p /stage".into(),
        r#"pg_dump --format=custom --no-owner --host="$PGHOST" --port="$PGPORT" --username="$PGUSER" --dbname="$PGDATABASE" --file=/stage/database.dump"#.into(),
        "cp /out/manifest.json /stage/manifest.json".into(),
    ];
    script.extend(files.iter().map(|f| format!("cp -a '/src/{f}' '/stage/{f}'")));
    script.extend(LEFT_OUT.iter().map(|e| format!("rm -rf /stage/{e}")));
    // Without "./" before the names: a restore asks for them so.
    script.extend(["cd /stage && tar -czf /out/bundle.tar.gz $(ls -A)".into(), format!("chown -R {owner} /out")]);
    let body = ContainerCreateBody {
        image: Some(format!("postgres:{}-alpine", number.parse::<u32>().unwrap_or(170_000) / 10_000)),
        entrypoint: Some(vec!["sh".into(), "-c".into()]),
        cmd: Some(vec![script.join("\n")]),
        env: Some(database.env),
        labels: Some([(label::KIND.to_owned(), "instance-backup".to_owned())].into()),
        host_config: Some(HostConfig {
            network_mode: Some(database.network),
            binds: Some(vec![format!("{}:/src:ro", data.display()), format!("{}:/out", work.display())]),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    log("Dumping the database and packing instance files".into());
    let (code, said) = docker::run_once(&m.docker, body, |_| {}).await?;
    if code != 0 {
        let lines: Vec<&str> = said.trim().lines().collect();
        let end = lines[lines.len().saturating_sub(6)..].join("\n");
        bail!(if end.is_empty() { format!("The backup container exited with code {code}.") } else { end });
    }
    let name = bundle_name(at, &own);
    let (from, to, key) = (work.join("bundle.tar.gz"), file(&name), app.cipher.derived(PURPOSE));
    let to_remove = to.clone();
    let size = tokio::task::spawn_blocking(move || seal(&from, &to, &key)).await?;
    if size.is_err() {
        // One cut off by a full disk is no backup, and no entry would lead to it.
        let _ = tokio::fs::remove_file(&to_remove).await;
    }
    let size = size?;
    tokio::fs::remove_dir_all(&work).await?;
    Ok((name, size))
}

/// Makes a noted backup, then lets those over the limit go.
pub async fn run(app: &App, id: &str, log: &(dyn Fn(String) + Sync)) -> anyhow::Result<()> {
    let trigger = find(app, id).await?.map(|b| b["trigger"].clone());
    let done = make(app, id, log).await;
    let root = settings::root_organization(&app.db).await?.unwrap_or_default();
    let event = |title: &str, body: String, ok: bool, data: Value| Event {
        title: title.into(),
        body,
        ok,
        url: Some("/settings/backups".into()),
        dedup_key: Some("instance-backup".into()),
        data,
        ..Event::default()
    };
    match &done {
        Ok((name, size, sent)) => {
            if trigger.is_none_or(|t| t != "manual") {
                let also = if *sent == Some("failed") { " (the off-site copy failed; the local copy is kept)" } else { "" };
                let data = json!({ "backupId": id, "filename": name, "size": size, "s3": sent });
                notify(app, &root, "instance.backup.success", event("Serve backup finished", format!("{name}{also}"), true, data), To::Followers).await;
            }
        }
        Err(e) => {
            let why = format!("{e:#}");
            fail(app, id, &why.chars().take(2000).collect::<String>()).await?;
            let _ = tokio::fs::remove_dir_all(folder().join(format!(".tmp-{id}"))).await;
            let body = why.chars().take(400).collect();
            notify(app, &root, "instance.backup.failed", event("Serve backup failed", body, false, json!({ "backupId": id })), To::Followers).await;
        }
    }
    let keep = settings::get(&app.db, "instanceBackupRetention").await?.and_then(|v| v.as_u64()).unwrap_or(7);
    for b in expired(&list(app).await?, usize::try_from(keep).unwrap_or(7)) {
        delete(app, &b).await?;
    }
    done.map(drop)
}

async fn make(app: &App, id: &str, log: &(dyn Fn(String) + Sync)) -> anyhow::Result<(String, u64, Option<&'static str>)> {
    let (name, size) = write(app, id, log).await?;
    patch(app, id, json!({ "filename": name, "size": size })).await?;
    let destination = settings::text(&app.db, "instanceBackupS3DestinationId").await?.filter(|d| !d.is_empty());
    let mut done = json!({ "status": "success", "error": null });
    let mut sent = None;
    if let Some(destination) = destination
        && let Some(s) = Storage::load(app, &destination).await?
    {
        let key = [s.path_prefix.trim_matches('/'), "serve-instance", &name].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("/");
        log(format!("Uploading to {}/{key}", s.label()));
        sent = Some(match s.upload(&key, &file(&name)).await {
            Ok(()) => "uploaded",
            Err(e) => {
                log(format!("Upload failed: {e:#}"));
                "failed"
            }
        });
        done["s3Key"] = json!(key);
        done["s3DestinationId"] = json!(destination);
    }
    done["s3Status"] = json!(sent);
    done["finishedAt"] = json!(now_iso());
    patch(app, id, done).await?;
    Ok((name, size, sent))
}

/* The bundle: a line that says what it is, 12 bytes, the data under AES-256-GCM, and 16 bytes that prove it */

const MAGIC: &[u8] = b"SERVEENC1\n";

/// A restore needs the instance's own key anyway, for what is encrypted in the database.
const PURPOSE: &str = "serve-instance-backup:";

/// AES-256-GCM piece by piece: the crate for it wants all of a file in memory at once.
struct Gcm {
    stream: ctr::Ctr32BE<Aes256>,
    hash: GHash,
    mask: [u8; 16],
    /// Bytes that do not fill a block yet.
    rest: Vec<u8>,
    size: u64,
}

impl Gcm {
    fn new(key: &[u8; 32], iv: &[u8; 12]) -> Self {
        let mut own = aes::Block::default();
        Aes256::new(key.into()).encrypt_block(&mut own);
        let mut first = [0; 16];
        first[..12].copy_from_slice(iv);
        first[15] = 1;
        let mut stream = ctr::Ctr32BE::<Aes256>::new(key.into(), &first.into());
        // The first block is for the proof.
        let mut mask = [0; 16];
        stream.apply_keystream(&mut mask);
        Self { stream, hash: GHash::new(&own), mask, rest: Vec::new(), size: 0 }
    }

    /// Takes sealed data.
    fn prove(&mut self, sealed: &[u8]) {
        self.size += sealed.len() as u64;
        self.rest.extend_from_slice(sealed);
        let whole = self.rest.len() / 16 * 16;
        self.hash.update_padded(&self.rest[..whole]);
        self.rest.drain(..whole);
    }

    fn proof(mut self) -> [u8; 16] {
        self.hash.update_padded(&self.rest);
        let mut end = [0; 16];
        end[8..].copy_from_slice(&(self.size * 8).to_be_bytes());
        self.hash.update_padded(&end);
        let mut out: [u8; 16] = self.hash.finalize().into();
        out.iter_mut().zip(self.mask).for_each(|(a, b)| *a ^= b);
        out
    }
}

fn seal(from: &Path, to: &Path, key: &[u8; 32]) -> anyhow::Result<u64> {
    let iv: [u8; 12] = rand::random();
    let mut input = std::fs::File::open(from)?;
    let mut out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(to)?;
    out.write_all(MAGIC)?;
    out.write_all(&iv)?;
    let (mut gcm, mut piece) = (Gcm::new(key, &iv), vec![0; 1 << 18]);
    loop {
        let n = input.read(&mut piece)?;
        if n == 0 {
            break;
        }
        gcm.stream.apply_keystream(&mut piece[..n]);
        gcm.prove(&piece[..n]);
        out.write_all(&piece[..n])?;
    }
    out.write_all(&gcm.proof())?;
    out.sync_all()?;
    Ok(out.metadata()?.len())
}

/// Opens a bundle: `serve-server open-backup <from> <to>`, for restore-instance.sh. The proof is checked before
/// anything is written.
pub fn open(from: &Path, to: &Path, secret: &str) -> anyhow::Result<()> {
    const DAMAGED: &str = "Could not decrypt: the encryption key differs from the one the backup was made with, or the file is damaged.";
    let mut input = std::fs::File::open(from)?;
    let (mut start, mut iv) = ([0; MAGIC.len()], [0; 12]);
    let size = input.metadata()?.len();
    let head = (MAGIC.len() + iv.len()) as u64;
    if size < head + 16 || input.read_exact(&mut start).is_err() || start != MAGIC {
        bail!("Not an encrypted Serve backup.");
    }
    input.read_exact(&mut iv)?;
    let key = Cipher::new(secret).derived(PURPOSE);
    let mut piece = vec![0; 1 << 18];
    let mut each = |input: &mut std::fs::File, f: &mut dyn FnMut(&mut [u8]) -> std::io::Result<()>| -> anyhow::Result<()> {
        let mut data = input.take(size - head - 16);
        loop {
            let n = data.read(&mut piece)?;
            if n == 0 {
                return Ok(());
            }
            f(&mut piece[..n])?;
        }
    };
    let mut gcm = Gcm::new(&key, &iv);
    each(&mut input, &mut |sealed| {
        gcm.prove(sealed);
        Ok(())
    })?;
    let mut tag = [0; 16];
    input.read_exact(&mut tag)?;
    if gcm.proof() != tag {
        bail!(DAMAGED);
    }
    input.seek(SeekFrom::Start(head))?;
    let mut out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(to)?;
    let mut gcm = Gcm::new(&key, &iv);
    each(&mut input, &mut |sealed| {
        gcm.stream.apply_keystream(sealed);
        out.write_all(sealed)
    })?;
    Ok(out.sync_all()?)
}

#[cfg(test)]
mod tests {
    use aes_gcm::{Aes256Gcm, aead::Aead};

    use super::*;

    #[test]
    fn bundles() {
        let dir = std::env::temp_dir().join(new_id());
        std::fs::create_dir_all(&dir).unwrap();
        let key = Cipher::new("secret").derived(PURPOSE);
        let (plain, sealed, back) = (dir.join("a"), dir.join("b"), dir.join("c"));
        for size in [0, 1, 16, 31, 300_000] {
            let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            std::fs::write(&plain, &data).unwrap();
            assert_eq!(seal(&plain, &sealed, &key).unwrap(), size as u64 + 38);
            // As the crate opens it in one piece.
            let all = std::fs::read(&sealed).unwrap();
            let iv: [u8; 12] = all[10..22].try_into().unwrap();
            assert_eq!(Aes256Gcm::new(&key.into()).decrypt(&iv.into(), &all[22..]).unwrap(), data);
            open(&sealed, &back, "secret").unwrap();
            assert_eq!(std::fs::read(&back).unwrap(), data);
        }
        std::fs::remove_file(&back).unwrap();
        assert!(open(&sealed, &back, "other").unwrap_err().to_string().contains("differs") && !back.exists());
        assert!(open(&plain, &back, "secret").unwrap_err().to_string().contains("Not an encrypted"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_goes() {
        let b = |id: &str, day: u32, status: &str| json!({ "id": id, "createdAt": format!("2026-01-0{day}T00:00:00.000Z"), "status": status });
        let all = [b("e", 5, "running"), b("d", 4, "success"), b("c", 3, "failed"), b("b", 2, "success"), b("a", 1, "running")];
        let ids = |keep| expired(&all, keep).iter().map(|b| b["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!((ids(1), ids(2), ids(0)), (vec!["c".into(), "b".into()], vec!["c".to_owned()], vec!["c".to_owned(), "b".to_owned()]));
        assert_eq!(bundle_name("2026-01-02T03:04:05Z".parse().unwrap(), "1.2.3-beta.1+x/"), "serve-2026-01-02T03-04-05-v1.2.3-beta.1x.tar.gz.enc");
    }
}
