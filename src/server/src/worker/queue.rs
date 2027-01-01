//! Work for the worker: the job table.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::common::ids::new_id;

#[derive(Default)]
pub struct Job<'a> {
    pub kind: &'a str,
    pub payload: Value,
    /// Jobs with the same key run one after another.
    pub key: Option<&'a str>,
    /// Not before this time.
    pub at: Option<DateTime<Utc>>,
    /// How often it is tried; 0 counts as once.
    pub attempts: i32,
}

/// Queues a job and wakes the worker.
pub async fn enqueue(db: &PgPool, job: Job<'_>) -> sqlx::Result<String> {
    let id = new_id();
    sqlx::query("insert into job (id, type, payload, concurrency_key, run_at, max_attempts) values ($1, $2, $3, $4, coalesce($5, now()), greatest($6, 1))")
        .bind(&id)
        .bind(job.kind)
        .bind(if job.payload.is_null() { serde_json::json!({}) } else { job.payload })
        .bind(job.key)
        .bind(job.at)
        .bind(job.attempts)
        .execute(db)
        .await?;
    // A worker that misses this finds the job at its next look.
    if let Err(e) = sqlx::query("select pg_notify('serve_jobs', $1)").bind(&id).execute(db).await {
        tracing::warn!("The worker was not told about job {id}: {e}");
    }
    Ok(id)
}
