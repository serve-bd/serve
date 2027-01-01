//! Jobs from the queue: which one is next, how long it may take, and what is put right when it does not end.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use anyhow::anyhow;
use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::FromRow;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::tasks;
use crate::{
    App, Shared, backups, cloudflare,
    dashboard::Service,
    databases::{branches, copy},
    deploy::{self, Cancel, queue as deploys},
    domains::certificates,
    git, images, instance, mesh, notify, proxy,
    servers::{relay, rotate, setup, updates},
    services::lifecycle::{self, Gone},
    stacks, status,
};

#[derive(Debug, Clone, FromRow)]
pub struct Job {
    pub id: String,
    pub r#type: String,
    pub payload: Value,
    pub concurrency_key: Option<String>,
    attempts: i32,
    max_attempts: i32,
}

impl Job {
    fn text(&self, key: &str) -> &str {
        self.payload[key].as_str().unwrap_or_default()
    }

    fn is_backup(&self) -> bool {
        matches!(self.r#type.as_str(), "backup.run" | "backup.restore" | "backup.import")
    }
}

struct Running {
    job: Job,
    cancel: Cancel,
    /// Where a deployment is built, for the slots of each server.
    build_server: Option<String>,
}

#[derive(Clone)]
pub struct Worker {
    app: Shared,
    running: Arc<Mutex<HashMap<String, Running>>>,
    wake: Arc<Notify>,
}

/// Jobs beside deployments that run at once.
const OTHERS: usize = 4;
const BUILDS: i32 = 2;
/// After the stop a deployment still puts the version before back, and notes how it ended.
const GRACE: Duration = Duration::from_secs(60);

/// A deployment (d) of a service (s) that builds an image: apps from git, a Dockerfile or uploaded files, and stacks (they
/// may build some of their parts). To go back uses an earlier image, apps from an image only pull, and databases never
/// build.
const MAKES_IMAGE: &str = "(d.rollback_of is null and (s.type = 'compose' or (s.type = 'app' and s.source->>'type' in ('git', 'dockerfile', 'upload'))))";

impl Worker {
    pub fn new(app: Shared) -> Self {
        Self { app, running: Arc::default(), wake: Arc::default() }
    }

    fn running(&self) -> MutexGuard<'_, HashMap<String, Running>> {
        self.running.lock().expect("nothing panics while it is held")
    }

    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Stops a deployment.
    pub fn cancel(&self, deployment_id: &str) {
        for r in self.running().values().filter(|r| r.job.r#type == "deploy" && r.job.text("deploymentId") == deployment_id) {
            tracing::info!("Cancelling deployment {deployment_id}");
            r.cancel.cancel();
        }
    }

    pub async fn take_jobs(&self, stop: &CancellationToken) {
        while !stop.is_cancelled() {
            let taken = match self.next().await {
                Ok(Some(job)) => {
                    self.clone().start(job).await;
                    true
                }
                Ok(None) => false,
                Err(e) => {
                    tracing::error!("No job could be taken: {e:#}");
                    false
                }
            };
            if !taken {
                tokio::select! {
                    () = self.wake.notified() => {}
                    () = tokio::time::sleep(Duration::from_secs(2)) => {}
                    () = stop.cancelled() => {}
                }
            }
        }
    }

    /// Takes the next job that can run. One with the key of another waits for that one. A deployment waits while its own
    /// build server is full, unless it builds nothing or someone forced it: other servers go on.
    async fn next(&self) -> anyhow::Result<Option<Job>> {
        let limits: HashMap<String, i32> = sqlx::query_as::<_, (String, i32)>("select id, build_concurrency from server").fetch_all(&self.app.db).await?.into_iter().collect();
        let (keys, full, others) = {
            let running = self.running();
            let mut builds: HashMap<&str, i32> = HashMap::new();
            for id in running.values().filter_map(|r| r.build_server.as_deref()) {
                *builds.entry(id).or_default() += 1;
            }
            let full: Vec<String> = builds.into_iter().filter(|(id, n)| *n >= limits.get(*id).copied().unwrap_or(BUILDS).max(1)).map(|(id, _)| id.to_owned()).collect();
            let keys: Vec<String> = running.values().filter_map(|r| r.job.concurrency_key.clone()).collect();
            (keys, full, running.values().filter(|r| r.job.r#type != "deploy").count())
        };
        let sql = format!(
            "update job set status = 'running', locked_at = now(), attempts = attempts + 1
             where id = (
               select j.id from job j where j.status = 'pending' and j.run_at <= now() and ($1 or j.type = 'deploy')
                 and not (j.type = 'deploy' and coalesce(j.payload->>'force', '') <> 'true' and coalesce((
                   select coalesce(nullif(s.distribution->>'buildServerId', ''), s.server_id) from deployment d join service s on s.id = d.service_id
                   where d.id = j.payload->>'deploymentId' and {MAKES_IMAGE}), '') = any($2))
                 and (j.concurrency_key is null or (j.concurrency_key <> all($3)
                   and not exists (select 1 from job r where r.status = 'running' and r.concurrency_key = j.concurrency_key)))
               order by j.run_at, j.created_at for update skip locked limit 1)
             returning id, type, payload, concurrency_key, attempts, max_attempts"
        );
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(others < OTHERS).bind(full).bind(keys).fetch_optional(&self.app.db).await?)
    }

    async fn start(self, job: Job) {
        let build_server = if job.r#type == "deploy" {
            let sql = format!(
                "select coalesce(nullif(s.distribution->>'buildServerId', ''), s.server_id) from deployment d join service s on s.id = d.service_id where d.id = $1 and {MAKES_IMAGE}"
            );
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(job.text("deploymentId")).fetch_optional(&self.app.db).await.ok().flatten()
        } else {
            None
        };
        let cancel = Cancel::default();
        self.running().insert(job.id.clone(), Running { job: job.clone(), cancel: cancel.clone(), build_server });
        tokio::spawn(async move {
            if let Err(e) = self.run(&job, &cancel).await {
                tracing::error!("Job {} could not be finished: {e:#}", job.id);
            }
            self.running().remove(&job.id);
            self.wake();
        });
    }

    async fn run(&self, job: &Job, cancel: &Cancel) -> anyhow::Result<()> {
        let (started, db) = (Instant::now(), &self.app.db);
        let minutes = minutes_of(&self.app, job).await.unwrap_or_else(|_| minutes(&job.r#type));
        let mut work = tokio::spawn({
            let (app, job, cancel) = (self.app.clone(), job.clone(), cancel.clone());
            async move { do_it(&app, &job, &cancel).await }
        });
        let Ok(done) = tokio::time::timeout(Duration::from_secs(minutes * 60), &mut work).await else {
            // A job past its time is told to stop, and has a moment to wind down. Then it failed whether or not it came
            // back: that lets the jobs with the same key go on. What it left half done is put right as after a restart.
            let what = if job.r#type == "deploy" {
                "the deployment ran past its time limit (its server's, or Serve's default)"
            } else {
                "the job ran longer than its time limit and looked stuck"
            };
            let why = format!("Stopped after {minutes} minutes: {what}.");
            tracing::warn!("{} {} ran past its {minutes} minute limit; stopping it", job.r#type, job.id);
            cancel.time_out(why.clone());
            // A backup that went on would meet the next one on the same database: its commands are stopped, and its key stays
            // taken until it came back.
            if job.is_backup() {
                let _ = work.await;
            } else if tokio::time::timeout(GRACE, &mut work).await.is_err() {
                work.abort();
            }
            // Only while it still runs: one that ended meanwhile noted that itself.
            sqlx::query("update job set status = 'failed', error = $2, finished_at = now() where id = $1 and status = 'running'").bind(&job.id).bind(&why).execute(db).await?;
            return put_right(&self.app, job, &why).await;
        };
        let done = done.unwrap_or_else(|e| Err(anyhow!("{e}")));
        let error = done.err().map(|e| format!("{e:#}").chars().take(4000).collect::<String>());
        sqlx::query(
            "update job set status = case when $2::text is null then 'done' when attempts < max_attempts then 'pending' else 'failed' end, error = $2,
               run_at = case when $2::text is not null then now() + attempts * interval '30 seconds' else run_at end, finished_at = now() where id = $1",
        )
        .bind(&job.id)
        .bind(&error)
        .execute(db)
        .await?;
        match error {
            None => tracing::info!("{} {} done in {}ms", job.r#type, job.id, started.elapsed().as_millis()),
            Some(e) => tracing::warn!("{} {} failed: {}", job.r#type, job.id, e.lines().next().unwrap_or_default()),
        }
        Ok(())
    }

    /// Waits for what runs; what takes too long is stopped. Deployments still put the version before back.
    pub async fn finish(&self) {
        let wait = async |seconds: u64| {
            let end = Instant::now() + Duration::from_secs(seconds);
            while !self.running().is_empty() && Instant::now() < end {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        wait(25).await;
        self.running().values().for_each(|r| r.cancel.cancel());
        wait(20).await;
    }
}

fn read<T: DeserializeOwned>(v: &Value) -> anyhow::Result<T> {
    Ok(serde_json::from_value(v.clone())?)
}

/// Boxed: the largest of them would set the size of every job.
fn do_it<'a>(app: &'a Shared, job: &'a Job, cancel: &'a Cancel) -> BoxFuture<'a, anyhow::Result<()>> {
    let p = &job.payload;
    let is_last = job.attempts >= job.max_attempts;
    match job.r#type.as_str() {
        "deploy" => Box::pin(async move { deploy::run::run(app, job.text("deploymentId"), cancel.clone()).await }),
        "service.stop" => Box::pin(async move { lifecycle::stop(app, job.text("serviceId")).await }),
        "service.start" => Box::pin(async move { start(app, job.text("serviceId"), None).await }),
        "service.restart" => Box::pin(async move { lifecycle::restart(app, job.text("serviceId")).await }),
        "service.delete" => Box::pin(async move { lifecycle::destroy(app, &read::<Gone>(p)?).await }),
        // ponytail: outside each service's own key; a single stop or start that is clicked meanwhile may meet it.
        "environment.control" => Box::pin(async move {
            for group in read::<Vec<Vec<String>>>(&p["groups"])? {
                let each = group.iter().map(async |id| if p["command"] == "stop" { lifecycle::stop(app, id).await } else { start(app, id, p["userId"].as_str()).await });
                for done in futures_util::future::join_all(each).await {
                    if let Err(e) = done {
                        tracing::warn!("environment.control: {e:#}");
                    }
                }
            }
            Ok(())
        }),
        "environment.copy-data" => Box::pin(async move { copy::environment(app, cancel, p).await }),
        "stack.advance" => Box::pin(async move { stacks::run::advance(app, p).await }),
        "preview.database" => Box::pin(async move { copy::prepare_preview(app, cancel, p, false).await }),
        "database.branch" => Box::pin(async move { branches::work(app, p).await }),
        "certificate.issue" => Box::pin(async move { certificates::issue(app, job.text("certificateId")).await }),
        "certificate.retire" => Box::pin(async move { certificates::retire(app, job.text("certificateId")).await }),
        "certificate.renew-all" => Box::pin(async move { Ok(certificates::renew_due(app).await?) }),
        "backup.run" => Box::pin(async move { backups::take::take(app, cancel, job.text("backupId"), None, &p["choice"]).await }),
        "backup.verify" => Box::pin(async move { backups::verify::verify(app, cancel, job.text("backupId")).await }),
        "backup.restore" => {
            Box::pin(async move { backups::restore::restore(app, cancel, job.text("backupId"), backups::import::options(app, p), &backups::database::Touched::new()).await })
        }
        "backup.import" => Box::pin(async move { backups::import::import(app, cancel, job.text("backupId"), p).await }),
        "proxy.sync" => Box::pin(async move { proxy::sync_all(app).await }),
        "proxy.switch" => Box::pin(async move { proxy::switch(app, job.text("serverId"), proxy::Kind::read(job.text("to"))).await }),
        "cleanup" => Box::pin(async move {
            let trigger = if p["full"] == true { "manual" } else { "schedule" };
            super::clean(app, trigger, p["serverId"].as_str().unwrap_or(crate::machine::LOCAL)).await.map(drop)
        }),
        "image.scan" => Box::pin(async move { images::scan::scan(app, job.text("serviceId")).await }),
        "ssh-key.rotate" => Box::pin(async move { rotate::rotate(app, job.text("keyId")).await }),
        "task.run" => Box::pin(async move { tasks::run(app, job.text("runId")).await }),
        "server.setup" => Box::pin(async move { setup::run(app, job.text("serverId"), p["installDocker"] == true).await }),
        "server.os-updates" if p["op"] == "install" => Box::pin(updates::install(app, job.text("serverId"), &p["what"])),
        "server.os-updates" => Box::pin(async move {
            updates::check(app, job.text("serverId")).await?;
            if p["notify"] == true { updates::tell(app, job.text("serverId")).await } else { Ok(()) }
        }),
        "instance.backup" => Box::pin(async move { instance::backups::run(app, job.text("backupId"), &|line| tracing::info!("instance backup: {line}")).await }),
        "instance.update" => Box::pin(async move { instance::updates::run(app, job.text("to")).await }),
        "notification.deliver" => Box::pin(async move { notify::attempt(app, job.text("deliveryId"), false).await.map(drop) }),
        "status.notify" => Box::pin(async move {
            let to = status::subscribers::Audience { subscribers: p["notify"] != false, kinds: read(&p["kinds"])?, channels: read(&p["channels"])? };
            status::subscribers::tell(app, job.text("noticeId"), job.text("event"), to).await
        }),
        "status.outage" => Box::pin(async move {
            let times = sqlx::query_as("select started_at, resolved_at from incident where id = $1").bind(job.text("incidentId")).fetch_optional(&app.db).await?;
            let Some((started, resolved)) = times else { return Ok(()) };
            status::subscribers::tell_outage(app, job.text("serviceId"), job.text("incidentId"), started, resolved).await
        }),
        "commit.status" => Box::pin(async move { git::status::report(app, job.text("deploymentId"), p["status"].as_str(), is_last).await }),
        "github.inactive" => Box::pin(async move { git::status::mark_inactive(app, p, is_last).await }),
        "mesh.sync" => Box::pin(async move { mesh::sync(app, mesh::sync::Scope::default()).await }),
        "tunnel.sync" => Box::pin(async move { relay::sync(app).await }),
        "cloudflare-tunnel.settle" => Box::pin(async move {
            let ids = |v: &Value| v.as_array().into_iter().flatten().filter_map(|i| i.as_str().map(str::to_owned)).collect::<Vec<_>>();
            cloudflare::tunnels::settle(app, &ids(&p["sync"]), &ids(&p["remove"])).await
        }),
        other => Box::pin(async move { Err(anyhow!("There is no job {other}.")) }),
    }
}

/// Its containers may have been removed outside Serve: then the start becomes a deployment.
async fn start(app: &Shared, id: &str, user_id: Option<&str>) -> anyhow::Result<()> {
    if !lifecycle::start(app, id).await? {
        deploys::queue(app, id, "manual", deploys::New { user_id: user_id.map(str::to_owned), ..Default::default() }).await?;
    }
    Ok(())
}

/* Time */

/// The most minutes that a job may take. They only catch jobs that are stuck, never slow ones: one that waits for an
/// answer that never comes would else hold its key, and with it each later deployment or backup, until a restart. Copies
/// of data take as long as there is data, so they get the most.
fn minutes(kind: &str) -> u64 {
    match kind {
        // A safety backup, the restore and, when that fails, putting the safety backup back.
        "backup.import" => 18 * 60,
        "backup.run" | "backup.restore" | "environment.copy-data" | "preview.database" | "database.branch" | "instance.backup" | "instance.update" => 6 * 60,
        // A stack can run many images, and the list of holes is downloaded first.
        "image.scan" => 3 * 60,
        "deploy" | "server.setup" | "server.os-updates" | "task.run" | "environment.control" => 2 * 60,
        "ssh-key.rotate" | "proxy.switch" | "proxy.sync" | "certificate.issue" | "certificate.renew-all" => 30,
        "certificate.retire" | "mesh.sync" | "tunnel.sync" | "notification.deliver" => 15,
        "commit.status" | "github.inactive" => 5,
        _ => 60,
    }
}

/// The same with what the job's own settings say: it outlives the limit of a build, a backup or a task.
async fn minutes_of(app: &App, job: &Job) -> sqlx::Result<u64> {
    let base = minutes(&job.r#type);
    let of = |m: Option<f64>, more: f64| m.filter(|m| *m > 0.0).map_or(base, |m| base.max((m + more).ceil() as u64));
    let db = &app.db;
    Ok(match job.r#type.as_str() {
        "deploy" => {
            let row: Option<(Option<f64>, Option<i32>)> = sqlx::query_as(
                "select (s.build->>'buildTimeoutMinutes')::float8, v.deploy_timeout_minutes from deployment d join service s on s.id = d.service_id left join server v on v.id = s.server_id where d.id = $1",
            )
            .bind(job.text("deploymentId"))
            .fetch_optional(db)
            .await?;
            let (build, server) = row.unwrap_or_default();
            // The server's own limit is its owner's choice: it wins, longer or shorter.
            server.and_then(|m| u64::try_from(m).ok()).filter(|m| *m > 0).unwrap_or_else(|| of(build, 60.0))
        }
        "task.run" => {
            let seconds: Option<i32> = sqlx::query_scalar("select t.timeout_seconds from task_run r join scheduled_task t on t.id = r.task_id where r.id = $1")
                .bind(job.text("runId"))
                .fetch_optional(db)
                .await?;
            of(seconds.map(|s| (f64::from(s) / 60.0).ceil()), 15.0)
        }
        "backup.run" => {
            let own: Option<Option<f64>> = sqlx::query_scalar(
                "select (case when b.target is null then s.database->>'backupTimeoutMinutes' else s.compose_backups->b.target->>'timeoutMinutes' end)::float8
                 from backup b join service s on s.id = b.service_id where b.id = $1",
            )
            .bind(job.text("backupId"))
            .fetch_optional(db)
            .await?;
            of(own.flatten(), 60.0)
        }
        _ => base,
    })
}

/* After one that did not end */

/// A service's state from its containers, for a start or a stop that never ended.
pub async fn settle_service(app: &App, id: &str, pending: &str) -> anyhow::Result<()> {
    if let Some(s) = Service::load(&app.db, id).await?.filter(|s| s.status == pending) {
        lifecycle::settle_from_containers(app, &s).await;
    }
    Ok(())
}

pub async fn fail_proxy_switch(app: &App, server_id: &str, line: &str) -> sqlx::Result<()> {
    sqlx::query(
        "update server set proxy_switch = proxy_switch || jsonb_build_object('state', 'failed', 'finishedAt', $2::text, 'log', coalesce(proxy_switch->>'log', '') || $3::text || E'\\n')
         where id = $1 and proxy_switch->>'state' = 'running'",
    )
    .bind(server_id)
    .bind(instance::now_iso())
    .bind(line)
    .execute(&app.db)
    .await
    .map(drop)
}

pub async fn fail_branch(app: &App, id: &str, why: &str) -> sqlx::Result<()> {
    sqlx::query("update database_branch set status = 'failed', error = $2, updated_at = now() where id = $1 and status in ('creating', 'resetting', 'deleting')")
        .bind(id)
        .bind(why)
        .execute(&app.db)
        .await
        .map(drop)
}

/// A deployment that did not end: its service runs on with the version before, when that one can.
pub async fn settle_deployment(app: &App, id: &str, service_id: &str) -> anyhow::Result<()> {
    deploys::report_commit(&app.db, id).await;
    let up = deploy::run::recover(app, id).await.unwrap_or(false);
    Ok(deploy::run::set_status(app, service_id, if up { "running" } else { "failed" }).await?)
}

/// What a job past its time left half done comes to an end.
async fn put_right(app: &Shared, job: &Job, why: &str) -> anyhow::Result<()> {
    let db = &app.db;
    match job.r#type.as_str() {
        "deploy" => {
            let id = job.text("deploymentId");
            let service: Option<String> = sqlx::query_scalar(
                "update deployment set status = 'failed', error = $2, finished_at = now() where id = $1 and status in ('building', 'deploying') returning service_id",
            )
            .bind(id)
            .bind(why)
            .fetch_optional(db)
            .await?;
            if let Some(service) = service {
                settle_deployment(app, id, &service).await?;
            }
        }
        "service.start" => settle_service(app, job.text("serviceId"), "deploying").await?,
        // Containers that went on have to be watched again: those of a stopped service are not.
        "service.stop" => settle_service(app, job.text("serviceId"), "stopped").await?,
        "task.run" => {
            sqlx::query("update task_run set status = 'failed', finished_at = now(), output = output || $2 where id = $1 and status = 'running'")
                .bind(job.text("runId"))
                .bind(format!("\n{why}"))
                .execute(db)
                .await?;
        }
        "proxy.switch" => fail_proxy_switch(app, job.text("serverId"), &format!("{why} Switch again to finish it.")).await?,
        "ssh-key.rotate" => rotate::fail(app, job.text("keyId"), why).await?,
        "server.os-updates" => updates::fail(app, job.text("serverId"), why).await?,
        "database.branch" => fail_branch(app, job.text("branchId"), why).await?,
        "preview.database" => copy::prepare_preview(app, &Cancel::default(), &job.payload, true).await?,
        "environment.copy-data" => copy::interrupted(app, &job.payload, "it ran past its time limit.").await?,
        // As a setup that failed leaves it: the look for servers tries it again.
        "server.setup" => {
            sqlx::query("update server set status = 'unreachable', status_message = $2 where id = $1 and status = 'validating'")
                .bind(job.text("serverId"))
                .bind(why)
                .execute(db)
                .await?;
        }
        "certificate.issue" => {
            sqlx::query("update certificate set status = 'failed', last_error = $2 where id = $1 and status = 'issuing'")
                .bind(job.text("certificateId"))
                .bind(why)
                .execute(db)
                .await?;
        }
        "backup.run" | "backup.restore" | "backup.import" => backups::settle(app, job.text("backupId"), why).await?,
        "backup.verify" => {
            sqlx::query("update backup set verify_status = 'failed', verify_error = $2 where id = $1 and verify_status = 'running'")
                .bind(job.text("backupId"))
                .bind(why)
                .execute(db)
                .await?;
        }
        "instance.backup" => instance::backups::fail(app, job.text("backupId"), why).await?,
        "instance.update" => instance::updates::give_up(app, &format!("==> {why} Nothing was changed.")).await?,
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::minutes;

    #[test]
    fn time_for_each_job() {
        assert_eq!((minutes("deploy"), minutes("backup.run"), minutes("service.stop"), minutes("new.kind")), (120, 360, 60, 60));
        assert!(json(serde_json::json!({ "a": 1 })) && minutes("commit.status") < minutes("mesh.sync"));
    }

    fn json(v: super::Value) -> bool {
        super::Job { id: "a".into(), r#type: "backup.run".into(), payload: v, concurrency_key: None, attempts: 1, max_attempts: 1 }.is_backup()
    }
}
