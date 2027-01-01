//! What only a running server knows, for its pages.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use bollard::{models::ContainerSummary, query_parameters::ListContainersOptionsBuilder};
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::FromRow;
use tokio::{sync::Mutex as AsyncMutex, time::timeout};

use super::{Query, refused};
use crate::{
    App, Shared,
    access::session::Member,
    adopt::is_system,
    api::org::by_name,
    common::{error::Result, settings},
    dashboard,
    docker::{self, label},
    machine::{Machine, Row},
    mesh,
    monitoring::metrics::{self, Use, server_scope},
    proxy::{self, Kind},
    tailscale,
};

/// A server, for those who manage it, or with `view` also for those who only see it. And whether they manage it.
async fn server(app: &App, me: &Member, id: &str, view: bool) -> std::result::Result<(Row, bool), Response> {
    let row = Row::find(&app.db, id).await.ok().flatten().ok_or_else(|| refused(404, "Not found"))?;
    let manages = row.managed_by(me);
    if manages || (view && row.allows(&me.org.id)) { Ok((row, manages)) } else { Err(refused(403, "Not allowed")) }
}

/* Charts */

#[derive(Deserialize)]
pub struct Hours {
    hours: Option<String>,
}

pub async fn metrics(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<Hours>) -> Result<Response> {
    if let Err(no) = server(&app, &me, &id, true).await {
        return Ok(no);
    }
    let hours = q.hours.and_then(|h| h.parse::<f64>().ok()).filter(|h| h.is_finite()).unwrap_or(6.0).clamp(1.0, 168.0) as i64;
    let now = async { Some(metrics::snapshot(&app, &*app.machine(&id).await.ok()?).await.ok()?.view()) };
    let scope = server_scope(&id);
    let (series, now) = tokio::join!(dashboard::metric_series(&app.db, &scope, hours, 72), now);
    Ok(Json(json!({ "series": series?, "now": now })).into_response())
}

#[derive(FromRow, Clone)]
struct Sample {
    scope: String,
    cpu: f64,
    memory: i64,
    memory_limit: Option<i64>,
}

/// The newest of each service.
async fn samples(app: &App) -> sqlx::Result<Vec<Sample>> {
    sqlx::query_as(
        "select distinct on (scope) scope, cpu::float8 / 100 as cpu, memory::bigint as memory, memory_limit::bigint as memory_limit from metric
         where scope <> 'server' and scope not like 'server:%' and scope not like '%@%' and created_at >= now() - interval '180 seconds' order by scope, created_at desc",
    )
    .fetch_all(&app.db)
    .await
}

/// The services of a server with what they use.
pub async fn top(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Response> {
    let manages = match server(&app, &me, &id, true).await {
        Ok((_, manages)) => manages,
        Err(no) => return Ok(no),
    };
    let samples = samples(&app).await?;
    let ids: Vec<&String> = samples.iter().map(|s| &s.scope).collect();
    // Who only sees the server gets the services of their own organization.
    let rows: Vec<(String, String, String, String, String, String)> = sqlx::query_as(
        "select s.id, s.name, s.type, p.id, p.name, o.name from service s join project p on p.id = s.project_id join organization o on o.id = p.organization_id
         where s.id = any($1) and s.server_id = $2 and ($3::text is null or p.organization_id = $3)",
    )
    .bind(ids)
    .bind(&id)
    .bind((!manages).then_some(&me.org.id))
    .fetch_all(&app.db)
    .await?;
    let rows: HashMap<&str, _> = rows.iter().filter(|r| manages || me.can_access_project(&r.3)).map(|r| (r.0.as_str(), r)).collect();
    let shown: Vec<Value> = samples
        .iter()
        .filter_map(|x| {
            let (id, name, kind, project, project_name, organization) = rows.get(x.scope.as_str())?;
            Some(json!({
                "id": id, "name": name, "type": kind, "projectId": project, "projectName": project_name, "organizationName": organization, "cpu": x.cpu, "memory": x.memory,
                "memoryLimit": x.memory_limit,
            }))
        })
        .collect();
    Ok(Json(json!({ "services": shown })).into_response())
}

/// What each container uses now. Several open pages share one look.
pub async fn stats(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Response> {
    type Kept = Arc<AsyncMutex<Option<(Instant, Value)>>>;
    static KNOWN: LazyLock<Mutex<HashMap<String, Kept>>> = LazyLock::new(Mutex::default);
    if let Err(no) = server(&app, &me, &id, false).await {
        return Ok(no);
    }
    let one = KNOWN.lock().expect("nothing panics while it is held").entry(id.clone()).or_default().clone();
    let mut kept = one.lock().await;
    if let Some((_, v)) = kept.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(8)) {
        return Ok(Json(v.clone()).into_response());
    }
    let look = async {
        let m = app.machine(&id).await?;
        let (all, known, info) = tokio::join!(m.docker.list_containers(None), samples(&app), m.docker.info());
        let (all, known) = (all?, known?);
        let of = |c: &ContainerSummary| c.labels.as_ref().and_then(|l| l.get(label::SERVICE)).cloned();
        let mut count: HashMap<String, usize> = HashMap::new();
        all.iter().filter_map(of).for_each(|s| *count.entry(s).or_default() += 1);
        // The worker looked at a service a moment ago: that is good for one that has a single container.
        let asked: Vec<(String, Option<Sample>)> = all
            .iter()
            .map(|c| {
                let seen = of(c).filter(|s| count.get(s) == Some(&1)).and_then(|s| known.iter().find(|k| k.scope == s).cloned());
                (c.id.clone().unwrap_or_default(), seen)
            })
            .collect();
        let docker = m.docker.clone();
        let uses = stream::iter(asked.into_iter().map(move |(id, seen)| {
            let docker = docker.clone();
            async move {
                if let Some(s) = seen {
                    return Some((id, json!({ "cpu": s.cpu, "memory": s.memory, "memoryLimit": s.memory_limit })));
                }
                let u = timeout(Duration::from_millis(3500), Use::now(&docker, &id)).await.ok()??;
                Some((id, json!({ "cpu": u.cpu, "memory": u.memory, "memoryLimit": Some(u.memory_limit).filter(|l| *l > 0) })))
            }
        }))
        .buffer_unordered(10)
        .filter_map(async |x| x)
        .collect::<Map<String, Value>>()
        .await;
        let cores = info.ok().and_then(|i| i.ncpu).filter(|n| *n > 0).unwrap_or(1);
        anyhow::Ok(json!({ "stats": uses, "cpus": cores }))
    };
    Ok(match look.await {
        Ok(v) => {
            *kept = Some((Instant::now(), v.clone()));
            Json(v)
        }
        Err(_) => Json(json!({ "stats": {}, "cpus": 1 })),
    }
    .into_response())
}

/* Health */

async fn health(app: &App, m: &Machine) -> anyhow::Result<Value> {
    let s = settings::many(&app.db, &["workerHeartbeat", "cleanupDiskThreshold"].map(str::to_owned)).await?;
    let beat = s.get("workerHeartbeat").and_then(|v| v.as_str()?.parse::<DateTime<Utc>>().ok());
    let worker = beat.is_some_and(|t| Utc::now() - t < TimeDelta::seconds(60));
    let (status, message, kind, stopped): (String, Option<String>, String, bool) =
        sqlx::query_as("select status, status_message, proxy_kind, proxy_stopped from server where id = $1").bind(&m.row.id).fetch_one(&app.db).await?;
    let (kind, reachable) = (Kind::read(&kind), m.is_local() || status != "unreachable");
    let wait = Duration::from_secs(8);
    let container = m.proxy_container();
    let (docker_ok, proxy_ok, now) = if reachable {
        tokio::join!(
            async { timeout(wait, m.docker.ping()).await.is_ok_and(|r| r.is_ok()) },
            async {
                // Serve runs none there: nothing is missing.
                kind == Kind::None
                    || timeout(wait, m.docker.inspect_container(&container, None)).await.is_ok_and(|r| r.is_ok_and(|i| i.state.and_then(|s| s.running) == Some(true)))
            },
            async { timeout(wait, metrics::snapshot(app, m)).await.ok()?.ok() },
        )
    } else {
        (false, false, None)
    };
    let disk = now.filter(|n| n.disk.1 > 0).map_or(0.0, |n| n.disk.0 as f64 / n.disk.1 as f64 * 100.0);
    let mut issues = Vec::new();
    if !reachable {
        issues.push(message.filter(|m| !m.is_empty()).map_or_else(|| "The server is unreachable".to_owned(), |m| format!("Unreachable: {m}")));
    } else if !docker_ok {
        issues.push("Docker is not reachable".into());
    }
    if reachable && !proxy_ok {
        issues.push(if stopped { "The proxy was stopped by an admin".into() } else { format!("The {} proxy is not running", kind.label()) });
    }
    if !worker {
        issues.push("The worker is not running".into());
    }
    if disk >= s.get("cleanupDiskThreshold").and_then(Value::as_f64).unwrap_or(80.0) {
        issues.push(format!("Disk is {}% full", disk.round()));
    }
    Ok(json!({ "docker": docker_ok, "proxy": proxy_ok, "worker": worker, "reachable": reachable, "diskPercent": disk, "issues": issues }))
}

/// What Docker says of the machine, with the parts that only its shell knows.
async fn host(app: &App, m: &Machine) -> anyhow::Result<Value> {
    let script = "docker compose version --short 2>/dev/null; echo '|'; docker buildx version 2>/dev/null | cut -d' ' -f2; echo '|'; cut -d' ' -f1 /proc/uptime";
    let options = crate::machine::Options { limit: Some(Duration::from_secs(15)), ..Default::default() };
    let (info, said, facts) =
        tokio::join!(m.docker.info(), m.run_with(script, options), sqlx::query_scalar::<_, Value>("select info from server where id = $1").bind(&m.row.id).fetch_one(&app.db),);
    let (i, facts) = (info.unwrap_or_default(), facts?);
    let said = said.map(|o| o.stdout).unwrap_or_default();
    let mut parts = said.split('|').map(str::trim);
    let mut next = || parts.next().filter(|p| !p.is_empty()).map(str::to_owned);
    let (compose, buildx, up) = (next(), next(), next().and_then(|u| u.parse::<f64>().ok()).filter(|u| *u > 0.0));
    let or = |v: Option<Value>, key: &str, last: Value| v.or_else(|| facts.get(key).filter(|v| !v.is_null()).cloned()).unwrap_or(last);
    Ok(json!({
        "name": i.name.unwrap_or_else(|| m.row.name.clone()),
        "os": or(i.operating_system.map(Value::from), "os", json!("Unknown")),
        "kernel": or(i.kernel_version.map(Value::from), "kernel", json!("")),
        "arch": or(i.architecture.map(Value::from), "arch", json!("")),
        "cpus": or(i.ncpu.map(Value::from), "cpus", json!(0)),
        "memory": or(i.mem_total.map(Value::from), "memory", json!(0)),
        "docker": i.server_version,
        "compose": compose,
        "buildx": buildx,
        "storageDriver": i.driver,
        "dockerRoot": i.docker_root_dir,
        "containers": { "total": i.containers.unwrap_or(0), "running": i.containers_running.unwrap_or(0) },
        "images": i.images.unwrap_or(0),
        "upSince": up.map(|u| crate::status::iso(Utc::now() - TimeDelta::milliseconds((u * 1000.0) as i64))),
    }))
}

/// The proxy's container as it is.
async fn proxy_status(m: &Machine) -> Value {
    let info = docker::found(m.docker.inspect_container(&m.proxy_container(), None).await).ok().flatten();
    let (state, config) = (info.as_ref().and_then(|i| i.state.as_ref()), info.as_ref().and_then(|i| i.config.as_ref()));
    let kind = config.and_then(|c| c.labels.as_ref()?.get("serve.proxy-kind")).map(String::as_str).or(info.as_ref().map(|_| "nginx"));
    json!({ "exists": info.is_some(), "running": state.and_then(|s| s.running) == Some(true), "image": config.and_then(|c| c.image.as_ref()), "startedAt": state.and_then(|s| s.started_at.as_ref()), "kind": kind })
}

async fn overview(app: &App, m: &Machine) -> anyhow::Result<Value> {
    let (host, mut health, proxy) = tokio::try_join!(host(app, m), health(app, m), async { Ok(proxy_status(m).await) })?;
    health["proxyStartedAt"] = proxy["startedAt"].clone();
    let (http, https) = m.proxy_ports();
    let port = |p: u16| if p > 0 { p.to_string() } else { "off".into() };
    let ports = if http > 0 || https > 0 { format!("{} / {}", port(http), port(https)) } else { "None (tunnels only)".into() };
    let nixpacks = m.is_local().then(|| dashboard::is_installed("nixpacks"));
    Ok(json!({ "host": host, "health": health, "extra": { "nixpacks": nixpacks, "dataDir": m.dir(), "proxyPorts": ports } }))
}

/* Containers and disk */

/// What one of Serve's own containers does.
fn role(labels: &HashMap<String, String>, name: &str) -> String {
    let kind = labels.get(label::KIND).map(String::as_str);
    let own = std::env::var("SERVE_PROXY_CONTAINER").is_ok_and(|n| n == name);
    if kind == Some("proxy") || own || name == "serve-proxy" {
        return format!("{} proxy", Kind::read(labels.get("serve.proxy-kind").map_or("nginx", String::as_str)).label());
    }
    match kind {
        Some("proxy-relay") => "Host port relay".into(),
        Some("proxy-host-ports") => "Host port listeners".into(),
        Some("mesh") => "Private network".into(),
        Some("mesh-link") => "Private network name".into(),
        Some(k) => k.replace(['-', '_'], " "),
        None => match labels.get("com.docker.compose.service").map_or(name, String::as_str) {
            n if n.contains("worker") => "Worker",
            n if n.contains("db") || n.contains("postgres") => "Serve database",
            n if n.contains("proxy") => "nginx proxy",
            _ => "Dashboard",
        }
        .into(),
    }
}

/// All containers of a server: Serve's own, those of services, and others.
async fn containers(app: &App, m: &Machine) -> anyhow::Result<Vec<Value>> {
    let all = m.docker.list_containers(Some(ListContainersOptionsBuilder::default().all(true).build())).await?;
    let with = |key: &str| all.iter().filter_map(|c| c.labels.as_ref()?.get(key)).cloned().collect::<HashSet<String>>().into_iter().collect::<Vec<_>>();
    let (services, tunnels) = tokio::try_join!(
        sqlx::query_as::<_, (String, String, String, String, String)>(
            "select s.id, s.name, p.id, p.name, o.name from service s join project p on p.id = s.project_id join organization o on o.id = p.organization_id where s.id = any($1)"
        )
        .bind(with(label::SERVICE))
        .fetch_all(&app.db),
        // Connectors of every organization run here: whose is each one?
        sqlx::query_as::<_, (String, String)>("select t.id, o.name from cloudflare_tunnel t join organization o on o.id = t.organization_id where t.id = any($1)")
            .bind(with("serve.tunnel"))
            .fetch_all(&app.db),
    )?;
    let tunnels: HashMap<String, String> = tunnels.into_iter().collect();
    let mut out: Vec<(u8, bool, String, Value)> = all
        .into_iter()
        .map(|c| {
            let (labels, id) = (c.labels.unwrap_or_default(), c.id.unwrap_or_default());
            let name = c.names.and_then(|n| n.first().map(|n| n.trim_start_matches('/').to_owned())).unwrap_or_else(|| id.chars().take(12).collect());
            let service = labels.get(label::SERVICE).filter(|s| !s.is_empty());
            let (order, kind) = if service.is_some() {
                (1, "service")
            } else if is_system(&json!(labels), &name) {
                (0, "system")
            } else {
                (2, "unmanaged")
            };
            let of = service.and_then(|id| services.iter().find(|s| s.0 == *id));
            let replaced = name.ends_with("-before-serve");
            let role = match kind {
                "system" => Some(match labels.get("serve.tunnel") {
                    Some(t) => format!("{} · {}", role(&labels, &name), tunnels.get(t).map_or("deleted", String::as_str)),
                    None => role(&labels, &name),
                }),
                "service" if of.is_none() => Some(labels.get("serve.slug").cloned().unwrap_or_else(|| "Serve service".into())),
                _ => replaced.then(|| "Replaced by a Serve service, kept for a rollback".into()),
            };
            let mut ports: Vec<String> = Vec::new();
            for p in c.ports.unwrap_or_default() {
                let Some(outside) = p.public_port else { continue };
                let text = format!("{outside}→{}{}", p.private_port, if p.typ.is_some_and(|t| t.to_string() == "udp") { "/udp" } else { "" });
                if !ports.contains(&text) {
                    ports.push(text);
                }
            }
            let image = c.image.unwrap_or_default();
            let image = image.strip_prefix("sha256:").map_or_else(|| image.clone(), |i| i.chars().take(12).collect());
            let state = c.state.map(|s| s.to_string()).unwrap_or_default();
            let v = json!({
                "id": id, "name": name, "image": image, "state": state, "status": c.status, "created": c.created.unwrap_or(0) * 1000, "ports": ports, "kind": kind, "role": role,
                "retired": kind == "unmanaged" && replaced, "composeService": labels.get("com.docker.compose.service"),
                "service": of.map(|(id, name, project, project_name, organization)| json!({ "id": id, "name": name, "projectId": project, "projectName": project_name, "organizationName": organization })),
            });
            (order, state != "running", name, v)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then_with(|| by_name(&a.2, &b.2)));
    Ok(out.into_iter().map(|(.., v)| v).collect())
}

async fn resources(app: &App, m: &Machine) -> anyhow::Result<Value> {
    let (all, images, volumes, networks) = tokio::join!(
        containers(app, m),
        m.docker.list_images(None::<bollard::query_parameters::ListImagesOptions>),
        m.docker.list_volumes(None::<bollard::query_parameters::ListVolumesOptions>),
        m.docker.list_networks(None::<bollard::query_parameters::ListNetworksOptions>)
    );
    let volumes = volumes.ok().and_then(|v| v.volumes).map_or(0, |v| v.len());
    Ok(json!({ "containers": all?, "summary": { "images": images.map_or(0, |i| i.len()), "volumes": volumes, "networks": networks.map_or(0, |n| n.len()) } }))
}

/// Docker's disk use. Each kind is asked for alone with a limit of its own: counting volumes can take long.
async fn usage(m: &Machine) -> Value {
    if !timeout(Duration::from_secs(5), m.docker.ping()).await.is_ok_and(|r| r.is_ok()) {
        return json!({ "reachable": false, "images": null, "containers": null, "volumes": null, "buildCache": null, "failed": [] });
    }
    // Ok(None): it took too long.
    let ask = async |kind: &str| match timeout(Duration::from_secs(10), m.ask_docker(&format!("/system/df?type={kind}"))).await {
        Ok(Ok(v)) => Ok(Some(v)),
        Ok(Err(_)) => Err(kind.to_owned()),
        Err(_) => Ok(None),
    };
    // Docker's old and new way to say it.
    let list = |v: &Value, old: &str, new: &str| -> Vec<Value> {
        [&v[old], &v[new]["Items"], &v[old.to_owned() + "DiskUsage"]["Items"]].into_iter().find_map(Value::as_array).cloned().unwrap_or_default()
    };
    let sum = |all: &[Value], f: &dyn Fn(&Value) -> i64| all.iter().map(f).map(|n| n.max(0)).sum::<i64>();
    let n = |v: &Value| v.as_i64().unwrap_or(0);
    let (images, containers, volumes, cache) = tokio::join!(ask("image"), ask("container"), ask("volume"), ask("build-cache"));
    let mut failed = Vec::new();
    let mut part = |r: std::result::Result<Option<Value>, String>, f: &dyn Fn(Value) -> Value| match r {
        Ok(v) => v.map(f).unwrap_or_default(),
        Err(kind) => {
            failed.push(kind);
            Value::Null
        }
    };
    let images = part(images, &|v| {
        let all = list(&v, "Images", "ImageUsage");
        let total = [&v["LayersSize"], &v["ImageUsage"]["TotalSize"]].into_iter().find_map(Value::as_i64);
        json!({ "count": all.len(), "size": total.unwrap_or_else(|| sum(&all, &|i| n(&i["Size"]))), "unused": all.iter().filter(|i| n(&i["Containers"]) == 0).count() })
    });
    let containers = part(containers, &|v| {
        let all = list(&v, "Containers", "ContainerUsage");
        json!({ "count": all.len(), "size": sum(&all, &|c| n(&c["SizeRw"])) })
    });
    let volumes = part(volumes, &|v| {
        let all = list(&v, "Volumes", "VolumeUsage");
        json!({ "count": all.len(), "size": sum(&all, &|x| n(&x["UsageData"]["Size"])) })
    });
    let cache = part(cache, &|v| {
        let all = list(&v, "BuildCache", "BuildCacheUsage");
        json!({ "count": all.len(), "size": sum(&all, &|x| n(&x["Size"])) })
    });
    json!({ "reachable": true, "images": images, "containers": containers, "volumes": volumes, "buildCache": cache, "failed": failed })
}

/* The proxy's page */

async fn proxy_page(app: &App, m: &Machine) -> anyhow::Result<Value> {
    let (id, db) = (&m.row.id, &app.db);
    #[derive(FromRow)]
    struct Saved {
        proxy_kind: String,
        proxy_config: Option<Value>,
        proxy_stopped: bool,
        proxy_switch: Option<Value>,
        trusted_proxies: Option<Value>,
        owner_organization_id: Option<String>,
    }
    let s: Saved = sqlx::query_as("select proxy_kind, proxy_config, proxy_stopped, proxy_switch, trusted_proxies, owner_organization_id from server where id = $1")
        .bind(id)
        .fetch_one(db)
        .await?;
    let kind = Kind::read(&s.proxy_kind);
    let (status, test, files, definition, changes) =
        tokio::join!(proxy_status(m), proxy::test(app, m), proxy::site_files(m, kind), proxy::definition(app, m), proxy::switch::changes(db, id));
    let files = files?;
    let set = settings::many(db, &["acmeEmail", "rootOrganizationId", "proxyCustomConfig", "dashboardDomain"].map(str::to_owned)).await?;
    // Accounts of who owns the server. Traefik keeps the token, so only those that do not end.
    let owner = s.owner_organization_id.clone().or_else(|| set.get("rootOrganizationId").and_then(|v| v.as_str().map(str::to_owned)));
    let accounts: Vec<(String, String, String)> = sqlx::query_as(
        "select a.id, a.name, a.provider from cloudflare_account a join cloudflare_credential c on c.id = a.credential_id where a.organization_id = $1 and c.auth_type = 'token'",
    )
    .bind(owner)
    .fetch_all(db)
    .await?;
    let ids: Vec<&str> = files.iter().filter_map(|f| f["serviceId"].as_str()).collect();
    let services: Vec<(String, String, String)> = sqlx::query_as("select id, name, project_id from service where id = any($1)").bind(ids).fetch_all(db).await?;
    let config = s.proxy_config.unwrap_or_else(|| json!({}));
    let running = if kind == Kind::None { Kind::Nginx } else { kind };
    let own = &config[running.id()];
    // Values of the environment are secrets: only their names are shown, below.
    let bare = |k: &str| {
        let mut v = config[k].as_object().cloned().unwrap_or_default();
        v.shift_remove("container");
        v
    };
    let mut traefik = bare("traefik");
    let d = config["traefik"]["dashboard"].clone();
    traefik.insert(
        "dashboard".into(),
        if d.is_object() { json!({ "enabled": d["enabled"], "hostname": d["hostname"], "username": d["username"], "hasPassword": true }) } else { Value::Null },
    );
    let files: Vec<Value> = files
        .into_iter()
        .map(|mut f| {
            let name = f["file"].as_str().unwrap_or_default().to_owned();
            let of = f["serviceId"].as_str().and_then(|id| services.iter().find(|s| s.0 == id));
            let label = match (name.as_str(), f["kind"].as_str()) {
                ("main/nginx.conf", _) => "Main configuration".into(),
                ("main/proxy_params.conf", _) => "Proxy headers".into(),
                ("main/caddy/Caddyfile", _) => "Caddyfile".into(),
                ("_serve.yml", _) => "Shared routers and error pages".into(),
                (_, Some("dashboard")) => {
                    set.get("dashboardDomain").and_then(Value::as_str).filter(|d| !d.is_empty()).map_or_else(|| "Dashboard".to_owned(), |d| format!("Dashboard · {d}"))
                }
                (_, Some("custom")) => "Shared nginx directives (all servers)".into(),
                (n, Some("other")) => n.to_owned(),
                _ => of.map_or_else(|| "Removed service".to_owned(), |s| s.1.clone()),
            };
            f["label"] = label.into();
            f["href"] = of.map(|(id, _, project)| format!("/projects/{project}/services/{id}/domains")).into();
            f
        })
        .collect();
    let c = &own["container"];
    let list = |v: &Value| if v.is_array() { v.clone() } else { json!([]) };
    let env: Vec<Value> = c["env"].as_array().into_iter().flatten().map(|e| json!({ "name": e["name"], "hasValue": e["value"].as_str().is_some_and(|v| !v.is_empty()) })).collect();
    let usual = proxy::image(running);
    let image = [&status["image"], &c["image"]].into_iter().find(|v| v.as_str().is_some_and(|i| !i.is_empty())).cloned().unwrap_or_else(|| json!(usual));
    let (http, https) = m.proxy_ports();
    let d = proxy::Defaults::read(&own["defaults"]);
    Ok(json!({
        "serverId": id,
        "trustedProxies": s.trusted_proxies,
        "changes": changes?,
        "ports": { "proxyHttpPort": http, "proxyHttpsPort": https },
        "status": {
            "running": status["running"], "exists": status["exists"], "image": image, "kind": status["kind"], "startedAt": status["startedAt"], "container": m.proxy_container(),
            "ports": { "http": http, "https": https },
        },
        "test": test?,
        "kind": kind.id(),
        "stopped": s.proxy_stopped,
        "switchState": s.proxy_switch,
        "acmeEmail": set.get("acmeEmail"),
        "cloudflareAccounts": accounts.iter().map(|(id, name, provider)| json!({ "id": id, "name": name, "provider": provider })).collect::<Vec<_>>(),
        "settings": { "nginx": bare("nginx"), "caddy": bare("caddy"), "traefik": traefik },
        // What is shared by Root's servers is not for a server that an organization owns.
        "customConfig": if s.owner_organization_id.is_some() { Value::Null } else { set.get("proxyCustomConfig").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!("")) },
        "customFiles": list(&own["files"]),
        "defaults": { "catchAll": d.catch_all, "unknownRedirect": d.unknown_redirect, "unavailablePage": d.unavailable_page, "httpsRedirect": d.https_redirect },
        "container": {
            "image": c["image"].as_str().unwrap_or_default(), "args": list(&c["args"]), "env": env, "volumes": list(&c["volumes"]), "ports": list(&c["ports"]), "customized": c.is_object(),
        },
        "defaultImage": usual,
        "definition": definition.ok().flatten(),
        "maxBodySize": "100m",
        "files": files,
    }))
}

/* All of them */

pub async fn mesh(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Response> {
    if let Err(no) = server(&app, &me, &id, false).await {
        return Ok(no);
    }
    Ok(Json(mesh::view::overview(&app, &id, true).await?).into_response())
}

/// One part of a server's pages. null: it did not answer in time.
pub async fn part(State(app): State<Shared>, me: Member, Path((id, part)): Path<(String, String)>) -> Result<Response> {
    if !matches!(part.as_str(), "health" | "overview" | "proxy" | "resources" | "hostname" | "usage" | "disk" | "mesh" | "tailscale") {
        return Ok(refused(404, "Not found"));
    }
    let (row, manages) = match server(&app, &me, &id, matches!(part.as_str(), "health" | "overview")).await {
        Ok(found) => found,
        Err(no) => return Ok(no),
    };
    if part == "tailscale" && !me.is_instance_admin {
        return Ok(refused(403, "Not allowed"));
    }
    let work = async {
        anyhow::Ok(match part.as_str() {
            "mesh" => mesh::view::overview(&app, &id, false).await?,
            "tailscale" => tailscale::view(&app, &id).await?.unwrap_or_default(),
            part => {
                let m = app.machine(&id).await?;
                match part {
                    "health" => health(&app, &m).await?,
                    "overview" => overview(&app, &m).await?,
                    "proxy" => proxy_page(&app, &m).await?,
                    "resources" => resources(&app, &m).await?,
                    "hostname" => m.docker.info().await.ok().and_then(|i| i.name).unwrap_or_else(|| m.row.name.clone()).into(),
                    "usage" => usage(&m).await,
                    _ => metrics::snapshot(&app, &m).await?.view()["disk"].take(),
                }
            }
        })
    };
    let limit = Duration::from_secs(if part == "usage" { 25 } else { 12 });
    let mut v = match timeout(limit, work).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            tracing::debug!("The {part} of {}: {e:#}", row.name);
            Value::Null
        }
        Err(_) => Value::Null,
    };
    match part.as_str() {
        "hostname" if v.is_null() => v = row.name.into(),
        "usage" if v.is_null() => v = json!({ "reachable": false, "images": null, "containers": null, "volumes": null, "buildCache": null, "failed": [] }),
        // How it is set up is for those who manage it.
        "overview" if !manages && v.is_object() => v["extra"]["dataDir"] = Value::Null,
        _ => {}
    }
    Ok(Json(v).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        let l = |all: &[(&str, &str)]| all.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect::<HashMap<_, _>>();
        assert_eq!(role(&l(&[("serve.kind", "proxy"), ("serve.proxy-kind", "caddy")]), "x"), "Caddy proxy");
        assert_eq!(
            (role(&l(&[("serve.kind", "host-shell")]), "x"), role(&l(&[]), "serve-worker"), role(&l(&[]), "serve-db")),
            ("host shell".into(), "Worker".into(), "Serve database".into())
        );
    }
}
