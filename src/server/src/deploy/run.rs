//! Runs a queued deployment from its start to its end.

use std::{sync::LazyLock, time::Instant};

use anyhow::Context;
use chrono::{TimeDelta, Utc};
use regex::Regex;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    Cancel, Cancelled, Failed, Run,
    app::{self, connect},
    compose, config_file, database,
    image::Deployment,
    log::Log,
};
use crate::{
    App, Shared,
    common::activity::{self, Entry},
    dashboard::{Service, effective_limits},
    deploy::{fingerprint, queue::report_commit},
    docker,
    domains::certificates,
    git, images,
    monitoring::incidents,
    notify::{Event, notify_later},
    worker::queue::{Job, enqueue},
};

/// A service's state. What says whether it ran during a deploy goes with the end of one.
pub async fn set_status(app: &App, service_id: &str, status: &str) -> sqlx::Result<()> {
    sqlx::query("update service set status = $2, up_during_deploy = up_during_deploy and $2 in ('building', 'deploying') where id = $1")
        .bind(service_id)
        .bind(status)
        .execute(&app.db)
        .await?;
    Ok(())
}

/// Takes a build slot of the organization and starts the deployment, in one step: checked alone, builds that
/// start at once could all see the last slot. None: no slot is free. False: someone took it from the queue.
async fn claim(app: &App, s: &Service, id: &str) -> anyhow::Result<Option<bool>> {
    let limits = effective_limits(&app.db, &s.organization_id).await.map_err(|e| anyhow::anyhow!("{e}"))?.0;
    let mut tx = app.db.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext($1))").bind(format!("serve-builds:{}", s.organization_id)).execute(&mut *tx).await?;
    if let Some(most) = limits["concurrentBuilds"].as_i64() {
        let running: i64 = sqlx::query_scalar(
            "select count(*) from deployment d join service s on s.id = d.service_id join project p on p.id = s.project_id
             where p.organization_id = $1 and d.status in ('building', 'deploying') and d.id <> $2",
        )
        .bind(&s.organization_id)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if running >= most.max(1) {
            return Ok(None);
        }
    }
    let taken = sqlx::query("update deployment set status = 'building', started_at = now() where id = $1 and status = 'queued'").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Some(taken.rows_affected() > 0))
}

/// What a message about a deployment tells.
async fn details(app: &App, id: &str, service_id: &str) -> sqlx::Result<Value> {
    sqlx::query_scalar(
        "select jsonb_build_object('trigger', d.trigger, 'branch', d.branch, 'commit', d.commit_sha, 'commitMessage', d.commit_message, 'author', d.commit_author, 'startedBy', u.name,
           'image', d.image, 'liveUrl', (select case when m.https or m.tunnel_id is not null then 'https' else 'http' end || '://' || m.hostname from domain m
             where m.service_id = $2 and coalesce(m.redirect_to, '') = '' order by m.is_primary desc, m.created_at limit 1))
         from deployment d left join \"user\" u on u.id = d.created_by where d.id = $1",
    )
    .bind(id)
    .bind(service_id)
    .fetch_one(&app.db)
    .await
}

/// What people can do about a failure, by what it says.
fn hint(why: &str) -> Option<&'static str> {
    static HINTS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
            ("Could not reach|ECONNREFUSED|Timed out connecting|SSH rejected", "Check that the server is online and that SSH works from the Servers page."),
            ("address pools", "Docker has no free network ranges. Remove unused networks with `docker network prune`."),
            ("no space left on device", "The disk is full. Run Clean up in Server settings or free some space."),
            ("port is already allocated|address already in use", "A published host port is already used by another container."),
            (
                "denied: requested access|unauthorized: authentication required|insufficient_scope",
                "The registry refused access. Check that the token can push and pull, and that the repository name is right.",
            ),
            ("pull access denied|manifest unknown|not found: manifest", "The image does not exist or needs registry credentials."),
            ("Authentication failed|could not read Username|Repository not found", "The repository is private or the URL is wrong. Add a git provider token."),
        ]
        .map(|(p, h)| (Regex::new(&format!("(?i){p}")).expect("the pattern is valid"), h))
        .into()
    });
    HINTS.iter().find(|(p, _)| p.is_match(why)).map(|(_, h)| *h)
}

/// The last lines of a program's output that say something.
fn tail(output: &str) -> String {
    static NOISE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#\d+ (sha256|DONE|CACHED|\[internal\])").expect("the pattern is valid"));
    let lines: Vec<&str> = output.lines().map(str::trim).filter(|l| !l.is_empty() && !NOISE.is_match(l)).collect();
    lines[lines.len().saturating_sub(6)..].join("\n")
}

/// Certificates for the domains of a service that is deployed for the first time.
async fn request_certificates(run: &Run, s: &Service) -> anyhow::Result<()> {
    let domains: Vec<(String, String)> =
        sqlx::query_as("select id, hostname from domain where service_id = $1 and https and certificate_id is null").bind(&s.id).fetch_all(&run.app.db).await?;
    for (id, name) in domains {
        let count = async || sqlx::query_scalar::<_, i64>("select count(*) from certificate").fetch_one(&run.app.db).await;
        let before = count().await?;
        match certificates::ensure_for(&run.app, &id, &s.organization_id, true).await {
            Ok(Some(_)) if count().await? > before => run.log.line(format!("Requested a certificate for {name}")),
            Ok(_) => {}
            Err(e) => run.log.line(format!("Warning: no certificate for {name}: {e:#}")),
        }
    }
    Ok(())
}

/// Runs a deployment that waits. An error is one of Serve itself; a deployment that fails is no error here.
pub async fn run(app: &Shared, id: &str, cancel: Cancel) -> anyhow::Result<()> {
    let db = &app.db;
    let Some(mut dep) = Deployment::load(app, id).await?.filter(|d| d.status == "queued") else { return Ok(()) };
    let Some(mut s) = Service::load(db, &dep.service_id).await? else { return Ok(()) };
    let newer: bool = sqlx::query_scalar(
        "select exists (select 1 from deployment d, deployment o where o.id = $1 and d.service_id = o.service_id and d.status = 'queued' and d.created_at > o.created_at and d.id <> o.id)",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    if newer {
        sqlx::query("update deployment set status = 'superseded', finished_at = now(), logs = E'Skipped: a newer deployment was queued.\\n' where id = $1")
            .bind(id)
            .execute(db)
            .await?;
        report_commit(db, id).await;
        return Ok(());
    }
    let started = Instant::now();
    match claim(app, &s, id).await? {
        Some(true) => {}
        Some(false) => return Ok(()),
        None => {
            sqlx::query("update deployment set logs = E'Waiting for a free build slot: this organization is at its limit of builds at once.\\n' where id = $1")
                .bind(id)
                .execute(db)
                .await?;
            let at = Some(Utc::now() + TimeDelta::seconds(10));
            enqueue(db, Job { kind: "deploy", payload: json!({ "deploymentId": id }), key: Some(&format!("service:{}", s.id)), at, ..Job::default() }).await?;
            return Ok(());
        }
    }
    report_commit(db, id).await;
    let before = s.status.clone();
    let busy = |status: &str| matches!(status, "building" | "deploying");
    let up = before == "running" || (busy(&before) && s.up_during_deploy);
    sqlx::query("update service set status = 'building', up_during_deploy = $2 where id = $1").bind(&s.id).bind(up).execute(db).await?;
    let run = Run { app: app.clone(), log: Log::new(db, id), cancel };
    run.log.line(format!("Deployment {id} started ({})", dep.trigger));
    if dep.adopt.is_none() && s.current_deployment_id.is_none() {
        // The first deploys after a move failed: this one takes over from the old container as well.
        dep.adopt = sqlx::query_scalar("select adopt from deployment where service_id = $1 and jsonb_typeof(adopt) = 'object' order by created_at desc limit 1")
            .bind(&s.id)
            .fetch_optional(db)
            .await?;
        if let Some(adopt) = &dep.adopt {
            sqlx::query("update deployment set adopt = $2 where id = $1").bind(id).bind(adopt).execute(db).await?;
        }
    }
    // The large parts are boxed: together they would not fit a thread's stack.
    match Box::pin(work(&run, &mut s, &dep)).await {
        Ok(()) => succeeded(&run, &s, &dep, started).await,
        Err(e) => failed(&run, &s, &dep, started, &before, e).await,
    }
}

async fn work(run: &Run, s: &mut Service, dep: &Deployment) -> anyhow::Result<()> {
    let db = &run.app.db;
    let m = Box::pin(connect(run, &s.server_id, "service's")).await?;
    if s.current_deployment_id.is_none() && !s.is_database() {
        request_certificates(run, s).await?;
    }
    let mut ran: Option<String> = None;
    match s.r#type.as_str() {
        "app" => Box::pin(app::deploy(run, s, dep, &m)).await?,
        "database" => {
            sqlx::query("update deployment set status = 'deploying' where id = $1").bind(&dep.id).execute(db).await?;
            report_commit(db, &dep.id).await;
            Box::pin(database::deploy(run, s, dep.adopt.as_deref(), dep.pull_images)).await?;
            sqlx::query("update service set current_deployment_id = $2 where id = $1").bind(&s.id).bind(&dep.id).execute(db).await?;
        }
        _ => ran = Some(Box::pin(compose::deploy(run, s, dep, &m)).await?),
    }
    if let Some(from) = dep.adopt.as_ref().and_then(|a| a.git.as_ref()).filter(|_| s.r#type == "app") {
        from_repository(run, s, from).await?;
    }
    // What this deployment ran with, to tell later whether settings changed since.
    let now = Service::load(db, &s.id).await?.context("The service was deleted.")?;
    let mut now = now;
    if let (Some(c), Some(content)) = (&mut now.compose, ran) {
        c["content"] = json!(content);
    }
    let hash = fingerprint::of(&run.app, &now, None).await?;
    sqlx::query("update deployment set config_hash = $2 where id = $1").bind(&dep.id).bind(hash).execute(db).await?;
    if let Err(e) = Box::pin(config_file::finish(run, &s.id, &dep.id)).await {
        run.log.line(format!("Warning: serve.json's tasks, HTTP options or uptime check were not updated: {e:#}"));
    }
    Ok(())
}

/// An app that was moved in with its image builds from its repository from now on.
async fn from_repository(run: &Run, s: &Service, from: &Value) -> anyhow::Result<()> {
    let mut source = json!({ "type": "git" });
    for key in ["repository", "branch", "credentialId"] {
        source[key] = from[key].clone();
    }
    sqlx::query("update service set source = $2, build = $3, runtime = runtime - 'detectPort' - 'pullPolicy' where id = $1")
        .bind(&s.id)
        .bind(&source)
        .bind(crate::actions::services::rules::default_build())
        .execute(&run.app.db)
        .await?;
    if let Err(e) = git::webhooks::register(&run.app, &s.id).await {
        tracing::warn!("No webhook for {}: {e:#}", s.id);
    }
    let text = |key: &str| from[key].as_str().unwrap_or_default();
    run.log.line(format!("From the next deployment on, it builds from {} ({})", text("repository"), text("branch")));
    Ok(())
}

fn page(s: &Service, id: &str) -> Option<String> {
    Some(format!("{}/deployments/{id}", s.href()))
}

async fn succeeded(run: &Run, s: &Service, dep: &Deployment, started: Instant) -> anyhow::Result<()> {
    let (app, db) = (&run.app, &run.app.db);
    let seconds = format!("{:.1}", started.elapsed().as_secs_f64());
    run.log.step(format!("Deployed successfully in {seconds}s"));
    run.log.flush().await;
    sqlx::query("update deployment set status = 'success', finished_at = now() where id = $1").bind(&dep.id).execute(db).await?;
    report_commit(db, &dep.id).await;
    let message = format!("Deployed {}", s.name);
    activity::log(
        db,
        Entry { user_id: dep.created_by.as_deref(), project_id: Some(&s.project_id), target: Some(("service", &s.id)), action: "deploy.success", message, ..Entry::default() },
    )
    .await;
    let recovered = incidents::Recovered {
        event: "service.recovered",
        title: format!("{} stopped restarting", s.name),
        body: "A new deployment replaced the restarting containers.",
        url: Some(format!("{}/logs", s.href())),
    };
    incidents::resolve(app, &format!("crashloop:{}", s.id), Some(recovered)).await?;
    let mut data = details(app, &dep.id, &s.id).await?;
    data["durationSeconds"] = json!(seconds.parse::<f64>().unwrap_or_default());
    let commit = data["commitMessage"].as_str().filter(|m| !m.is_empty());
    let e = Event {
        ok: true,
        title: format!("{} deployed", s.name),
        body: commit.map_or_else(|| format!("Deployment finished in {seconds}s."), |m| format!("Commit: {m}")),
        url: page(s, &dep.id),
        status: Some("succeeded".into()),
        service_id: Some(s.id.clone()),
        deployment_id: Some(dep.id.clone()),
        dedup_key: Some(format!("deploy:{}", s.id)),
        data,
        ..Event::default()
    };
    notify_later(app, s.organization_id.clone(), "deploy.success", e);
    images::after_deploy(app, s).await;
    Ok(())
}

async fn failed(run: &Run, s: &Service, dep: &Deployment, started: Instant, before: &str, e: anyhow::Error) -> anyhow::Result<()> {
    let (app, db, log) = (&run.app, &run.app.db, &run.log);
    let timed_out = run.cancel.timed_out();
    let cancelled = timed_out.is_none() && (e.is::<Cancelled>() || run.cancel.is_cancelled());
    let said = timed_out.map_or_else(|| format!("{e:#}"), str::to_owned);
    let end = e.downcast_ref::<Failed>().map(|f| tail(&f.output)).filter(|t| !t.is_empty());
    let message = log.clean(&end.map_or_else(|| said.clone(), |t| format!("{said}\n{t}")));
    log.line("");
    log.line(if cancelled { "==> Deployment cancelled".into() } else { format!("==> Deployment failed: {said}") });
    if let Some(hint) = hint(&message).filter(|_| !cancelled) {
        log.line(format!("Hint: {hint}"));
    }
    log.flush().await;
    let kept: Option<String> = (!cancelled).then(|| message.chars().take(4000).collect());
    sqlx::query("update deployment set status = $2, error = $3, finished_at = now() where id = $1")
        .bind(&dep.id)
        .bind(if cancelled { "cancelled" } else { "failed" })
        .bind(kept)
        .execute(db)
        .await?;
    report_commit(db, &dep.id).await;
    // The version before may still run.
    let running = match app.machine(&s.server_id).await {
        Ok(m) => docker::of_service(&m.docker, &s.id, false).await.is_ok_and(|c| !c.is_empty()),
        Err(_) => false,
    };
    let settled = if matches!(before, "building" | "deploying" | "restarting") { "idle" } else { before };
    set_status(
        app,
        &s.id,
        if running {
            "running"
        } else if cancelled {
            settled
        } else {
            "failed"
        },
    )
    .await?;
    if cancelled {
        return Ok(());
    }
    let text = format!("Deployment of {} failed", s.name);
    activity::log(
        db,
        Entry { user_id: dep.created_by.as_deref(), project_id: Some(&s.project_id), target: Some(("service", &s.id)), action: "deploy.failed", message: text, ..Entry::default() },
    )
    .await;
    let mut data = details(app, &dep.id, &s.id).await?;
    data["durationSeconds"] = json!(started.elapsed().as_secs_f64().round() as i64);
    data["keptPreviousVersion"] = json!(running);
    let cut = |text: &str, n: usize| text.chars().take(n).collect::<String>();
    let e = Event {
        title: format!("{} failed to deploy", s.name),
        body: cut(message.lines().next().unwrap_or_default(), 500),
        url: page(s, &dep.id),
        status: Some("failed".into()),
        error: Some(cut(&message, 2000)),
        service_id: Some(s.id.clone()),
        deployment_id: Some(dep.id.clone()),
        dedup_key: Some(format!("deploy:{}", s.id)),
        data,
        ..Event::default()
    };
    notify_later(app, s.organization_id.clone(), "deploy.failed", e);
    Ok(())
}

/// After Serve stopped in the middle of an app's deployment that had stopped the version before: that one
/// starts again, and what the new one started goes. A deployment that had moved visitors over stays. True when
/// the service runs after it.
pub async fn recover(app: &App, id: &str) -> anyhow::Result<bool> {
    #[derive(FromRow)]
    struct Row {
        service_id: String,
        started_at: Option<chrono::DateTime<Utc>>,
        r#type: String,
        server_id: String,
        current_deployment_id: Option<String>,
    }
    let row: Option<Row> =
        sqlx::query_as("select d.service_id, d.started_at, s.type, s.server_id, s.current_deployment_id from deployment d join service s on s.id = d.service_id where d.id = $1")
            .bind(id)
            .fetch_optional(&app.db)
            .await?;
    let Some(r) = row else { return Ok(false) };
    let m = app.machine(&r.server_id).await?;
    let d = &m.docker;
    if r.r#type == "database" {
        database::undo_upgrade(app, &r.service_id, &m, &Log::nowhere(), None).await?;
    }
    if let Some(since) = r.started_at.filter(|_| r.r#type == "app" && r.current_deployment_id.as_deref() != Some(id)) {
        for c in docker::of_service(d, &r.service_id, true).await? {
            let container = c.id.as_deref().unwrap_or_default();
            if c.labels.as_ref().and_then(|l| l.get(docker::label::DEPLOYMENT)).is_some_and(|v| v == id) {
                crate::docker::removed::remove(&app.db, d, container, 0).await?;
                continue;
            }
            let ended = d.inspect_container(container, None).await?.state.filter(|s| s.running != Some(true)).and_then(|s| s.finished_at?.parse::<chrono::DateTime<Utc>>().ok());
            if ended.is_some_and(|at| at >= since) {
                docker::done(d.start_container(container, None).await, &[304, 404])?;
            }
        }
    }
    Ok(!docker::of_service(d, &r.service_id, false).await?.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_helps() {
        assert!(hint("toomanyrequests").is_none() && hint("pull ACCESS denied for x").unwrap().contains("credentials"));
        assert_eq!(tail("#1 DONE 0.1s\n#5 [2/3] RUN x\n\nboom\n#6 sha256:00\n"), "#5 [2/3] RUN x\nboom");
    }
}
