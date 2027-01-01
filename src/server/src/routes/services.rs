//! What a service's pages ask for again and again: its containers, deployments, tasks and ports.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use bollard::{models::ContainerSummary, query_parameters::ListContainersOptionsBuilder};
use chrono::{DateTime, Utc};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{Query, refused, service};
use crate::{
    App, Shared,
    access::{permissions::Permission, session::Member},
    api::{iso, iso_opt},
    backups::volumes,
    common::error::Result,
    dashboard::{self, Service, shown_status},
    deploy::fingerprint::redeploy_needed,
    docker::{self, label, removed},
    monitoring::metrics::Use,
    proxy::{self, Kind},
};

/* Live */

fn name_of(c: &ContainerSummary) -> String {
    let id = c.id.as_deref().unwrap_or_default();
    c.names.as_ref().and_then(|n| n.first()).map_or_else(|| id.chars().take(12).collect(), |n| n.trim_start_matches('/').to_owned())
}

fn shown(c: &ContainerSummary) -> Value {
    let label = |k: &str| c.labels.as_ref().and_then(|l| l.get(k));
    json!({
        "id": c.id.as_deref().map(|i| i.get(..12).unwrap_or(i)), "name": name_of(c), "state": c.state.map(|s| s.to_string()), "status": c.status, "image": c.image,
        "deployment": label(label::DEPLOYMENT), "composeService": label("com.docker.compose.service"),
    })
}

/// Its containers on each server that it runs on. One that cannot be reached adds none.
async fn containers(app: &App, s: &Service) -> Vec<Value> {
    let on = s.servers();
    let on = if s.r#type == "app" { on } else { on.into_iter().take(1).collect() };
    let all = join_all(on.iter().enumerate().map(async |(i, id)| {
        let m = app.machine(id).await.ok()?;
        let all = docker::of_service(&m.docker, &s.id, true).await.ok()?;
        let is_shown = |c: &ContainerSummary| i == 0 || c.labels.as_ref().and_then(|l| l.get(label::KIND)).is_none_or(|k| k != "predeploy");
        Some(
            all.iter()
                .filter(|c| is_shown(c))
                .map(|c| {
                    let mut v = shown(c);
                    v["server"] = if i == 0 { Value::Null } else { json!({ "id": id, "name": m.row.name }) };
                    v
                })
                .collect::<Vec<_>>(),
        )
    }));
    all.await.into_iter().flatten().flatten().collect()
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Deployment {
    id: String,
    #[serde(skip)]
    service_id: String,
    status: String,
    trigger: String,
    commit_sha: Option<String>,
    commit_message: Option<String>,
    commit_author: Option<String>,
    branch: Option<String>,
    image: Option<String>,
    /// It recorded what it ran: one can go back to it.
    snapshot: bool,
    error: Option<String>,
    #[serde(serialize_with = "iso")]
    created_at: DateTime<Utc>,
    #[serde(serialize_with = "iso_opt")]
    started_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "iso_opt")]
    finished_at: Option<DateTime<Utc>>,
    user_name: Option<String>,
}

async fn deployments(app: &App, of: &[String]) -> sqlx::Result<Vec<Deployment>> {
    sqlx::query_as(
        "select d.id, d.service_id, d.status, d.trigger, d.commit_sha, d.commit_message, d.commit_author, d.branch, d.image, d.compose_snapshot is not null as snapshot, d.error, d.created_at,
           d.started_at, d.finished_at, u.name as user_name
         from deployment d left join \"user\" u on u.id = d.created_by where d.service_id = any($1) order by d.created_at desc limit 30",
    )
    .bind(of)
    .fetch_all(&app.db)
    .await
}

/// The open previews of an app: theirs are shown with the app's own, each with its pull request.
async fn previews(app: &App, s: &Service) -> Result<Vec<Value>> {
    if s.r#type != "app" || s.parent_service_id.is_some() {
        return Ok(Vec::new());
    }
    #[derive(FromRow)]
    struct Row {
        id: String,
        pr: i32,
        status: String,
        server_id: String,
        current_deployment_id: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select id, preview_pr as pr, status, server_id, current_deployment_id from service where parent_service_id = $1 and type = 'app' and preview_pr is not null order by preview_pr desc",
    )
    .bind(&s.id)
    .fetch_all(&app.db)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let all = deployments(app, &rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>()).await?;
    let running = join_all(rows.iter().map(async |r| {
        let m = app.machine(&r.server_id).await.ok()?;
        docker::of_service(&m.docker, &r.id, true).await.ok()
    }));
    Ok(running
        .await
        .into_iter()
        .zip(&rows)
        .map(|(c, r)| {
            let own: Vec<&Deployment> = all.iter().filter(|d| d.service_id == r.id).collect();
            let containers: Vec<Value> = c.unwrap_or_default().iter().map(shown).collect();
            json!({ "id": r.id, "pr": r.pr, "status": r.status, "currentDeploymentId": r.current_deployment_id, "deployments": own, "containers": containers })
        })
        .collect())
}

pub async fn live(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Json<Value>> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Domain {
        id: String,
        hostname: String,
        https: bool,
        redirect_to: Option<String>,
        generated: bool,
        primary: bool,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    let s = service(&app, &me, &id, None).await?;
    let own = [s.id.clone()];
    let (domains, deployments, reachable, pending) = tokio::try_join!(
        sqlx::query_as::<_, Domain>(
            "select id, hostname, https or tunnel_id is not null as https, redirect_to, generated, is_primary as \"primary\", created_at from domain where service_id = $1 order by created_at"
        )
        .bind(&s.id)
        .fetch_all(&app.db),
        deployments(&app, &own),
        sqlx::query_scalar::<_, bool>("select is_local or status = 'ready' from server where id = $1").bind(&s.server_id).fetch_one(&app.db),
        async { Ok(redeploy_needed(&app, &s).await.ok().flatten()) },
    )?;
    let (containers, previews) = tokio::join!(containers(&app, &s), previews(&app, &s));
    Ok(Json(json!({
        "previews": previews?, "status": shown_status(s.status.clone(), reachable), "currentDeploymentId": s.current_deployment_id, "pendingChanges": pending, "domains": domains,
        "deployments": deployments, "containers": containers,
    })))
}

/// Deployments that run, or ended just now: for the small window in the corner.
pub async fn active(State(app): State<Shared>, me: Member) -> Result<Json<Value>> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: String,
        status: String,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        #[serde(serialize_with = "iso_opt")]
        started_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso_opt")]
        finished_at: Option<DateTime<Utc>>,
        service_id: String,
        service_name: String,
        project_id: String,
        project_name: String,
    }
    if !me.can(Permission::ProjectsView) {
        return Ok(Json(json!({ "deployments": [] })));
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select d.id, d.status, d.created_at, d.started_at, d.finished_at, s.id as service_id, s.name as service_name, p.id as project_id, p.name as project_name
         from deployment d join service s on s.id = d.service_id join project p on p.id = s.project_id
         where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) and (d.status in ('queued', 'building', 'deploying') or d.finished_at > now() - interval '20 seconds')
         order by d.created_at desc limit 20",
    )
    .bind(&me.org.id)
    .bind(&me.project_ids)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "deployments": rows })))
}

/// What can be searched for. A preview is found through its app.
pub async fn search(State(app): State<Shared>, me: Member) -> Result<Json<Value>> {
    if !me.can(Permission::ProjectsView) {
        return Ok(Json(json!({ "services": [] })));
    }
    let rows: Vec<(String, String, String, String, String, String)> = sqlx::query_as(
        "select s.id, s.name, s.type, s.status, p.id, p.name from service s join project p on p.id = s.project_id
         where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) and s.preview_pr is null order by s.name",
    )
    .bind(&me.org.id)
    .bind(&me.project_ids)
    .fetch_all(&app.db)
    .await?;
    let all: Vec<Value> = rows
        .into_iter()
        .map(|(id, name, kind, status, project, project_name)| json!({ "id": id, "name": name, "type": kind, "status": status, "projectId": project, "projectName": project_name }))
        .collect();
    Ok(Json(json!({ "services": all })))
}

#[derive(Deserialize)]
pub struct Chart {
    scope: Option<String>,
    hours: Option<String>,
}

/// The chart of a service, or for Root's admins that of Serve's own machine.
pub async fn metrics(State(app): State<Shared>, me: Member, Query(q): Query<Chart>) -> Result<Response> {
    let scope = q.scope.unwrap_or_else(|| "server".into());
    let hours = q.hours.and_then(|h| h.parse::<f64>().ok()).filter(|h| h.is_finite()).unwrap_or(6.0).clamp(1.0, 168.0) as i64;
    let is_host = scope == "server";
    if scope.starts_with("server:") || (is_host && !me.is_instance_admin) {
        return Ok(refused(404, "Not found"));
    }
    if !is_host {
        service(&app, &me, &scope, None).await?;
    }
    let now = if is_host {
        match app.machine(crate::machine::LOCAL).await {
            Ok(m) => crate::monitoring::metrics::snapshot(&app, &m).await.ok().map(|s| s.view()),
            Err(_) => None,
        }
    } else {
        None
    };
    Ok(Json(json!({ "series": dashboard::metric_series(&app.db, &scope, hours, 72).await?, "now": now })).into_response())
}

/* One container */

#[derive(Deserialize)]
pub struct On {
    server: Option<String>,
}

/// A command without what stands behind its secret options.
fn masked(parts: &[&str]) -> String {
    const SECRET: [&str; 7] = ["--requirepass", "--masterauth", "--password", "--pass", "--passwd", "--token", "--secret"];
    let is_secret = |p: &str| SECRET.contains(&p.to_lowercase().as_str());
    let one = |(i, p): (usize, &&str)| {
        if i > 0 && (is_secret(parts[i - 1]) || parts[i - 1].eq_ignore_ascii_case("-a")) {
            return "********".to_owned();
        }
        match p.split_once('=') {
            Some((name, _)) if is_secret(name) => format!("{name}=********"),
            _ => (*p).to_owned(),
        }
    };
    parts.iter().enumerate().map(one).collect::<Vec<_>>().join(" ")
}

/// Everything about it but the values of its environment.
pub async fn container(State(app): State<Shared>, me: Member, Path((id, container)): Path<(String, String)>, Query(q): Query<On>) -> Result<Response> {
    let s = service(&app, &me, &id, None).await?;
    let gone = || refused(404, "This container is gone.");
    let on = q.server.filter(|x| !x.is_empty()).unwrap_or_else(|| s.server_id.clone());
    // The server says where to look, and not what may be seen there.
    let is_id = container.len() >= 8 && container.bytes().all(|b| b.is_ascii_hexdigit());
    if !is_id || (on != s.server_id && !(s.r#type == "app" && s.servers().contains(&on))) {
        return Ok(gone());
    }
    let m = match app.machine(&on).await {
        Ok(m) => m,
        Err(e) => return Ok(refused(503, format!("The server is unreachable: {e:#}"))),
    };
    let Ok(i) = m.ask_docker(&format!("/containers/{container}/json")).await else { return Ok(gone()) };
    let (config, state, host) = (&i["Config"], &i["State"], &i["HostConfig"]);
    let labels = &config["Labels"];
    if labels[label::SERVICE] != s.id.as_str() {
        return Ok(gone());
    }
    let text = |v: &Value| v.as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    let running = state["Running"] == true;
    let used = if running { Use::now(&m.docker, &container).await } else { None };
    let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect::<Vec<_>>();
    let (entry, command) = (list(&config["Entrypoint"]), list(&config["Cmd"]));
    let command = masked(&entry.iter().chain(&command).map(String::as_str).collect::<Vec<_>>());
    let mut env: Vec<String> = list(&config["Env"]).iter().filter_map(|e| e.split('=').next().map(str::to_owned)).collect();
    env.sort();
    let health = &state["Health"];
    let last = health["Log"].as_array().and_then(|l| l.last()).map(|l| {
        let out = l["Output"].as_str().unwrap_or_default().trim();
        let start = out.char_indices().rev().nth(599).map_or(0, |(i, _)| i);
        json!({ "exitCode": l["ExitCode"], "output": &out[start..], "at": l["End"] })
    });
    let long_id = i["Id"].as_str().unwrap_or_default();
    let own_names = [long_id.get(..12).unwrap_or_default(), config["Hostname"].as_str().unwrap_or_default()];
    let networks: Vec<Value> = i["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, n)| {
            let mut aliases = list(&n["Aliases"]);
            aliases.retain(|a| !own_names.contains(&a.as_str()));
            aliases.dedup();
            json!({ "name": name, "ip": text(&n["IPAddress"]), "aliases": aliases })
        })
        .collect();
    let ports: Vec<Value> = i["NetworkSettings"]["Ports"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(port, binds)| {
            let at = |b: &Value| {
                let ip = b["HostIp"].as_str().filter(|i| !matches!(*i, "" | "0.0.0.0" | "::")).map(|i| format!("{i}:")).unwrap_or_default();
                format!("{ip}{}", b["HostPort"].as_str().unwrap_or_default())
            };
            json!({ "container": port, "published": binds.as_array().into_iter().flatten().map(at).collect::<Vec<_>>() })
        })
        .collect();
    let mounts: Vec<Value> = i["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            let source = if x["Type"] == "volume" && x["Name"].is_string() { &x["Name"] } else { &x["Source"] };
            json!({ "type": x["Type"], "source": source, "destination": x["Destination"], "readOnly": x["RW"] != true })
        })
        .collect();
    Ok(Json(json!({
        "id": long_id,
        "name": i["Name"].as_str().unwrap_or_default().trim_start_matches('/'),
        "composeService": labels["com.docker.compose.service"],
        "image": config["Image"],
        "imageId": i["Image"],
        "state": state["Status"],
        "startedAt": if running { &state["StartedAt"] } else { &Value::Null },
        "finishedAt": text(&state["FinishedAt"]).filter(|t| !running && !t.starts_with("0001")),
        "exitCode": if running { &Value::Null } else { &state["ExitCode"] },
        "oomKilled": state["OOMKilled"],
        "error": text(&state["Error"]),
        "restarts": i["RestartCount"],
        "restartPolicy": text(&host["RestartPolicy"]["Name"]).unwrap_or_else(|| "no".into()),
        "createdAt": i["Created"],
        "deployment": labels[label::DEPLOYMENT],
        "health": health.is_object().then(|| json!({ "status": health["Status"], "failingStreak": health["FailingStreak"], "last": last })),
        "command": Some(command).filter(|c| !c.is_empty()),
        "workingDir": text(&config["WorkingDir"]),
        "user": text(&config["User"]),
        "envKeys": env,
        "resources": used.map(|u| json!({ "cpu": u.cpu, "memory": u.memory, "memoryLimit": host["Memory"].as_u64().filter(|m| *m > 0) })),
        "networks": networks,
        "ports": ports,
        "mounts": mounts,
    }))
    .into_response())
}

/* The rest */

#[derive(Deserialize)]
pub struct One {
    id: Option<String>,
}

/// The containers whose logs are kept, or the log of one.
pub async fn removed(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<One>) -> Result<Response> {
    let s = service(&app, &me, &id, Some(Permission::LogsView)).await?;
    let Some(one) = q.id.filter(|i| !i.is_empty()) else { return Ok(Json(json!({ "containers": removed::list(&app.db, &s.id).await? })).into_response()) };
    Ok(match removed::logs(&app.db, &s.id, &one).await? {
        Some(logs) => Json(json!({ "logs": logs })).into_response(),
        None => refused(404, "These logs are no longer kept."),
    })
}

pub async fn scan(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Json<Value>> {
    let s = service(&app, &me, &id, None).await?;
    let mut v = dashboard::scan(&app.db, &s).await?;
    v.as_object_mut().map(|o| o.shift_remove("enabled"));
    Ok(Json(v))
}

/// Runs have what a command wrote: that is as good as a log.
pub async fn tasks(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Json<Value>> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Task {
        id: String,
        service_id: String,
        name: String,
        schedule: String,
        command: String,
        compose_service: Option<String>,
        enabled: bool,
        /// serve.json has it: it is changed there.
        from_file: bool,
        timeout_seconds: i32,
        #[serde(serialize_with = "iso_opt")]
        last_run_at: Option<DateTime<Utc>>,
        last_status: Option<String>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        #[serde(serialize_with = "iso")]
        updated_at: DateTime<Utc>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Run {
        id: String,
        task_id: Option<String>,
        service_id: String,
        command: String,
        trigger: String,
        status: String,
        exit_code: Option<i32>,
        output: String,
        user_id: Option<String>,
        #[serde(serialize_with = "iso")]
        started_at: DateTime<Utc>,
        #[serde(serialize_with = "iso_opt")]
        finished_at: Option<DateTime<Utc>>,
    }
    let s = service(&app, &me, &id, Some(Permission::LogsView)).await?;
    let (tasks, runs) = tokio::try_join!(
        sqlx::query_as::<_, Task>("select * from scheduled_task where service_id = $1 order by created_at").bind(&s.id).fetch_all(&app.db),
        sqlx::query_as::<_, Run>("select * from task_run where service_id = $1 order by started_at desc limit 60").bind(&s.id).fetch_all(&app.db),
    )?;
    Ok(Json(json!({ "tasks": tasks, "runs": runs })))
}

/// The ports its containers listen on, those that are taken on its server, and how its proxy does.
pub async fn ports(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Json<Value>> {
    let s = service(&app, &me, &id, None).await?;
    let (kind, stopped, has_domain): (String, bool, bool) =
        sqlx::query_as("select proxy_kind, proxy_stopped, exists (select 1 from domain where service_id = $2) from server where id = $1")
            .bind(&s.server_id)
            .bind(&s.id)
            .fetch_one(&app.db)
            .await?;
    let m = app.machine(&s.server_id).await.ok();
    let kind = Kind::read(&kind);
    let proxy_state = async {
        match &m {
            _ if kind == Kind::None => "none",
            _ if stopped => "stopped",
            // One that does not answer soon is not known to be down.
            Some(m) => {
                let proxy = m.proxy_container();
                let ask = tokio::time::timeout(std::time::Duration::from_secs(2), m.docker.inspect_container(&proxy, None)).await;
                match ask.map(docker::found) {
                    Ok(Ok(info)) if info.as_ref().and_then(|i| i.state.as_ref()?.running) != Some(true) => "down",
                    _ => "running",
                }
            }
            None => "running",
        }
    };
    let generated = async {
        let m = m.as_ref().filter(|_| me.is_instance_admin && kind != Kind::None && has_domain)?;
        proxy::generated_for(&app, m, &s.id).await.ok().flatten()
    };
    let running = async {
        let m = m.as_ref().filter(|_| !s.is_database())?;
        m.docker.list_containers(Some(ListContainersOptionsBuilder::default().build())).await.ok()
    };
    let (proxy_state, generated, running) = tokio::join!(proxy_state, generated, running);
    let mut busy: BTreeSet<u16> = BTreeSet::new();
    let mut listening: BTreeMap<String, BTreeSet<(u16, &'static str)>> = BTreeMap::new();
    if let (Some(m), false) = (&m, s.is_database()) {
        busy.extend([m.row.proxy_http_port, m.row.proxy_https_port].into_iter().filter_map(|p| u16::try_from(p).ok()));
        if m.is_local() {
            // The dashboard itself, when it is no container: Docker does not know of it.
            busy.extend(std::env::var("PORT").ok().and_then(|p| p.parse::<u16>().ok()));
            busy.insert(3000);
        }
    }
    for c in running.unwrap_or_default() {
        let labels = c.labels.unwrap_or_default();
        let ports = c.ports.unwrap_or_default();
        if labels.get(label::SERVICE) != Some(&s.id) {
            busy.extend(ports.iter().filter_map(|p| p.public_port));
            continue;
        }
        let key = if s.r#type == "compose" { labels.get("com.docker.compose.service").cloned().unwrap_or_default() } else { String::new() };
        let is_udp = |p: &bollard::models::PortSummary| p.typ.is_some_and(|t| t.to_string() == "udp");
        listening.entry(key).or_default().extend(ports.iter().filter(|p| p.private_port != 0).map(|p| (p.private_port, if is_udp(p) { "udp" } else { "tcp" })));
    }
    let listening: HashMap<String, Vec<Value>> =
        listening.into_iter().map(|(k, all)| (k, all.into_iter().map(|(port, protocol)| json!({ "port": port, "protocol": protocol })).collect())).collect();
    let ports = m.as_ref().map(|m| json!({ "http": m.row.proxy_http_port, "https": m.row.proxy_https_port }));
    Ok(Json(json!({ "proxyState": proxy_state, "proxyPorts": ports, "generated": generated, "busy": busy, "listening": listening })))
}

/// The volumes and folders that its containers use.
pub async fn storage(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Json<Value>> {
    let s = service(&app, &me, &id, Some(Permission::DatabasesBackups)).await?;
    let all = match app.machine(&s.server_id).await {
        Ok(m) => volumes::of_service(&m, &s.id).await.unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let one = |x: &volumes::Mounted| json!({ "key": format!("{}:{}", x.kind, x.source), "kind": x.kind, "name": x.source, "detail": x.destinations.join(", "), "containers": x.containers });
    Ok(Json(all.iter().map(one).collect()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn secrets_of_a_command() {
        assert_eq!(
            super::masked(&["redis-server", "--requirepass", "x", "--Token=y", "-a", "z", "--port=1"]),
            "redis-server --requirepass ******** --Token=******** -a ******** --port=1"
        );
    }
}
