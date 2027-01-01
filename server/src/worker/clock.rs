//! Rounds of the worker: never two of one at once, never stuck for more than an hour, and noted for Settings → Jobs.

use std::{pin::Pin, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::Shared;

/// A server that never answers must not stop a round for good.
const MOST: Duration = Duration::from_secs(3600);

type Work = Arc<dyn Fn(Shared) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> + Send + Sync>;

pub struct Clock {
    app: Shared,
    stop: CancellationToken,
}

#[derive(Clone)]
struct Round {
    app: Shared,
    name: &'static str,
    every: Duration,
    work: Work,
    busy: Arc<Mutex<()>>,
}

impl Clock {
    pub fn new(app: &Shared, stop: &CancellationToken) -> Self {
        Self { app: app.clone(), stop: stop.clone() }
    }

    fn round<F: Future<Output = anyhow::Result<()>> + Send + 'static>(&self, every: Duration, name: &'static str, work: impl Fn(Shared) -> F + Send + Sync + 'static) -> Round {
        Round { app: self.app.clone(), name, every, work: Arc::new(move |app| Box::pin(work(app))), busy: Arc::default() }
    }

    /// `first`: how long until the first round.
    pub fn every<F: Future<Output = anyhow::Result<()>> + Send + 'static>(
        &self,
        every: Duration,
        first: Duration,
        name: &'static str,
        work: impl Fn(Shared) -> F + Send + Sync + 'static,
    ) {
        let (round, stop) = (self.round(every, name, work), self.stop.clone());
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + first, every);
            while stop.run_until_cancelled(ticks.tick()).await.is_some() {
                round.start();
            }
        });
    }

    /// For cron schedules: just after the start of each minute, like cron itself, so a job set for 12:15 starts then and
    /// not up to a minute later. The half second keeps a clock that fires a little early inside the new minute.
    pub fn every_minute<F: Future<Output = anyhow::Result<()>> + Send + 'static>(&self, name: &'static str, work: impl Fn(Shared) -> F + Send + Sync + 'static) {
        let (round, stop) = (self.round(Duration::from_secs(60), name, work), self.stop.clone());
        tokio::spawn(async move {
            loop {
                let into = u64::try_from(Utc::now().timestamp_millis().rem_euclid(60_000)).unwrap_or(0);
                if stop.run_until_cancelled(tokio::time::sleep(Duration::from_millis(60_500 - into))).await.is_none() {
                    return;
                }
                round.start();
            }
        });
    }
}

impl Round {
    fn start(&self) {
        let round = self.clone();
        tokio::spawn(async move {
            let Ok(_mine) = round.busy.try_lock() else { return round.note_left_out().await };
            let at = Utc::now();
            let work = (round.work)(round.app.clone());
            // On its own, so one that breaks ends only itself.
            let mut work = tokio::spawn(work);
            let error = match tokio::time::timeout(MOST, &mut work).await {
                Ok(Ok(Ok(()))) => None,
                Ok(Ok(Err(e))) => Some(format!("{e:#}")),
                Ok(Err(e)) => Some(e.to_string()),
                Err(_) => {
                    work.abort();
                    Some("No end after an hour, so the next run may start. A server that does not answer is the usual reason.".into())
                }
            };
            if let Some(e) = &error {
                tracing::error!("{} failed: {e}", round.name);
            }
            round.note(at, error.map(|e| e.chars().take(2000).collect())).await;
        });
    }

    fn interval(&self) -> i32 {
        i32::try_from(self.every.as_millis()).unwrap_or(i32::MAX)
    }

    async fn note(&self, at: DateTime<Utc>, error: Option<String>) {
        let took = i32::try_from((Utc::now() - at).num_milliseconds()).unwrap_or(i32::MAX);
        let _ = sqlx::query(
            "insert into scheduler_run as r (name, interval_ms, last_started_at, last_finished_at, last_duration_ms, last_error, last_failed_at, runs, failures)
             values ($1, $2, $3, now(), $4, $5, case when $5::text is not null then now() end, 1, ($5::text is not null)::int)
             on conflict (name) do update set interval_ms = excluded.interval_ms, last_started_at = excluded.last_started_at, last_finished_at = excluded.last_finished_at,
               last_duration_ms = excluded.last_duration_ms, last_error = excluded.last_error, last_failed_at = coalesce(excluded.last_failed_at, r.last_failed_at), runs = r.runs + 1,
               failures = r.failures + excluded.failures",
        )
        .bind(self.name)
        .bind(self.interval())
        .bind(at)
        .bind(took)
        .bind(error)
        .execute(&self.app.db)
        .await;
    }

    /// The round before still goes on.
    async fn note_left_out(&self) {
        let _ = sqlx::query(
            "insert into scheduler_run as r (name, interval_ms, skipped, last_skipped_at) values ($1, $2, 1, now())
             on conflict (name) do update set skipped = r.skipped + 1, last_skipped_at = now()",
        )
        .bind(self.name)
        .bind(self.interval())
        .execute(&self.app.db)
        .await;
    }
}
