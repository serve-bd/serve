//! Queues deployments.

use chrono::{DateTime, Datelike, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, PgPool};

use crate::{
    Shared,
    access::{
        auth::role_permissions,
        permissions::{Permission, Permissions, effective_role_id},
    },
    common::{error::Result as Read, ids::new_id},
    instance::data_dir,
    notify::{Event, notify_later},
    worker::queue::{Job, enqueue},
};

/// A deployment to queue. What is left out is null.
#[derive(Debug, Clone, Default)]
pub struct New {
    pub user_id: Option<String>,
    pub rollback_of: Option<String>,
    pub commit_sha: Option<String>,
    pub commit_message: Option<String>,
    pub branch: Option<String>,
    /// A container made outside Serve that this deployment takes over.
    pub adopt: Option<Value>,
    /// Files sent by the CLI, built instead of the source.
    pub upload: Option<Value>,
    /// The id to use: an upload names its archive after the deployment before it is queued.
    pub id: Option<String>,
    /// Pull every image again.
    pub pull_images: bool,
}

/// Why a deployment was not queued.
#[derive(Debug, thiserror::Error)]
pub enum Failed {
    /// Said to the person who deploys.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Read(#[from] crate::common::error::Error),
}

pub const NO_UPLOAD: &str = "This app is deployed from the CLI and has no uploaded files yet: run serve deploy in the project folder.";

/// Queues one and returns its id. Someone who deploys is told why it cannot be; a push or hook (no
/// user) leaves a record of what was skipped.
pub async fn queue(app: &Shared, service_id: &str, trigger: &str, mut new: New) -> Result<String, Failed> {
    let db = &app.db;
    let id = new.id.clone().unwrap_or_else(new_id);
    if new.upload.is_none() && new.rollback_of.is_none() {
        match last_upload(db, service_id).await? {
            LastUpload::NotNeeded => {}
            LastUpload::Missing => return Ok(record_skipped(db, service_id, trigger, NO_UPLOAD, &new, true).await?),
            LastUpload::Found(u) => {
                New { upload: new.upload, commit_sha: new.commit_sha, commit_message: new.commit_message, branch: new.branch, .. } =
                    New { upload: Some(u.upload), commit_sha: u.commit_sha, commit_message: u.commit_message, branch: u.branch, ..New::default() };
            }
        }
    }
    let gate = gate(db, service_id, trigger, new.user_id.as_deref()).await?;
    let refuse = |reason: String, new: New| async move {
        if new.user_id.is_some() { Err(Failed::Refused(reason)) } else { Ok(record_skipped(db, service_id, trigger, &reason, &new, true).await?) }
    };
    if let Gate::Frozen(why) = gate {
        return refuse(why, new).await;
    }
    let waits = matches!(gate, Gate::Approve);
    let mut tx = db.begin().await?;
    // A rollback and a new service's first deploy always get in.
    let full = if matches!(trigger, "rollback" | "create") { None } else { queue_full(&mut tx, service_id).await? };
    if let Some(why) = full {
        tx.rollback().await?;
        return refuse(why, new).await;
    }
    sqlx::query(
        "insert into deployment (id, service_id, trigger, status, created_by, rollback_of, commit_sha, commit_message, branch, adopt, upload, pull_images)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(&id)
    .bind(service_id)
    .bind(trigger)
    .bind(if waits { "waiting" } else { "queued" })
    .bind(&new.user_id)
    .bind(&new.rollback_of)
    .bind(&new.commit_sha)
    .bind(&new.commit_message)
    .bind(&new.branch)
    .bind(&new.adopt)
    .bind(&new.upload)
    .bind(new.pull_images)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if waits {
        supersede_waiting(db, service_id, &id).await?;
        report_commit(db, &id).await;
        tell_waiting(app, service_id, &id).await?;
        return Ok(id);
    }
    // Before the deploy job: the report of its first state goes ahead of the later ones.
    report_commit(db, &id).await;
    start(db, service_id, &id, false).await?;
    Ok(id)
}

/// The worker runs a queued deployment. `force`: past the build server's limit.
pub async fn start(db: &PgPool, service_id: &str, id: &str, force: bool) -> sqlx::Result<String> {
    let payload = if force { json!({ "deploymentId": id, "force": true }) } else { json!({ "deploymentId": id }) };
    enqueue(db, Job { kind: "deploy", payload, key: Some(&format!("service:{service_id}")), ..Job::default() }).await
}

/// Why a deploy by this person would be refused right now, or None. Asked before a large upload is kept.
pub async fn refusal(db: &PgPool, service_id: &str, trigger: &str, user_id: &str) -> Result<Option<String>, Failed> {
    match gate(db, service_id, trigger, Some(user_id)).await? {
        Gate::Frozen(why) => Ok(Some(why)),
        Gate::Approve => Ok(None),
        Gate::Run => Ok(queue_full(&mut *db.begin().await?, service_id).await?),
    }
}

/* Deploys from the CLI */

#[derive(FromRow)]
pub struct Upload {
    pub upload: Value,
    pub commit_sha: Option<String>,
    pub commit_message: Option<String>,
    pub branch: Option<String>,
}

pub enum LastUpload {
    /// The service builds from its source.
    NotNeeded,
    Missing,
    Found(Upload),
}

/// The newest upload of an app deployed from the CLI whose files are still kept.
pub async fn last_upload(db: &PgPool, service_id: &str) -> sqlx::Result<LastUpload> {
    let kind: Option<Option<String>> = sqlx::query_scalar("select source->>'type' from service where id = $1").bind(service_id).fetch_optional(db).await?;
    if kind.flatten().as_deref() != Some("upload") {
        return Ok(LastUpload::NotNeeded);
    }
    let rows: Vec<Upload> =
        sqlx::query_as("select upload, commit_sha, commit_message, branch from deployment where service_id = $1 and upload is not null order by created_at desc limit 10")
            .bind(service_id)
            .fetch_all(db)
            .await?;
    let kept = |u: &Upload| u.upload["archive"].as_str().is_some_and(upload_exists);
    Ok(rows.into_iter().find(kept).map_or(LastUpload::Missing, LastUpload::Found))
}

/// Whether an uploaded archive is still on disk. Its name never leads out of the uploads folder.
pub fn upload_exists(archive: &str) -> bool {
    let plain = !archive.is_empty() && !archive.starts_with('/') && archive.split(['/', '\\']).all(|p| !matches!(p, "" | "." | ".."));
    plain && data_dir().join("uploads").join(archive).exists()
}

/* Rules */

pub enum Gate {
    Run,
    Frozen(String),
    Approve,
}

/// What the project's rules say. Rollbacks (a way back when something broke) and a new service's first
/// deploy are never held, nor are databases: their deploys follow settings and certificates, not code.
pub async fn gate(db: &PgPool, service_id: &str, trigger: &str, user_id: Option<&str>) -> Read<Gate> {
    #[derive(FromRow)]
    struct Row {
        kind: String,
        environment_id: String,
        parent: Option<String>,
        approval: Option<String>,
        rules: Option<Value>,
        organization_id: String,
    }
    if !matches!(trigger, "manual" | "redeploy" | "webhook" | "deploy-hook" | "api" | "cli") {
        return Ok(Gate::Run);
    }
    let row: Option<Row> = sqlx::query_as(
        "select s.type as kind, s.environment_id, s.parent_service_id as parent, s.deploy_approval as approval, p.deploy_rules as rules, p.organization_id
         from service s join project p on p.id = s.project_id where s.id = $1",
    )
    .bind(service_id)
    .fetch_optional(db)
    .await?;
    // Previews follow their pull request, wherever the rules apply.
    let Some(row) = row.filter(|r| r.kind != "database" && r.parent.is_none()) else { return Ok(Gate::Run) };
    let rules = row.rules.unwrap_or_default();
    if let Some(why) = frozen(&rules, &row.environment_id, Utc::now()) {
        return Ok(Gate::Frozen(why));
    }
    // The service's own choice wins over the project's.
    let waits = match row.approval.as_deref() {
        Some("always") => true,
        Some("never") => false,
        _ => rules["approval"]["enabled"] == true && applies(&rules["approval"], &row.environment_id),
    };
    let own = match user_id {
        Some(user) if waits => member_permissions(db, &row.organization_id, user).await?.is_some_and(|p| p.contains(&Permission::DeploysApprove)),
        _ => false,
    };
    // Someone who can approve deploys starts their own right away.
    Ok(if waits && !own { Gate::Approve } else { Gate::Run })
}

/// What someone may do in an organization; None when they are not in it.
pub async fn member_permissions(db: &PgPool, organization_id: &str, user_id: &str) -> Read<Option<Permissions>> {
    let role: Option<(String, Option<String>)> =
        sqlx::query_as("select role, role_id from member where organization_id = $1 and user_id = $2").bind(organization_id).bind(user_id).fetch_optional(db).await?;
    match role {
        Some((role, role_id)) => Ok(Some(role_permissions(db, organization_id, effective_role_id(&role, role_id.as_deref())).await?)),
        None => Ok(None),
    }
}

/// A rule without environments covers all of them.
fn applies(rule: &Value, environment_id: &str) -> bool {
    rule["environmentIds"].as_array().is_none_or(|ids| ids.is_empty() || ids.iter().any(|id| id == environment_id))
}

/// Why deploys to an environment are frozen at a moment, or None.
fn frozen(rules: &Value, environment_id: &str, at: DateTime<Utc>) -> Option<String> {
    let (reason, until) = freeze(rules, environment_id, at)?;
    Some(format!("Deploys are frozen{} {until}.", reason.map(|r| format!(" ({r})")).unwrap_or_default()))
}

/// A freeze of this moment: its reason, and until when.
pub fn freeze(rules: &Value, environment_id: &str, at: DateTime<Utc>) -> Option<(Option<String>, String)> {
    let freeze = &rules["freeze"];
    if freeze.is_null() || !applies(freeze, environment_id) {
        return None;
    }
    let zone_name = freeze["timezone"].as_str().filter(|z| !z.is_empty()).unwrap_or("UTC");
    let zone: Tz = zone_name.parse().unwrap_or(Tz::UTC);
    let message = |reason: Option<&str>, until: Option<DateTime<Utc>>| {
        // As people in Britain write it, where September is Sept.
        let end = until.map(|t| t.with_timezone(&zone).format("%a %-d %b, %H:%M").to_string().replace(" Sep,", " Sept,"));
        (reason.map(str::to_owned), end.map_or_else(|| "until it is turned off".into(), |t| format!("until {t} ({zone_name})")))
    };
    let now = &freeze["now"];
    if !now.is_null() {
        let until = now["until"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok());
        if until.is_none_or(|u| u > at) {
            return Some(message(now["reason"].as_str().filter(|r| !r.is_empty()), until));
        }
    }
    let windows: Vec<Window> = freeze["windows"].as_array().into_iter().flatten().filter_map(Window::read).collect();
    let covered = |t: DateTime<Utc>| {
        let local = t.with_timezone(&zone);
        let (day, minute) = (local.weekday().num_days_from_sunday(), local.hour() * 60 + local.minute());
        windows.iter().any(|w| w.covers(day, minute))
    };
    if !covered(at) {
        return None;
    }
    // The end: the first moment no window covers, looking ahead in steps of 5 minutes for 8 days.
    const STEP: i64 = 300;
    let first = (at.timestamp() + STEP - 1) / STEP * STEP;
    let end = (0..8 * 24 * 12).filter_map(|i| DateTime::from_timestamp(first + i * STEP, 0)).find(|t| !covered(*t));
    Some(message(None, end))
}

/// A weekly time without deploys. One that ends before it starts runs past midnight: Friday 22:00 to
/// 06:00 covers Saturday's early hours too.
struct Window {
    days: Vec<u32>,
    start: u32,
    end: u32,
}

impl Window {
    fn read(v: &Value) -> Option<Self> {
        let at = |key: &str| {
            let (h, m) = v[key].as_str()?.split_once(':')?;
            Some(h.parse::<u32>().ok()? * 60 + m.parse::<u32>().ok()?)
        };
        let days: Vec<u32> = v["days"].as_array()?.iter().filter_map(|d| u32::try_from(d.as_u64()?).ok()).collect();
        (!days.is_empty()).then_some(Self { days, start: at("start")?, end: at("end")? })
    }

    fn covers(&self, day: u32, minute: u32) -> bool {
        let on = |day: u32| self.days.contains(&day);
        match self.start.cmp(&self.end) {
            std::cmp::Ordering::Equal => on(day),
            std::cmp::Ordering::Less => on(day) && (self.start..self.end).contains(&minute),
            std::cmp::Ordering::Greater => (on(day) && minute >= self.start) || (on((day + 6) % 7) && minute < self.end),
        }
    }
}

/// Why a deployment cannot wait in its server's queue. Holds the queue's lock until the transaction
/// ends: of many queued at the same moment, none gets past the limit.
async fn queue_full(tx: &mut PgConnection, service_id: &str) -> sqlx::Result<Option<String>> {
    let row: Option<(String, Option<i32>, String)> = sqlx::query_as("select v.id, v.deploy_queue_limit, v.name from service s join server v on v.id = s.server_id where s.id = $1")
        .bind(service_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((server_id, Some(limit), name)) = row.filter(|r| r.1.is_some_and(|l| l != 0)) else { return Ok(None) };
    sqlx::query("select pg_advisory_xact_lock(hashtext('deploy-queue:' || $1))").bind(&server_id).execute(&mut *tx).await?;
    let waiting: i64 = sqlx::query_scalar("select count(*) from deployment d join service s on s.id = d.service_id where s.server_id = $1 and d.status = 'queued'")
        .bind(&server_id)
        .fetch_one(tx)
        .await?;
    let full = waiting >= i64::from(limit);
    Ok(full.then(|| format!("The deploy queue of {name} is full ({waiting} waiting, its limit is {limit}). Try again when some have run.")))
}

/// Keeps a deployment that never ran in the list, with the reason.
pub async fn record_skipped(db: &PgPool, service_id: &str, trigger: &str, reason: &str, new: &New, report: bool) -> sqlx::Result<String> {
    let id = new_id();
    sqlx::query(
        "insert into deployment (id, service_id, trigger, status, error, logs, commit_sha, commit_message, branch, upload, finished_at)
         values ($1, $2, $3, 'cancelled', $4, $5, $6, $7, $8, $9, now())",
    )
    .bind(&id)
    .bind(service_id)
    .bind(trigger)
    .bind(reason)
    .bind(format!("Skipped: {reason}\n"))
    .bind(&new.commit_sha)
    .bind(&new.commit_message)
    .bind(&new.branch)
    .bind(&new.upload)
    .execute(db)
    .await?;
    if report {
        report_commit(db, &id).await;
    }
    Ok(id)
}

/// A newer deploy that waits for approval replaces the older ones.
async fn supersede_waiting(db: &PgPool, service_id: &str, except: &str) -> sqlx::Result<()> {
    let skipped: Vec<String> = sqlx::query_scalar(
        "update deployment set status = 'superseded', finished_at = now(), logs = E'Skipped: a newer deployment is waiting for approval.\\n'
         where service_id = $1 and status = 'waiting' and id <> $2 returning id",
    )
    .bind(service_id)
    .bind(except)
    .fetch_all(db)
    .await?;
    for id in skipped {
        report_commit(db, &id).await;
    }
    Ok(())
}

/// Tells whoever runs a deployment to stop.
pub async fn tell_to_stop(db: &PgPool, id: &str) -> sqlx::Result<()> {
    sqlx::query("select pg_notify('serve_cancel', $1)").bind(id).execute(db).await.map(drop)
}

/// Queues a report of a deployment's state on its commit, for services built from a repository with a git
/// connection. One service's reports run in the order they were queued. A deploy never fails over it.
pub async fn report_commit(db: &PgPool, deployment_id: &str) {
    let queued = async {
        let row: Option<(String, String)> = sqlx::query_as(
            "select d.status, d.service_id from deployment d join service s on s.id = d.service_id where d.id = $1 and s.source->>'type' = 'git' and s.source->>'credentialId' <> ''",
        )
        .bind(deployment_id)
        .fetch_optional(db)
        .await?;
        if let Some((status, service)) = row {
            let payload = json!({ "deploymentId": deployment_id, "status": status });
            enqueue(db, Job { kind: "commit.status", payload, key: Some(&format!("commit-status:{service}")), attempts: 3, ..Job::default() }).await?;
        }
        Ok::<_, sqlx::Error>(())
    };
    if let Err(e) = queued.await {
        tracing::error!("[commit-status] could not queue a report for {deployment_id}: {e}");
    }
}

/// Tells the organization that a deploy waits for someone to approve it.
async fn tell_waiting(app: &Shared, service_id: &str, deployment_id: &str) -> sqlx::Result<()> {
    #[derive(FromRow)]
    struct Row {
        name: String,
        project_id: String,
        organization_id: String,
        commit_message: Option<String>,
        branch: Option<String>,
    }
    let row: Option<Row> = sqlx::query_as(
        "select s.name, s.project_id, p.organization_id, d.commit_message, d.branch from deployment d join service s on s.id = d.service_id join project p on p.id = s.project_id where d.id = $1",
    )
    .bind(deployment_id)
    .fetch_optional(&app.db)
    .await?;
    let Some(row) = row else { return Ok(()) };
    let branch = row.branch.map(|b| format!(" ({b})")).unwrap_or_default();
    let subject = row.commit_message.as_deref().and_then(|m| m.lines().next()).map(|l| format!("{}{branch}", l.chars().take(200).collect::<String>()));
    let e = Event {
        title: format!("{} is waiting for approval", row.name),
        body: subject.unwrap_or_else(|| "A deployment waits for someone to approve it.".into()),
        url: Some(format!("/projects/{}/services/{service_id}/deployments/{deployment_id}", row.project_id)),
        status: Some("waiting".into()),
        service_id: Some(service_id.into()),
        deployment_id: Some(deployment_id.into()),
        ..Event::default()
    };
    notify_later(app, row.organization_id, "deploy.waiting", e);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: &str) -> DateTime<Utc> {
        t.parse().unwrap()
    }

    #[test]
    fn freezes() {
        // Friday (5) 22:00 to 06:00 in Berlin.
        let rules = json!({ "freeze": { "windows": [{ "days": [5], "start": "22:00", "end": "06:00" }], "timezone": "Europe/Berlin", "environmentIds": ["e"] } });
        let why = |t: &str| frozen(&rules, "e", at(t));
        assert!(why("2026-09-04T19:59:00Z").is_none());
        assert_eq!(why("2026-09-04T20:00:00Z").unwrap(), "Deploys are frozen until Sat 5 Sept, 06:00 (Europe/Berlin).");
        assert!(why("2026-09-05T03:59:00Z").is_some() && why("2026-09-05T04:00:00Z").is_none() && why("2026-09-05T20:30:00Z").is_none());
        assert!(frozen(&rules, "other", at("2026-09-04T20:00:00Z")).is_none());
        let now = json!({ "freeze": { "now": { "until": null, "reason": "Holidays" }, "windows": [] } });
        assert_eq!(frozen(&now, "e", at("2026-09-04T20:00:00Z")).unwrap(), "Deploys are frozen (Holidays) until it is turned off.");
        let over = json!({ "freeze": { "now": { "until": "2026-09-04T20:00:00.000Z" }, "windows": [] } });
        assert!(frozen(&over, "e", at("2026-09-04T20:00:00Z")).is_none());
        let always = json!({ "freeze": { "windows": [{ "days": [0, 1, 2, 3, 4, 5, 6], "start": "00:00", "end": "00:00" }] } });
        assert_eq!(frozen(&always, "e", at("2026-09-04T20:00:00Z")).unwrap(), "Deploys are frozen until it is turned off.");
    }

    #[test]
    fn an_upload_stays_in_its_folder() {
        assert!(["", "../x", "/etc/passwd", "a/../../x", "a//b", "a\\..\\b"].iter().all(|a| !upload_exists(a)));
    }
}
