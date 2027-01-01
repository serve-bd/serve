//! Making a backup, and removing the old ones.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use tokio::fs;

use super::{Backup, Journal, Part, Rules, checksum, crypt, delete_stored, file_of, folder, key, stamp, tell};
use crate::{
    App, Shared,
    backups::storage::Storage,
    dashboard::Service,
    databases::{branches::copy_name, engines, users},
    deploy::Cancel,
    notify::Event,
};

/// Every database there is when the backup runs, new ones included.
pub const ALL: &str = "*";

/// The databases of a service's branches, on the same server. They have backups of their own.
pub async fn branch_databases(app: &App, service_id: &str) -> sqlx::Result<Vec<String>> {
    let rows: Vec<(String, sqlx::types::Json<Vec<String>>, String)> =
        sqlx::query_as("select database, extra_databases, name from database_branch where service_id = $1").bind(service_id).fetch_all(&app.db).await?;
    Ok(rows.into_iter().flat_map(|(main, more, name)| std::iter::once(main).chain(more.0.into_iter().map(move |d| copy_name(&d, &name)))).collect())
}

/// The databases a backup can take: the main one and the others of the server. None: they cannot be listed.
pub async fn choices(app: &App, s: &Service) -> anyhow::Result<Option<Vec<String>>> {
    let Ok(found) = users::databases(app, s).await else { return Ok(None) };
    let copies = branch_databases(app, &s.id).await?;
    let cfg = s.database();
    // Many keep data in PostgreSQL's own database too.
    let own = (cfg["engine"] == "postgres").then_some("postgres");
    let mut all: Vec<String> = found.into_iter().chain([cfg["database"].as_str(), own].into_iter().flatten().map(str::to_owned)).collect();
    all.retain(|d| !d.is_empty() && !copies.contains(d));
    all.sort();
    all.dedup();
    Ok(Some(all))
}

/// What a saved choice takes now. None: the engine's usual backup, which is the main database, or every one of
/// MongoDB. Chosen databases that are gone are left out, with a line in the log.
async fn databases_now(app: &App, s: &Service, asked: Option<Vec<String>>, log: &Journal) -> anyhow::Result<Option<Vec<String>>> {
    let cfg = s.database();
    let engine = cfg["engine"].as_str().unwrap_or_default();
    let main = cfg["database"].as_str().unwrap_or_default();
    let Some(asked) = asked.filter(|a| !a.is_empty() && users::has_users(engine)) else { return Ok(None) };
    let mut chosen = asked.clone();
    if asked.iter().any(|d| d == ALL) {
        // With every one, "!name" leaves one out.
        let skip: Vec<&str> = asked.iter().filter_map(|d| d.strip_prefix('!')).collect();
        // One archive of MongoDB has them all; with some left out they go one by one.
        if skip.is_empty() && engine == "mongodb" {
            return Ok(None);
        }
        let Some(mut all) = choices(app, s).await? else {
            log.line("Could not list the databases of the server: backing up the main database only.").await;
            return Ok(None);
        };
        all.retain(|d| !skip.contains(&d.as_str()));
        if !skip.is_empty() {
            log.line(&format!("Leaving out {}.", skip.join(", "))).await;
        }
        if all.is_empty() {
            log.line("Every database is left out: backing up the main database.").await;
            return Ok(None);
        }
        chosen = all;
    }
    if chosen == [main] && engine != "mongodb" {
        return Ok(None);
    }
    let Ok(found) = users::databases(app, s).await else { return Ok(Some(chosen)) };
    let is_there = |d: &String| found.contains(d) || (d == main && engine != "mongodb") || (d == "postgres" && engine == "postgres");
    let (kept, gone): (Vec<String>, Vec<String>) = chosen.into_iter().partition(is_there);
    for d in gone {
        log.line(&format!("Left out {d}: the server has no database by that name any more.")).await;
    }
    Ok(Some(kept).filter(|k| !k.is_empty()))
}

/// Settings for one backup only. The saved ones still say what is kept of the old ones.
fn with_choice(s: &Service, choice: &Value) -> Service {
    let mut s = s.clone();
    if let (Some(cfg), Some(choice)) = (s.database.as_mut().and_then(Value::as_object_mut), choice.as_object()) {
        for (from, to) in [("s3DestinationId", "s3DestinationId"), ("copies", "backupCopyDestinationIds"), ("local", "backupLocal"), ("users", "backupUsers")] {
            if let Some(v) = choice.get(from) {
                cfg.insert(to.into(), v.clone());
            }
        }
        if choice.get("encrypt") == Some(&Value::Bool(false)) {
            cfg.remove("backupPassphrase");
        }
    }
    s
}

/// Takes a backup. `protect`: one that must stay: a safety backup is made before it is restored.
pub async fn take(app: &Shared, cancel: &Cancel, id: &str, protect: Option<&str>, choice: &Value) -> anyhow::Result<()> {
    let Some(b) = Backup::load(&app.db, id).await? else { return Ok(()) };
    let Some(saved) = Service::load(&app.db, &b.service_id).await? else { return Ok(()) };
    if b.target.is_none() && saved.database.is_none() {
        return Ok(());
    }
    let mut label = saved.name.clone();
    let Err(e) = make(app, cancel, &b, &saved, protect, choice, &mut label).await else { return Ok(()) };
    let why: String = format!("{e:#}").chars().take(2000).collect();
    sqlx::query("update backup set status = 'failed', error = $2, finished_at = now(), filename = null where id = $1").bind(id).bind(&why).execute(&app.db).await?;
    let failed = Event {
        title: format!("Backup of {label} failed"),
        body: why.chars().take(400).collect(),
        url: Some(b.page(&saved)),
        error: Some(why),
        dedup_key: Some(format!("backup:{}:{}", saved.id, b.target.as_deref().unwrap_or_default())),
        data: json!({ "backupId": id }),
        ..Event::default()
    };
    tell(app, &saved, "backup.failed", failed);
    Err(e)
}

async fn set_name(app: &App, id: &str, name: &str) -> sqlx::Result<()> {
    sqlx::query("update backup set filename = $2 where id = $1").bind(id).bind(name).execute(&app.db).await.map(drop)
}

async fn make(app: &Shared, cancel: &Cancel, b: &Backup, saved: &Service, protect: Option<&str>, choice: &Value, label: &mut String) -> anyhow::Result<()> {
    let log = Journal::of(app, &b.id);
    let target = b.target.as_deref();
    let own = target.is_none() && choice.is_object();
    let s = if own { with_choice(saved, choice) } else { saved.clone() };
    let rules = Rules::of(app, &s, target)?;
    let asked = b.chosen().or_else(|| super::names(&s.database()["backupDatabases"]));
    let databases = if target.is_none() { databases_now(app, &s, asked, &log).await? } else { None };
    let part = Part::open(app, cancel, &s, target, databases.as_deref()).await?;
    label.clone_from(&part.label);
    // What it takes, not what was asked for.
    if target.is_none() && (databases.is_some() || b.databases.is_some()) {
        sqlx::query("update backup set databases = $2 where id = $1").bind(&b.id).bind(databases.as_ref().map(|d| json!(d))).execute(&app.db).await?;
    }
    // Two that start in the same second have files of their own.
    let mut name = format!("{}-{}-{}.{}", part.stem, stamp(), &b.id[b.id.len().saturating_sub(6)..], part.extension);
    let mut file = file_of(&s.id, &name);
    // Known before it is written, so that a partial one can be removed after a restart.
    set_name(app, &b.id, &name).await?;
    fs::create_dir_all(folder().join(&s.id)).await?;
    let work = async {
        let mut size = part.save(cancel, &file, &rules).await?;
        let mut hint = None;
        if let Some(passphrase) = &rules.passphrase {
            // The plain file never leaves this machine, and does not stay.
            let plain = std::mem::replace(&mut file, file_of(&s.id, &format!("{name}{}", crypt::SUFFIX)));
            name += crypt::SUFFIX;
            set_name(app, &b.id, &name).await?;
            let done = crypt::encrypt(&plain, &file, passphrase).await;
            fs::remove_file(&plain).await?;
            done?;
            size = fs::metadata(&file).await?.len();
            hint = Some(crypt::hint(&app.cipher, passphrase));
            log.line("Encrypted with the backup passphrase").await;
        }
        let sum = checksum(&file).await?;
        log.line(&format!("Dumped {name} ({size} bytes, SHA-256 {})", &sum[..12])).await;

        // An upload that fails leaves the file here; the backup still counts.
        let mut failed = Vec::new();
        let mut put = async |id: &str, main: bool| -> Option<&'static str> {
            let storage = match Storage::load(app, id).await {
                Ok(Some(s)) => s,
                Ok(None) => return None,
                Err(e) => {
                    log.line(&format!("Upload failed: {e:#}")).await;
                    failed.push("the storage".to_owned());
                    return Some("failed");
                }
            };
            let what = if main { ("Uploaded", "Upload") } else { ("Copied", "Copy") };
            match cancel.or(storage.upload(&key(&storage, &s.slug, &name), &file)).await {
                Ok(()) => {
                    log.line(&format!("{} to {}", what.0, storage.label())).await;
                    Some("uploaded")
                }
                Err(e) => {
                    log.line(&format!("{} to {} failed: {e:#}", what.1, storage.label())).await;
                    failed.push(storage.bucket);
                    Some("failed")
                }
            }
        };
        let status = match &rules.destination {
            Some(id) => put(id, true).await,
            None => None,
        };
        let mut copies = Vec::new();
        for id in &rules.copies {
            if let Some(status) = put(id, false).await {
                copies.push(json!({ "destinationId": id, "status": status }));
            }
        }
        cancel.check()?;
        let uploaded = status == Some("uploaded");
        sqlx::query(
            "update backup set status = 'success', filename = $2, size = $3, checksum = $4, key_hint = $5, copies = $6, destination = $7, s3_status = $8, finished_at = now() where id = $1",
        )
        .bind(&b.id)
        .bind(&name)
        .bind(i64::try_from(size)?)
        .bind(&sum)
        .bind(hint)
        .bind(Some(copies).filter(|c| !c.is_empty()).map(Value::from))
        .bind(rules.destination.as_deref().filter(|_| uploaded).unwrap_or("local"))
        .bind(status)
        .execute(&app.db)
        .await?;
        if own && !rules.local && uploaded {
            fs::remove_file(&file).await?;
        }
        anyhow::Ok((failed, size, status))
    }
    .await;
    let (failed, size, status) = match work {
        Ok(done) => done,
        Err(e) => {
            let _ = fs::remove_file(&file).await;
            return Err(e);
        }
    };
    // It is there: old ones that stay do not undo it.
    let kept = if own { Rules::of(app, saved, None)? } else { rules };
    if let Err(e) = clean(app, &s.id, target, if kept.local { kept.keep } else { 0 }, kept.keep_stored, protect, &b.id).await {
        log.line(&format!("Removing old backups failed: {e:#}")).await;
    }
    let page = Some(b.page(&s));
    let target = target.unwrap_or_default();
    if !failed.is_empty() {
        let e = Event {
            title: format!("Backup of {label} was not uploaded to {}", failed.join(", ")),
            body: format!("{name} is on the server; see its log for the error."),
            url: page,
            dedup_key: Some(format!("backup-upload:{}:{target}", s.id)),
            data: json!({ "backupId": b.id, "filename": name, "buckets": failed }),
            ..Event::default()
        };
        tell(app, &s, "backup.failed", e);
    } else if b.trigger == "schedule" {
        let e = Event {
            title: format!("Backup of {label} finished"),
            body: name.clone(),
            ok: true,
            url: page,
            dedup_key: Some(format!("backup:{}:{target}", s.id)),
            data: json!({ "backupId": b.id, "filename": name, "size": size, "s3": status }),
            ..Event::default()
        };
        tell(app, &s, "backup.success", e);
    }
    Ok(())
}

/// Which files go: here, and in the storages. `keep` 0: they are only in a storage, so a file goes once it is
/// uploaded. `own`: the backups of one kind, the newest first.
fn old(own: &[Backup], keep: i64, keep_stored: i64) -> Vec<(&Backup, bool, bool)> {
    let count = |n: i64| usize::try_from(n.max(1)).unwrap_or(1);
    let here: Vec<&str> = own.iter().take(count(keep)).map(|b| b.id.as_str()).collect();
    let away: Vec<&str> = own.iter().filter(|b| !b.stored().is_empty()).take(count(keep_stored)).map(|b| b.id.as_str()).collect();
    // The newest that was restored in a test: all later ones could be broken.
    let proven = own.iter().find(|b| b.verify_status.as_deref() == Some("passed")).map(|b| b.id.as_str());
    own.iter()
        .filter(|b| b.filename.is_some())
        .map(|b| {
            let stored = !b.stored().is_empty();
            let id = b.id.as_str();
            let from_here = if keep == 0 { stored } else { !here.contains(&id) && proven != Some(id) };
            (b, from_here, stored && !away.contains(&id) && proven != Some(id))
        })
        .collect()
}

/// Removes old backups: the newest `keep` stay here, and the newest `keep_stored` in the storages.
async fn clean(app: &App, service_id: &str, target: Option<&str>, keep: i64, keep_stored: i64, protect: Option<&str>, this: &str) -> anyhow::Result<()> {
    let rows: Vec<Backup> = sqlx::query_as("select * from backup where service_id = $1 and status = 'success' and target is not distinct from $2 order by created_at desc")
        .bind(service_id)
        .bind(target)
        .fetch_all(&app.db)
        .await?;
    let slug: Option<String> = sqlx::query_scalar("select slug from service where id = $1").bind(service_id).fetch_optional(&app.db).await?;
    // Each kind counts alone: many deployments never push out the scheduled ones, nor backups of some databases
    // the full ones. Files someone imported stay, and so do safety backups: after a restore that went wrong, one
    // can be all that is left of the data. One that waits for its restore stays too.
    let mut kinds: BTreeMap<(bool, Option<Vec<String>>), Vec<Backup>> = BTreeMap::new();
    for b in rows {
        let is_free = !["import", "pre-import"].contains(&b.trigger.as_str()) && Some(b.id.as_str()) != protect && b.restore_status.as_deref() != Some("running");
        if is_free {
            let mut databases = b.chosen();
            if let Some(d) = &mut databases {
                d.sort();
            }
            kinds.entry((b.trigger == "pre-deploy", databases)).or_default().push(b);
        }
    }
    for own in kinds.values() {
        // The one that was just made counts, and stays whatever its date.
        for (b, from_here, from_storage) in old(own, keep, keep_stored).into_iter().filter(|(b, ..)| b.id != this || keep == 0) {
            if from_here && let Some(file) = b.file() {
                let _ = fs::remove_file(file).await;
            }
            let mut gone = b.stored().is_empty();
            if from_storage
                && let Some(slug) = &slug
                // One that cannot be deleted stays listed, so the next backup tries again.
                && delete_stored(app, b, slug).await
            {
                gone = true;
                sqlx::query("update backup set s3_status = 'deleted', destination = 'local', copies = null where id = $1").bind(&b.id).execute(&app.db).await?;
            }
            if from_here && gone {
                sqlx::query("delete from backup where id = $1").bind(&b.id).execute(&app.db).await?;
            }
        }
    }
    Ok(())
}

/// The label of an engine.
pub fn engine_label(engine: &str) -> &str {
    engines::engine(engine).map_or(engine, |e| &e.label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backup(id: &str, stored: bool, verified: bool) -> Backup {
        Backup {
            id: id.into(),
            service_id: "s".into(),
            status: "success".into(),
            filename: Some(id.into()),
            size: None,
            checksum: None,
            key_hint: None,
            copies: None,
            verify_status: verified.then(|| "passed".into()),
            destination: if stored { "d" } else { "local" }.into(),
            trigger: "schedule".into(),
            target: None,
            databases: None,
            restore_status: None,
            restore_stopped: None,
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn what_goes() {
        let all = [backup("a", true, false), backup("b", false, false), backup("c", true, false), backup("d", true, true), backup("e", true, false)];
        let shown = |keep, stored| {
            old(&all, keep, stored).into_iter().map(|(b, h, s)| format!("{}{}{}", b.id, if h { "H" } else { "" }, if s { "S" } else { "" })).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(shown(2, 1), "a b cHS d eHS");
        // Only in the storage: a file that was not uploaded stays.
        assert_eq!(shown(0, 2), "aH b cH dH eHS");
        assert_eq!(shown(9, 9), "a b c d e");
    }
}
