//! The worker: takes jobs from the queue, and does what has to be done again and again. It is the same program as the
//! server, started with SERVE_ROLE=worker.

mod balance;
mod cleanup;
mod cli_file;
mod clock;
mod jobs;
pub mod queue;
mod recover;
mod sizes;
mod tasks;
mod traffic;

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use anyhow::Context;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use sqlx::postgres::PgListener;
use tokio_util::sync::CancellationToken;

use self::clock::Clock;
use crate::{
    Shared,
    access::{ci_login, cli_login},
    backups, cloudflare,
    common::settings,
    databases, docker,
    domains::certificates,
    git, images, instance,
    machine::LOCAL,
    mesh, monitoring,
    monitoring::{agent, log_drains, metrics, request_log},
    notify, proxy,
    servers::{self, relay},
    status, tailscale,
    worker::queue::{Job, enqueue},
};

pub use self::cleanup::clean;

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

pub async fn run(app: Shared, stop: CancellationToken) -> anyhow::Result<()> {
    tracing::info!("Starting Serve worker");
    crate::migrate::run(&app.db).await?;
    let own = app.machine(LOCAL).await?;
    own.docker.ping().await.context("Docker does not answer")?;
    docker::ensure_network(&own.docker, &own.network()).await?;
    recover::run(&app).await?;
    cli_file::keep(&app, &stop);
    match proxy::sync_server(&app, LOCAL).await {
        Ok(()) => tracing::info!("Proxy ready"),
        Err(e) => tracing::error!("Proxy setup failed: {e:#}"),
    }
    // Other servers take tens of seconds each over SSH: jobs start without waiting for them.
    tokio::spawn({
        let app = app.clone();
        async move {
            match proxy::sync_others(&app).await {
                Ok(()) => tracing::info!("Remote proxies synced"),
                Err(e) => tracing::error!("Remote proxies: {e:#}"),
            }
        }
    });
    let work = jobs::Worker::new(app.clone());
    let heard = tokio::spawn(listen(app.clone(), work.clone()));
    rounds(&app, &stop);
    work.take_jobs(&stop).await;

    tracing::info!("Shutting down, waiting for running jobs...");
    work.finish().await;
    heard.abort();
    relay::stop(&app).await;
    settings::save(&app.db, "workerHeartbeat", None).await?;
    Ok(())
}

/// Hears of new jobs and of deployments to stop.
async fn listen(app: Shared, work: jobs::Worker) {
    loop {
        let Err(e) = hear(&app, &work).await;
        tracing::warn!("The job channel: {e}");
        tokio::time::sleep(5 * SECOND).await;
    }
}

async fn hear(app: &Shared, work: &jobs::Worker) -> sqlx::Result<std::convert::Infallible> {
    let mut from = PgListener::connect_with(&app.db).await?;
    from.listen_all(["serve_jobs", "serve_cancel"]).await?;
    loop {
        let said = from.recv().await?;
        if said.channel() == "serve_cancel" { work.cancel(said.payload()) } else { work.wake() }
    }
}

/// What is done again and again. The names are those of Settings → Jobs.
fn rounds(app: &Shared, stop: &CancellationToken) {
    let c = Clock::new(app, stop);
    let now = Duration::ZERO;
    c.every(15 * SECOND, now, "heartbeat", async |app| {
        let values = [("workerHeartbeat", json!(instance::now_iso())), ("workerSchemaVersion", json!(crate::migrate::newest())), ("workerVersion", json!(instance::version()))];
        Ok(settings::save_all(&app.db, &values).await?)
    });
    // One round: the state is never looked at while the limit of crashes stops a replica. One list of containers for each
    // server serves both.
    c.every(15 * SECOND, now, "monitor", async |app| {
        let lists = monitoring::containers::Lists::new(&app).await?;
        let watched = monitoring::containers::watch(&app, &lists).await;
        monitoring::containers::limit_crashes(&app, &lists).await.and(watched)
    });
    c.every(MINUTE, now, "servers", async |app| probe(&app).await);
    c.every(MINUTE, MINUTE, "host-ports", async |app| proxy::sync_relays(&app).await);
    c.every(MINUTE, now, "tunnels", async |app| cloudflare::tunnels::check(&app).await);
    // A GitHub App keeps the webhook address that it was made with; this follows the dashboard's domain.
    c.every(HOUR, now, "github-app-hooks", async |app| git::github::sync_webhooks(&app).await);
    c.every(30 * SECOND, now, "metrics", async |app| metrics::collect(&app).await);
    c.every(balance::EVERY, now, "load-balancing", async |app| balance::check(&app).await);
    c.every(MINUTE, now, "metrics-agents", async |app| agent::sync(&app).await);
    c.every(5 * MINUTE, now, "metric-rollups", async |app| Ok(metrics::add_up_recent(&app).await?));
    c.every_minute("backups", async |app| tasks::backups(&app).await);
    c.every_minute("instance-backups", async |app| tasks::instance_backup(&app).await);
    c.every(15 * SECOND, now, "update-status", async |app| instance::updates::settle(&app).await);
    c.every(MINUTE, now, "update-check", async |app| instance::updates::tick(&app).await);
    c.every_minute("tasks", async |app| tasks::due(&app).await);
    c.every(20 * SECOND, now, "analytics", async |app| traffic::read(&app).await);
    // Hourly and on its own: the cleanup can be turned off, and the request log must still end.
    c.every(HOUR, now, "request-log", async |app| Ok(request_log::prune(&app).await?));
    c.every(6 * HOUR, now, "certificates", async |app| Ok(certificates::renew_due(&app).await?));
    // One that failed (its name did not resolve yet) is asked for again once it does.
    c.every(5 * MINUTE, 5 * MINUTE, "certificate-retries", async |app| certificates::retry_failed(&app).await);
    c.every(MINUTE, now, "log-drains", async |app| log_drains::sync(&app).await);
    c.every(5 * MINUTE, now, "cleanup", async |app| cleanup::due(&app).await);
    // Weekly for each server: looks, and tells the organization about updates. It never installs.
    c.every(HOUR, HOUR, "os-updates", async |app| Ok(servers::updates::weekly(&app).await?));
    // Databases on domains: routes, certificates that were renewed, and containers that moved.
    c.every(5 * MINUTE, now, "db-allowlists", async |app| databases::allowlist::sync(&app).await);
    c.every(5 * MINUTE, now, "db-tunnels", async |app| Ok(cloudflare::tunnels::rejoin_databases(&app).await?));
    // Newer builds and versions of the images that services run: each service once a day.
    c.every(HOUR, 5 * MINUTE, "image-updates", async |app| images::updates::check_due(&app).await);
    // Servers with image scans on: each running service once a week (and after each deploy).
    c.every(HOUR, 5 * MINUTE, "image-scans", async |app| Ok(images::scan::queue_due(&app).await?));
    c.every(5 * MINUTE, now, "proxy-health", async |app| proxy::mend_all(&app).await);
    // Servers that trust Cloudflare's proxy follow its published ranges; a fetch that fails keeps the last list.
    c.every(HOUR, now, "cloudflare-ranges", async |app| proxy::follow_cloudflare(&app).await);
    // The private network: addresses for new services, servers that joined or left, agents that went missing.
    c.every(30 * SECOND, now, "mesh", async |app| mesh::sync(&app, mesh::sync::Scope::default()).await);
    // Servers that connect out: the listener runs while there are any.
    c.every(10 * SECOND, now, "server-listener", async |app| relay::sync(&app).await);
    c.every(15 * SECOND, now, "uptime", async |app| monitoring::run_due(&app).await);
    // Once a day, the newest backup of each database that asks for it is restored as a test.
    c.every(10 * MINUTE, 10 * MINUTE, "backup-proof", async |app| {
        for id in backups::verify::due(&app).await? {
            // Marked when it is queued, like a test started by hand: the next round does not queue it again.
            sqlx::query("update backup set verify_status = 'running' where id = $1").bind(&id).execute(&app.db).await?;
            enqueue(&app.db, Job { kind: "backup.verify", payload: json!({ "backupId": id }), key: Some(&format!("backup-verify:{id}")), ..Job::default() }).await?;
        }
        Ok(())
    });
    c.every(MINUTE, MINUTE, "status-maintenance", async |app| {
        status::subscribers::maintenance(&app).await?;
        Ok(status::subscribers::prune(&app).await?)
    });
    // Sign-ins of the CLI: tokens that nobody collected, and sign-ins a day past their time.
    c.every(MINUTE, MINUTE, "cli-logins", async |app| Ok(cli_login::prune(&app).await?));
    c.every(MINUTE, MINUTE, "ci-tokens", async |app| Ok(ci_login::prune(&app).await?));
    c.every(HOUR, now, "cloudflare-oauth", async |app| Ok(cloudflare::renew_idle(&app).await?));
    // Servers in a tailnet: their address, and whether Tailscale sees them.
    c.every(5 * MINUTE, now, "tailscale", async |app| tailscale::sync(&app, None).await);
    c.every(MINUTE, MINUTE, "container-health", async |app| monitoring::containers::loops(&app).await);
    c.every(MINUTE, MINUTE, "server-resources", async |app| monitoring::resources::check(&app).await);
    c.every(HOUR, HOUR, "monitoring-prune", async |app| Ok(monitoring::prune(&app).await?));
    c.every(5 * MINUTE, MINUTE, "org-disk", async |app| sizes::organizations(&app).await);
    // Sizes on the canvas: not urgent, so not in the busy first moments. A slow look (big volumes) makes the next ones wait.
    c.every(MINUTE, 30 * SECOND, "volume-sizes", async |app| sizes::volumes(&app).await);
    c.every(5 * MINUTE, 5 * MINUTE, "org-limits", async |app| sizes::limits(&app).await);
    // Summaries after quiet hours, retries that were lost and old history.
    c.every(MINUTE, MINUTE, "notifications", async |app| {
        notify::send_held(&app).await?;
        notify::retry_lost(&app).await
    });
    c.every(HOUR, HOUR, "notifications-prune", async |app| Ok(notify::prune(&app.db).await?));
}

/// Keeps the state of other servers fresh. One whose agent reports is up: its SSH is looked at every five minutes then.
async fn probe(app: &Shared) -> anyhow::Result<()> {
    static LAST: LazyLock<Mutex<HashMap<String, DateTime<Utc>>>> = LazyLock::new(Mutex::default);
    let rows: Vec<(String, String, Option<Value>)> =
        sqlx::query_as("select id, status, agent from server where not is_local and status in ('ready', 'unreachable')").fetch_all(&app.db).await?;
    let now = Utc::now();
    let due = rows.into_iter().filter(|(id, status, agent)| {
        let seen = agent.as_ref().and_then(|a| a["seenAt"].as_str()?.parse::<DateTime<Utc>>().ok());
        let reports = status == "ready" && seen.is_some_and(|t| now - t < TimeDelta::seconds(90));
        let mut last = LAST.lock().expect("nothing panics while it is held");
        let due = !reports || last.get(id).is_none_or(|t| now - *t >= TimeDelta::minutes(5));
        if due {
            last.insert(id.clone(), now);
        }
        due
    });
    let done = futures_util::future::join_all(due.map(async |(id, ..)| servers::setup::probe(app, &id).await)).await;
    done.into_iter().collect::<anyhow::Result<Vec<_>>>().map(drop)
}
