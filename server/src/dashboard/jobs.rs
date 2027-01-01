//! Background work of every organization.

use axum::{Json, extract::State};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::instance::InstanceAdmin;
use crate::{
    Shared,
    api::{iso, iso_opt},
    common::{error::Answer, settings},
};

pub async fn jobs(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Scheduler {
        name: String,
        interval_ms: i32,
        #[serde(serialize_with = "iso_opt")]
        last_started_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso_opt")]
        last_finished_at: Option<DateTime<Utc>>,
        last_duration_ms: Option<i32>,
        last_error: Option<String>,
        #[serde(serialize_with = "iso_opt")]
        last_failed_at: Option<DateTime<Utc>>,
        runs: i32,
        failures: i32,
        skipped: i32,
        #[serde(serialize_with = "iso_opt")]
        last_skipped_at: Option<DateTime<Utc>>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Job {
        id: String,
        r#type: String,
        status: String,
        #[serde(serialize_with = "iso")]
        run_at: DateTime<Utc>,
        #[serde(serialize_with = "iso_opt")]
        locked_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        #[serde(serialize_with = "iso_opt")]
        finished_at: Option<DateTime<Utc>>,
        error: Option<String>,
        attempts: i32,
        /// The service it is for, where that can be found.
        subject: Option<Value>,
    }
    #[derive(FromRow, Serialize)]
    struct Done {
        r#type: String,
        count: i32,
    }
    // The payload names a deployment, a backup or a service: the first that still exists says what the job is about.
    const JOBS: &str = "select j.id, j.type, j.status, j.run_at, j.locked_at, j.created_at, j.finished_at, j.error, j.attempts,
           case when ds.id is not null then jsonb_build_object('name', ds.name, 'href', '/projects/' || ds.project_id || '/services/' || ds.id || '/deployments/' || d.id)
             when bs.id is not null then jsonb_build_object('name', bs.name, 'href', '/projects/' || bs.project_id || '/services/' || bs.id || '/backups')
             when s.id is not null then jsonb_build_object('name', s.name, 'href', '/projects/' || s.project_id || '/services/' || s.id) end as subject
         from job j
         left join deployment d on d.id = j.payload->>'deploymentId' left join service ds on ds.id = d.service_id
         left join backup b on b.id = j.payload->>'backupId' left join service bs on bs.id = b.service_id
         left join service s on s.id = j.payload->>'serviceId' ";
    let (schedulers, active, failed, done) = tokio::try_join!(
        sqlx::query_as::<_, Scheduler>(
            "select name, interval_ms::int, last_started_at, last_finished_at, last_duration_ms::int, last_error, last_failed_at, runs::int, failures::int, skipped::int, last_skipped_at
             from scheduler_run order by name",
        )
        .fetch_all(&app.db),
        sqlx::query_as::<_, Job>(const_format::concatcp!(JOBS, "where j.status in ('pending', 'running') order by j.run_at limit 100")).fetch_all(&app.db),
        sqlx::query_as::<_, Job>(const_format::concatcp!(JOBS, "where j.status = 'failed' and j.created_at > now() - interval '7 days' order by j.created_at desc limit 100"))
            .fetch_all(&app.db),
        sqlx::query_as::<_, Done>("select type, count(*)::int as count from job where status = 'done' and created_at > now() - interval '1 day' group by type").fetch_all(&app.db),
    )?;
    let heartbeat = settings::get(&app.db, "workerHeartbeat").await?;
    Ok(Json(json!({ "heartbeat": heartbeat, "schedulers": schedulers, "active": active, "failed": failed, "done": done })))
}
