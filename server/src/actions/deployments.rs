//! Deploying, and starting and stopping services.

use bollard::{
    models::{ContainerUpdateBody, RestartPolicy},
    query_parameters::RestartContainerOptionsBuilder,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{Call, Done, Result, told};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    common::activity::{self, Entry},
    dashboard::Service,
    deploy::queue::{self as deploys, LastUpload, New},
    docker::{self, label},
    machine::LOCAL,
    worker::queue::{self as jobs, Job},
};

/// Uploads whose files are kept for each app.
const KEEP_UPLOADS: usize = 5;

async fn deployer(call: &Call) -> Result<Member> {
    call.member_who_can(Permission::ServicesDeploy).await
}

fn by(me: &Member) -> New {
    New { user_id: Some(me.user.id.clone()), ..New::default() }
}

pub async fn deploy(call: &Call) -> Done {
    let me = deployer(call).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    if service.r#type == "app" && service.source().is_null() {
        return Err(told("Connect a source before deploying."));
    }
    if matches!(deploys::last_upload(call.db(), &service.id).await?, LastUpload::Missing) {
        return Err(told(deploys::NO_UPLOAD));
    }
    Ok(json!({ "id": deploys::queue(&call.app, &service.id, "manual", by(&me)).await? }))
}

/// Deploys once without what earlier builds left.
pub async fn deploy_clean(call: &Call) -> Done {
    let me = deployer(call).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let builds = matches!(service.source()["type"].as_str(), Some("git" | "dockerfile" | "upload")) && service.build.is_some();
    if service.r#type != "app" || !builds {
        return Err(told("Only services Serve builds have a build cache."));
    }
    sqlx::query("update service set build = build || '{\"noCacheOnce\": true}' where id = $1").bind(&service.id).execute(call.db()).await?;
    Ok(json!({ "id": deploys::queue(&call.app, &service.id, "manual", by(&me)).await? }))
}

#[derive(FromRow)]
struct Deployment {
    id: String,
    service_id: String,
    status: String,
    image: Option<String>,
    upload: Option<Value>,
    commit_sha: Option<String>,
    commit_message: Option<String>,
    branch: Option<String>,
    compose_snapshot: Option<Value>,
    created_at: DateTime<Utc>,
}

async fn found(call: &Call, me: &Member) -> Result<(Deployment, Service)> {
    let row: Option<Deployment> =
        sqlx::query_as("select id, service_id, status, image, upload, commit_sha, commit_message, branch, compose_snapshot, created_at from deployment where id = $1")
            .bind(call.text(0)?)
            .fetch_optional(call.db())
            .await?;
    let d = row.ok_or_else(|| told("Deployment not found."))?;
    let service = Service::find(call.db(), me, &d.service_id).await?;
    Ok((d, service))
}

pub async fn redeploy(call: &Call) -> Done {
    let me = deployer(call).await?;
    let (d, service) = found(call, &me).await?;
    let mut new = by(&me);
    if let Some(upload) = d.upload.filter(|u| !u.is_null()) {
        if !upload["archive"].as_str().is_some_and(deploys::upload_exists) {
            return Err(told(format!("The files of this upload were deleted (Serve keeps those of the last {KEEP_UPLOADS} uploads). Run serve deploy again.")));
        }
        new = New { upload: Some(upload), commit_sha: d.commit_sha, commit_message: d.commit_message, branch: d.branch, ..new };
    }
    Ok(json!({ "id": deploys::queue(&call.app, &service.id, "redeploy", new).await? }))
}

/// Why a stack cannot go back to a deployment, or None.
fn rollback_problem(d: &Deployment) -> Option<&'static str> {
    if d.status != "success" {
        return Some("Only successful deployments can be restored.");
    }
    let Some(snapshot) = d.compose_snapshot.as_ref().filter(|s| !s.is_null()) else {
        return Some(
            "This deployment ran before Serve recorded the compose file and images of each deployment, so it cannot be rolled back exactly. Deployments from now on can be.",
        );
    };
    if snapshot["images"].as_object().is_none_or(serde_json::Map::is_empty) {
        return Some("No images were recorded for this deployment, so it cannot be rolled back exactly.");
    }
    let empty = |v: Option<&str>| v.is_none_or(str::is_empty);
    if snapshot["mode"] == "git" && (empty(snapshot["file"].as_str()) || empty(d.commit_sha.as_deref())) {
        return Some("The commit or compose file path of this deployment was not recorded, so it cannot be rolled back.");
    }
    None
}

pub async fn roll_back(call: &Call) -> Done {
    let me = deployer(call).await?;
    let (d, service) = found(call, &me).await?;
    let problem = match service.r#type.as_str() {
        "compose" => rollback_problem(&d),
        "app" => (d.status != "success" || d.image.as_ref().is_none_or(String::is_empty)).then_some("Only successful deployments can be restored."),
        _ => Some("Rollbacks are available for apps and compose stacks."),
    };
    if let Some(why) = problem {
        return Err(told(why));
    }
    let id = deploys::queue(&call.app, &service.id, "rollback", New { rollback_of: Some(d.id), ..by(&me) }).await?;
    call.log_on(&me, &service, "deploy.rollback", format!("Rolled back {}", service.name)).await;
    Ok(json!({ "id": id }))
}

/// Ends a deployment that has not begun; false when it has meanwhile.
async fn end(call: &Call, id: &str, status: &str, why: &str) -> Result<bool> {
    let done = sqlx::query("update deployment set status = 'cancelled', finished_at = now(), logs = $3 where id = $1 and status = $2")
        .bind(id)
        .bind(status)
        .bind(format!("{why}\n"))
        .execute(call.db())
        .await?;
    if done.rows_affected() == 0 {
        return Ok(false);
    }
    deploys::report_commit(call.db(), id).await;
    Ok(true)
}

/// Tells the worker that runs it to stop.
async fn stop_running(call: &Call, id: &str) -> sqlx::Result<()> {
    crate::deploy::queue::tell_to_stop(call.db(), id).await
}

pub async fn cancel(call: &Call) -> Done {
    let me = deployer(call).await?;
    let (d, service) = found(call, &me).await?;
    let mut status = d.status;
    if status == "waiting" {
        end(call, &d.id, "waiting", "Cancelled while it waited for approval.").await?;
        return Ok(Value::Null);
    }
    if status == "queued" {
        if end(call, &d.id, "queued", "Cancelled before it started.").await? {
            settle(call, &service.id).await?;
            return Ok(Value::Null);
        }
        status = sqlx::query_scalar("select status from deployment where id = $1").bind(&d.id).fetch_one(call.db()).await?;
    }
    match status.as_str() {
        "building" | "deploying" => stop_running(call, &d.id).await?,
        "queued" => {}
        _ => return Err(told("This deployment has already finished.")),
    }
    Ok(Value::Null)
}

/// A move says "deploying" before it queues its deployment: cancelling that one must not leave it so.
async fn settle(call: &Call, id: &str) -> Result<()> {
    let row: Option<String> = sqlx::query_scalar(
        "select server_id from service s where id = $1 and status = 'deploying'
           and not exists (select 1 from deployment where service_id = s.id and status in ('queued', 'building', 'deploying'))
           and not exists (select 1 from job where concurrency_key = 'service:' || s.id and status in ('pending', 'running') and type in ('service.start', 'service.restart'))",
    )
    .bind(id)
    .fetch_optional(call.db())
    .await?;
    let Some(server) = row else { return Ok(()) };
    let runs = async { anyhow::Ok(!docker::of_service(&call.app.machine(&server).await?.docker, id, false).await?.is_empty()) }.await.unwrap_or(false);
    let set = "update service set status = $2 where id = $1 and status = 'deploying'";
    sqlx::query(set).bind(id).bind(if runs { "running" } else { "idle" }).execute(call.db()).await?;
    Ok(())
}

/// Starts a deployment that waits now, past the build server's limit. Those of the same service before it are
/// cancelled: two at once would fight over it, and the newer one wins.
pub async fn force_start(call: &Call) -> Done {
    let me = deployer(call).await?;
    let (d, service) = found(call, &me).await?;
    if d.status != "queued" {
        return Err(told("This deployment is not waiting any more."));
    }
    let job: Option<(String, Option<String>)> =
        sqlx::query_as("select id, concurrency_key from job where type = 'deploy' and status = 'pending' and payload->>'deploymentId' = $1")
            .bind(&d.id)
            .fetch_optional(call.db())
            .await?;
    let (job, key) = job.ok_or_else(|| told("This deployment is starting already."))?;
    let busy: bool =
        sqlx::query_scalar("select exists (select 1 from job where status = 'running' and concurrency_key = $1 and type <> 'deploy')").bind(key).fetch_one(call.db()).await?;
    if busy {
        return Err(told(format!("{} is busy with another task. This deployment starts when it ends.", service.name)));
    }
    let ahead: Vec<(String, String)> = sqlx::query_as(
        "select id, status from deployment where service_id = $1 and id <> $2 and (status in ('building', 'deploying') or (status = 'queued' and created_at < $3)) order by created_at",
    )
    .bind(&service.id)
    .bind(&d.id)
    .bind(d.created_at)
    .fetch_all(call.db())
    .await?;
    for (id, status) in &ahead {
        if status == "queued" && end(call, id, "queued", "Cancelled: a newer deployment was force started.").await? {
            continue;
        }
        stop_running(call, id).await?;
    }
    sqlx::query("update job set payload = payload || '{\"force\": true}', run_at = now() where id = $1 and status = 'pending'").bind(&job).execute(call.db()).await?;
    sqlx::query("select pg_notify('serve_jobs', $1)").bind(&job).execute(call.db()).await?;
    let more = match ahead.len() {
        0 => String::new(),
        1 => ", cancelling the one before it".into(),
        n => format!(", cancelling {n} before it"),
    };
    call.log_on(&me, &service, "deployment.force-started", format!("Force started a deployment of {}{more}", service.name)).await;
    Ok(Value::Null)
}

/// Queues a stop, start or restart. A start of what was never deployed is a deployment: its id.
pub async fn request_control(call: &Call, service: &Service, command: &str, user_id: Option<&str>) -> Result<Option<String>> {
    if command == "start" && service.current_deployment_id.is_none() && !service.is_database() {
        let new = New { user_id: user_id.map(str::to_owned), ..New::default() };
        return Ok(Some(deploys::queue(&call.app, &service.id, "manual", new).await?));
    }
    let (status, word) = match command {
        "stop" => ("stopped", "Stopped"),
        "start" => ("deploying", "Started"),
        _ => ("restarting", "Restarted"),
    };
    // Shown at once; the worker sets it again when it is done.
    sqlx::query("update service set status = $2 where id = $1").bind(&service.id).bind(status).execute(call.db()).await?;
    let (kind, key) = (format!("service.{command}"), format!("service:{}", service.id));
    jobs::enqueue(call.db(), Job { kind: &kind, payload: json!({ "serviceId": service.id }), key: Some(&key), ..Job::default() }).await?;
    activity::log(
        call.db(),
        Entry {
            user_id,
            project_id: Some(&service.project_id),
            target: Some(("service", &service.id)),
            action: &kind,
            message: format!("{word} {}", service.name),
            ..Entry::default()
        },
    )
    .await;
    Ok(None)
}

pub async fn control(call: &Call) -> Done {
    let me = deployer(call).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let command = call.text(1)?;
    if !["stop", "start", "restart"].contains(&command.as_str()) {
        return Err(told("Invalid input"));
    }
    request_control(call, &service, &command, Some(&me.user.id)).await?;
    Ok(Value::Null)
}

/// The compose file Serve deployed last: the person's file with what Serve adds. Values stay in .env.
pub async fn deployed_compose(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let Some(compose) = service.compose.as_ref().filter(|c| !c.is_null() && service.r#type == "compose") else {
        return Err(told("Only Docker Compose services have a compose file."));
    };
    let root = format!("services/{}", service.id);
    let dir = if compose["mode"] == "git" {
        let file = compose["path"].as_str().unwrap_or("docker-compose.yml").trim_start_matches('/');
        if file.split('/').any(|p| p == "..") {
            return Err(told("Compose file path must stay inside the repository."));
        }
        format!("{root}/repo/{}", file.rsplit_once('/').map_or("", |(dir, _)| dir))
    } else {
        format!("{root}/compose")
    };
    // It is written here first, wherever the stack runs.
    let m = call.app.machine(LOCAL).await?;
    let file = m.path(&format!("{}/.serve-compose.yml", dir.trim_end_matches('/')));
    let Some(stat) = m.stat(&file).await? else { return Ok(Value::Null) };
    Ok(json!({ "content": m.read_text(&file).await?, "writtenAt": stat.modified.to_rfc3339_opts(chrono::SecondsFormat::Millis, true) }))
}

/// Deploys every service of a tag, those a member reaches. A hook (no member) gets a record of what was skipped.
pub async fn deploy_tag(app: &Shared, tag: &str, trigger: &str, me: Option<&Member>) -> anyhow::Result<Value> {
    let rows: Vec<(String, String, String, bool)> = sqlx::query_as(
        "select s.id, s.name, s.project_id, s.type = 'app' and coalesce(s.source, 'null') = 'null' from service s join service_tag t on t.service_id = s.id where t.tag_id = $1 and s.parent_service_id is null order by s.name",
    )
    .bind(tag)
    .fetch_all(&app.db)
    .await?;
    let (mut queued, mut skipped) = (Vec::new(), Vec::new());
    for (id, name, project, no_source) in rows {
        if me.is_some_and(|m| !m.can_access_project(&project)) {
            continue;
        }
        if no_source {
            skipped.push(json!({ "service": name, "reason": "no source" }));
            continue;
        }
        match deploys::queue(app, &id, trigger, New { user_id: me.map(|m| m.user.id.clone()), ..New::default() }).await {
            Err(e) => skipped.push(json!({ "service": name, "reason": e.to_string() })),
            Ok(deployment) => {
                let (status, error): (String, Option<String>) = sqlx::query_as("select status, error from deployment where id = $1").bind(&deployment).fetch_one(&app.db).await?;
                if status == "cancelled" {
                    skipped.push(json!({ "service": name, "reason": error.unwrap_or_else(|| "skipped".into()) }));
                } else {
                    queued.push(json!({ "serviceId": id, "deploymentId": deployment }));
                }
            }
        }
    }
    Ok(json!({ "queued": queued, "skipped": skipped }))
}

pub fn restart_policy(saved: &Value) -> RestartPolicy {
    use bollard::models::RestartPolicyNameEnum as Name;
    let (name, most) = match saved.as_str() {
        Some("no") => (Name::NO, None),
        Some("on-failure") => (Name::ON_FAILURE, Some(5)),
        Some("always") => (Name::ALWAYS, None),
        _ => (Name::UNLESS_STOPPED, None),
    };
    RestartPolicy { name: Some(name), maximum_retry_count: most }
}

/// Starts one container of a service again, without a deployment.
pub async fn restart_container(call: &Call) -> Done {
    let me = deployer(call).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let id = call.text(1)?;
    let server: Option<String> = call.arg(2)?;
    let gone = || told("This container is not part of the service any more.");
    // The server says where to look, not what may be seen there.
    let server = server.filter(|s| !s.is_empty()).unwrap_or_else(|| service.server_id.clone());
    if !service.servers().contains(&server) {
        return Err(gone());
    }
    let m = call.app.machine(&server).await?;
    let info = docker::found(m.docker.inspect_container(&id, None).await).map_err(anyhow::Error::from)?;
    let owner = info.and_then(|i| i.config?.labels?.remove(label::SERVICE));
    if owner.as_ref() != Some(&service.id) {
        return Err(gone());
    }
    if service.r#type == "app" {
        // One that crashed too often lost its policy.
        let body = ContainerUpdateBody { restart_policy: Some(restart_policy(&service.runtime["restartPolicy"])), ..ContainerUpdateBody::default() };
        if let Err(e) = m.docker.update_container(&id, body).await {
            tracing::warn!("The restart policy of {id}: {e}");
        }
    }
    m.docker.restart_container(&id, Some(RestartContainerOptionsBuilder::default().t(10).build())).await.map_err(|e| told(docker::reason(&e)))?;
    let short: String = id.chars().take(12).collect();
    call.log_on(&me, &service, "service.container.restart", format!("Restarted container {short} of {}", service.name)).await;
    Ok(Value::Null)
}
