//! What a schedule starts: tasks of services, restarts, backups of databases and stacks, and of Serve itself.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use anyhow::Context;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{
    App, Shared,
    access::limits,
    common::{cron, ids::new_id, settings},
    dashboard::Service,
    docker::{
        console,
        exec::{self, How},
    },
    instance,
    notify::{Event, notify_later},
    worker::queue::{Job, enqueue},
};

/// What is kept of an output.
const KEEP: usize = 256_000;

/// The end of a text, cut between two characters.
fn end(text: &str, most: usize) -> &str {
    let from = text.len().saturating_sub(most);
    &text[(from..).find(|i| text.is_char_boundary(*i)).unwrap_or(0)..]
}

/// Runs a task once: the job "task.run".
pub async fn run(app: &Shared, run_id: &str) -> anyhow::Result<()> {
    let db = &app.db;
    let row: Option<(String, String, Option<String>, Option<String>, Option<String>, Option<i32>)> = sqlx::query_as(
        "select r.service_id, r.command, t.id, t.name, t.compose_service, t.timeout_seconds from task_run r left join scheduled_task t on t.id = r.task_id where r.id = $1 and r.status = 'running'",
    )
    .bind(run_id)
    .fetch_optional(db)
    .await?;
    let Some((service_id, command, task_id, name, part, seconds)) = row else { return Ok(()) };
    let service = Service::load(db, &service_id).await?;
    let (sender, mut parts) = mpsc::channel::<Vec<u8>>(64);
    // Its output is saved as it grows, so a page can follow a long run.
    let follow = async {
        let (mut all, mut saved) = (Vec::new(), Instant::now());
        while let Some(part) = parts.recv().await {
            all.extend_from_slice(&part);
            if all.len() > 2 * KEEP {
                all.drain(..all.len() - KEEP);
            }
            if saved.elapsed() > Duration::from_secs(2) {
                saved = Instant::now();
                let text = String::from_utf8_lossy(&all).replace('\0', "");
                let _ = sqlx::query("update task_run set output = $2 where id = $1 and status = 'running'").bind(run_id).bind(end(&text, KEEP)).execute(db).await;
            }
        }
    };
    let work = async {
        let s = service.as_ref().context("Service no longer exists.")?;
        let t = console::pick(app, s, part.as_deref(), None).await?;
        let limit = Duration::from_secs(u64::try_from(seconds.unwrap_or(3600)).unwrap_or(3600));
        exec::run_with(&t.machine.docker, &t.id, &command, How { limit: Some(limit), parts: Some(sender), keep: KEEP, ..How::default() }).await
    };
    let (done, ()) = tokio::join!(work, follow);
    let (code, output) = match done {
        Ok(o) => (o.code, format!("{}{}", o.text, if o.timed_out { "\nTask timed out." } else { "" })),
        Err(e) => (1, format!("{e:#}\n")),
    };
    let (output, status) = (output.replace('\0', ""), if code == 0 { "success" } else { "failed" });
    sqlx::query("update task_run set status = $2, exit_code = $3, output = $4, finished_at = now() where id = $1")
        .bind(run_id)
        .bind(status)
        .bind(i32::try_from(code).unwrap_or(1))
        .bind(end(&output, KEEP))
        .execute(db)
        .await?;
    if let Some(id) = &task_id {
        sqlx::query("update scheduled_task set last_run_at = now(), last_status = $2 where id = $1").bind(id).bind(status).execute(db).await?;
        sqlx::query("delete from task_run where task_id = $1 and id not in (select id from task_run where task_id = $1 order by started_at desc limit 50)")
            .bind(id)
            .execute(db)
            .await?;
    }
    if let Some(s) = service.filter(|_| status == "failed") {
        let lines: Vec<&str> = output.trim().lines().collect();
        let last: String = lines[lines.len().saturating_sub(5)..].join("\n").chars().take(500).collect();
        let e = Event {
            title: format!("Task {} failed on {}", name.as_deref().unwrap_or(&command), s.name),
            body: if last.is_empty() { format!("Exit code {code}") } else { last },
            url: Some(format!("/projects/{}/services/{}/tasks", s.project_id, s.id)),
            service_id: Some(s.id.clone()),
            data: json!({ "taskId": task_id, "runId": run_id, "exitCode": code }),
            ..Event::default()
        };
        notify_later(app, s.organization_id.clone(), "task.failed", e);
    }
    Ok(())
}

/// Queues a run of a task.
pub async fn start(app: &App, service_id: &str, task_id: &str, command: &str, trigger: &str, user_id: Option<&str>) -> sqlx::Result<String> {
    let id = new_id();
    sqlx::query("insert into task_run (id, service_id, task_id, command, trigger, user_id) values ($1, $2, $3, $4, $5, $6)")
        .bind(&id)
        .bind(service_id)
        .bind(task_id)
        .bind(command)
        .bind(trigger)
        .bind(user_id)
        .execute(&app.db)
        .await?;
    enqueue(&app.db, Job { kind: "task.run", payload: json!({ "runId": id }), key: Some(&format!("task:{task_id}")), ..Job::default() }).await?;
    Ok(id)
}

/* Schedules */

/// Whether a schedule fired in the last minute. Once for each time: `key` names what it is for.
fn fired(key: String, cron: &str, zone: &str, now: DateTime<Utc>) -> bool {
    static LAST: LazyLock<Mutex<HashMap<String, DateTime<Utc>>>> = LazyLock::new(Mutex::default);
    let mut last = LAST.lock().expect("nothing panics while it is held");
    let Some(at) = cron::due(cron, zone, now, last.get(&key).copied()) else { return false };
    last.insert(key, at);
    true
}

async fn zone(app: &App) -> anyhow::Result<String> {
    Ok(settings::text(&app.db, "timezone").await?.unwrap_or_else(|| "UTC".into()))
}

pub async fn due(app: &Shared) -> anyhow::Result<()> {
    let (db, now, zone) = (&app.db, Utc::now(), zone(app).await?);
    let tasks: Vec<(String, String, String, String)> = sqlx::query_as("select id, service_id, command, schedule from scheduled_task where enabled").fetch_all(db).await?;
    for (id, service, command, schedule) in tasks {
        if !fired(format!("task:{id}"), &schedule, &zone, now) {
            continue;
        }
        // One that still runs, or waits behind another, leaves this one out: a task that is slower than its schedule would
        // fill the queue for good.
        let busy: bool = sqlx::query_scalar("select exists (select 1 from task_run where task_id = $1 and status = 'running')").bind(&id).fetch_one(db).await?;
        if !busy {
            start(app, &service, &id, &command, "schedule", None).await?;
        }
    }
    let restarts: Vec<(String, String)> =
        sqlx::query_as("select id, runtime->>'restartSchedule' from service where status = 'running' and coalesce(runtime->>'restartSchedule', '') <> ''").fetch_all(db).await?;
    for (id, schedule) in restarts {
        if fired(format!("restart:{id}"), &schedule, &zone, now) {
            enqueue(db, Job { kind: "service.restart", payload: json!({ "serviceId": id }), key: Some(&format!("service:{id}")), ..Job::default() }).await?;
        }
    }
    // Runs that nothing ends any more.
    sqlx::query("update task_run set status = 'failed', finished_at = now(), output = 'Interrupted.' where status = 'running' and started_at < now() - interval '1 day'")
        .execute(db)
        .await?;
    Ok(())
}

/// Backups of databases, and of the databases and volumes of stacks and apps, each by its own schedule.
pub async fn backups(app: &Shared) -> anyhow::Result<()> {
    let (db, now, zone) = (&app.db, Utc::now(), zone(app).await?);
    let all: Vec<(String, String, Option<Value>, Option<Value>)> = sqlx::query_as(
        "select s.id, p.organization_id, case when s.type = 'database' then s.database end, case when s.type <> 'database' then s.compose_backups end
         from service s join project p on p.id = s.project_id where s.database is not null or s.compose_backups is not null",
    )
    .fetch_all(db)
    .await?;
    for (service, organization, database, parts) in all {
        let own = database.and_then(|d| d["backupSchedule"].as_str().map(|s| (None, s.to_owned())));
        let of_parts = parts.as_ref().and_then(Value::as_object).into_iter().flatten().filter_map(|(key, cfg)| Some((Some(key.clone()), cfg["schedule"].as_str()?.to_owned())));
        for (target, schedule) in own.into_iter().chain(of_parts) {
            if schedule.is_empty() || !fired(format!("backup:{service}:{}", target.as_deref().unwrap_or_default()), &schedule, &zone, now) {
                continue;
            }
            // A full backup storage leaves it out, and the organization is told.
            if !limits::has_room(app, &organization, "backupStorage").await? {
                continue;
            }
            let id = new_id();
            sqlx::query("insert into backup (id, service_id, target, trigger) values ($1, $2, $3, 'schedule')").bind(&id).bind(&service).bind(&target).execute(db).await?;
            enqueue(db, Job { kind: "backup.run", payload: json!({ "backupId": id }), key: Some(&format!("backup:{service}")), ..Job::default() }).await?;
        }
    }
    Ok(())
}

/// A backup of Serve itself.
pub async fn instance_backup(app: &Shared) -> anyhow::Result<()> {
    let Some(schedule) = settings::text(&app.db, "instanceBackupSchedule").await? else { return Ok(()) };
    if fired("instance".into(), &schedule, &zone(app).await?, Utc::now())
        && let Some(id) = instance::backups::note(app, "schedule", true).await?
    {
        enqueue(&app.db, Job { kind: "instance.backup", payload: json!({ "backupId": id }), key: Some("instance-backup"), ..Job::default() }).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn once_for_each_time() {
        let at = |t: &str| t.parse::<DateTime<Utc>>().unwrap();
        let fire = |t: &str| fired("test".into(), "0 3 * * *", "UTC", at(t));
        assert!(fire("2027-01-01T03:00:01Z") && !fire("2027-01-01T03:00:40Z") && !fire("2027-01-01T12:00:00Z") && fire("2027-01-02T03:00:01Z"));
        assert_eq!((end("aéb", 2), end("aéb", 3), end("ab", 9)), ("b", "éb", "ab"));
    }
}
