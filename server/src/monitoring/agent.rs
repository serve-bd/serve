//! The metrics agent (metrics-agent/): on every other server with metrics on, it looks at the machine and its containers
//! and sends what it sees to the dashboard, which then need not ask each server every 30 seconds. One that cannot reach
//! the dashboard keeps its samples, and the worker collects them.
//!
//! The program comes with Serve. It is copied to the server into an image of nothing else: no registry has a part in it,
//! and it is always of the dashboard's version.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context, bail};
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    response::{IntoResponse, Response},
};
use bollard::{
    models::{ContainerCreateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum},
    query_parameters::CreateContainerOptionsBuilder,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;
use tokio::time::timeout;

use crate::{
    App, Shared,
    common::{crypto::sha256_hex_of, settings},
    deploy::image::prune_tags,
    docker::{self, label},
    instance::now_iso,
    machine::{Machine, process::Options, sh},
    monitoring::metrics::{self, RAW_HOURS, Row},
    servers::join::{hashed, is_token, secret},
};

const NAME: &str = "serve-agent";
/// One that sent nothing for this long is asked.
pub const FRESH: TimeDelta = TimeDelta::seconds(90);

pub fn is_fresh(agent: &Value) -> bool {
    agent["seenAt"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok()).is_some_and(|t| Utc::now() - t < FRESH)
}

/* The program */

/// What Go calls a CPU.
fn architecture(machine: &str) -> Option<&'static str> {
    match machine.trim().to_lowercase().as_str() {
        "x86_64" | "amd64" => Some("amd64"),
        "aarch64" | "arm64" => Some("arm64"),
        _ => None,
    }
}

struct Program {
    data: Vec<u8>,
    image: String,
}

/// None: it was not built.
async fn program(arch: &str) -> Option<Program> {
    let dirs = [std::env::var_os("SERVE_AGENT_DIR").map(PathBuf::from), Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../metrics-agent/dist").into())];
    for dir in dirs.into_iter().flatten() {
        if let Ok(data) = tokio::fs::read(dir.join(format!("serve-agent-linux-{arch}"))).await {
            let image = format!("{NAME}:{}", &sha256_hex_of(&data)[..12]);
            return Some(Program { data, image });
        }
    }
    None
}

/// Where it finds the dashboard: under its own name, then where it runs.
async fn dashboards(app: &App) -> crate::common::error::Result<String> {
    let own = std::env::var("BETTER_AUTH_URL").unwrap_or_else(|_| "http://localhost:3000".into());
    let domain = settings::text(&app.db, "dashboardDomain").await?.filter(|d| !d.is_empty()).map(|d| format!("https://{d}"));
    let mut all: Vec<String> = domain.into_iter().chain([own.trim_end_matches('/').to_owned()]).collect();
    all.dedup();
    Ok(all.join(","))
}

async fn build(m: &Machine, p: &Program) -> anyhow::Result<()> {
    // HTTPS needs the list of authorities, and an empty image has none.
    let authorities = tokio::fs::read("/etc/ssl/certs/ca-certificates.crt").await.ok();
    let mut text = "FROM scratch\nCOPY serve-agent /serve-agent\n".to_owned();
    let mut files = vec![("serve-agent", p.data.clone(), 0o755)];
    if let Some(data) = authorities {
        text += "COPY ca-certificates.crt /etc/ssl/certs/ca-certificates.crt\n";
        files.push(("ca-certificates.crt", data, 0o644));
    }
    text += "ENTRYPOINT [\"/serve-agent\"]\n";
    files.push(("Dockerfile", text.into_bytes(), 0o644));
    docker::build(&m.docker, &p.image, "agent", &files).await.context("Could not build the metrics agent")
}

async fn save(app: &App, id: &str, agent: Option<&Value>) -> sqlx::Result<()> {
    sqlx::query("update server set agent = $2 where id = $1").bind(id).bind(agent).execute(&app.db).await.map(drop)
}

/* On a server */

/// Starts it, or puts a new one in its place when the program or the dashboard's address changed. False: there is none
/// for this server, which is then asked as before.
pub async fn ensure(app: &App, m: &Machine, log: &(dyn Fn(String) + Sync)) -> anyhow::Result<bool> {
    let (on, agent, arch): (bool, Option<Value>, Option<String>) =
        sqlx::query_as("select metrics_enabled, agent, info->>'arch' from server where id = $1").bind(&m.row.id).fetch_one(&app.db).await?;
    if m.is_local() || !on {
        return Ok(false);
    }
    let arch = match arch.filter(|a| !a.is_empty()) {
        Some(a) => a,
        None => m.run("uname -m").await?.stdout.trim().to_owned(),
    };
    let Some(go) = architecture(&arch) else {
        save(app, &m.row.id, None).await?;
        log(format!("The metrics agent does not run on {arch}; metrics are read over SSH."));
        return Ok(false);
    };
    let Some(p) = program(go).await else { return Ok(false) };
    let urls = dashboards(app).await?;
    let mut agent = agent.filter(Value::is_object).unwrap_or_else(|| json!({}));
    let info = docker::found(m.docker.inspect_container(NAME, None).await)?;
    let runs = info.as_ref().and_then(|i| i.state.as_ref()?.running) == Some(true);
    let config = info.and_then(|i| i.config).unwrap_or_default();
    let env = |name: &str| config.env.iter().flatten().find_map(|e| e.strip_prefix(name)?.strip_prefix('=')).map(str::to_owned);
    // Two that were put there at once can leave the token of one and the container of the other.
    let token = env("SERVE_AGENT_TOKEN").and_then(|t| t.strip_prefix(&format!("{}.", m.row.id)).map(str::to_owned));
    let is_ours = token.is_some_and(|t| is_token(agent["tokenHash"].as_str(), &t));
    if runs && config.image.as_ref() == Some(&p.image) && agent["image"] == p.image && env("SERVE_URLS").as_ref() == Some(&urls) && is_ours {
        if agent["urls"] != urls {
            agent["urls"] = urls.into();
            save(app, &m.row.id, Some(&agent)).await?;
        }
        return Ok(true);
    }
    let started = async {
        if !docker::image_exists(&m.docker, &p.image).await? {
            log("Installing the metrics agent".into());
            build(m, &p).await?;
        }
        let token = secret();
        // Saved before it starts, so that what it sends first is taken.
        let mut next = agent.clone();
        for (k, v) in [
            ("image", json!(p.image)),
            ("urls", json!(urls)),
            ("tokenHash", json!(hashed(&token))),
            ("installedAt", json!(now_iso())),
            ("boot", Value::Null),
            ("seq", json!(0)),
            ("error", Value::Null),
        ] {
            next[k] = v;
        }
        save(app, &m.row.id, Some(&next)).await?;
        docker::remove_now(&m.docker, NAME).await?;
        let body = ContainerCreateBody {
            image: Some(p.image.clone()),
            env: Some(vec![format!("SERVE_URLS={urls}"), format!("SERVE_AGENT_TOKEN={}.{token}", m.row.id), "SERVE_HOST_DATA=/host-data".into()]),
            labels: Some(HashMap::from([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), "agent".to_owned())])),
            host_config: Some(HostConfig {
                restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ALWAYS), maximum_retry_count: None }),
                init: Some(true),
                readonly_rootfs: Some(true),
                tmpfs: Some(HashMap::from([("/tmp".to_owned(), "rw,size=1m".to_owned())])),
                binds: Some(vec!["/var/run/docker.sock:/var/run/docker.sock:ro".into(), format!("{}:/host-data:ro", m.row.data_dir)]),
                // Room for the samples of a day that a busy server kept back: a limit, and not taken before.
                memory: Some(256 << 20),
                log_config: Some(docker::log_config("1m", "2")),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        m.docker.create_container(Some(CreateContainerOptionsBuilder::default().name(NAME).build()), body).await?;
        m.docker.start_container(NAME, None).await?;
        prune_tags(&m.docker, NAME, std::slice::from_ref(&p.image)).await
    };
    if let Err(e) = started.await {
        let why = format!("{e:#}");
        agent["error"] = why.clone().into();
        for (k, v) in [("image", json!("")), ("tokenHash", json!("")), ("installedAt", json!(now_iso()))] {
            if agent[k].is_null() {
                agent[k] = v;
            }
        }
        save(app, &m.row.id, Some(&agent)).await?;
        log(format!("Warning: the metrics agent could not start ({why}); metrics are read over SSH."));
        return Ok(false);
    }
    log("Metrics agent running".into());
    Ok(true)
}

/// Metrics were turned off, or the server is removed.
pub async fn remove(app: &App, m: &Machine) -> anyhow::Result<()> {
    docker::remove_now(&m.docker, NAME).await?;
    prune_tags(&m.docker, NAME, &[]).await?;
    Ok(save(app, &m.row.id, None).await?)
}

/// Collects what one could not send. It hears which samples are kept already, and drops those.
pub async fn drain(app: &App, m: &Machine) -> anyhow::Result<()> {
    let agent: Option<Value> = sqlx::query_scalar("select agent from server where id = $1").bind(&m.row.id).fetch_one(&app.db).await?;
    let agent = agent.unwrap_or_default();
    let mut command = format!("docker exec {NAME} /serve-agent drain --max 240");
    if let Some(boot) = agent["boot"].as_str().filter(|b| !b.is_empty()) {
        command += &format!(" --boot {} --ack {}", sh(boot), agent["seq"].as_i64().unwrap_or(0));
    }
    let said = m.run_with(&command, Options { limit: Some(Duration::from_secs(20)), keep: 32 << 20, ..Options::default() }).await?.ok()?;
    let batch: Batch = serde_json::from_str(&said).context("The agent said something else than samples")?;
    if !batch.samples.is_empty() {
        take(app, &m.row.id, batch, "ssh").await?;
    }
    Ok(())
}

/// The worker's round: each ready server runs the agent of this version while its metrics are on, and none else. One
/// that says nothing is looked at again; one that could not start is tried every ten minutes.
pub async fn sync(app: &App) -> anyhow::Result<()> {
    static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    static TRIED: LazyLock<Mutex<HashMap<String, DateTime<Utc>>>> = LazyLock::new(Mutex::default);
    #[derive(FromRow)]
    struct Server {
        id: String,
        metrics_enabled: bool,
        agent: Option<Value>,
        arch: Option<String>,
    }
    let servers: Vec<Server> =
        sqlx::query_as("select id, metrics_enabled, agent, info->>'arch' as arch from server where not is_local and status = 'ready' and (metrics_enabled or agent is not null)")
            .fetch_all(&app.db)
            .await?;
    let (urls, now) = (dashboards(app).await?, Utc::now());
    let each = servers.into_iter().map(async |s| {
        let agent = s.agent.filter(Value::is_object);
        let failed = agent.as_ref().is_some_and(|a| a["error"].as_str().is_some_and(|e| !e.is_empty()));
        if s.metrics_enabled {
            let image = match architecture(s.arch.as_deref().unwrap_or_default()) {
                Some(arch) => match program(arch).await {
                    Some(p) => Some(p.image),
                    None => return,
                },
                None => None,
            };
            let seen = agent.as_ref().and_then(|a| a["seenAt"].as_str()?.parse::<DateTime<Utc>>().ok());
            let is_well =
                agent.as_ref().is_some_and(|a| !failed && a["image"].as_str() == image.as_deref() && a["urls"] == urls) && seen.is_some_and(|t| now - t < TimeDelta::minutes(3));
            if is_well {
                return;
            }
        }
        let wait = TimeDelta::minutes(if s.metrics_enabled && failed { 10 } else { 3 });
        let tried = TRIED.lock().expect("nothing panics while it is held").get(&s.id).copied();
        if tried.is_some_and(|t| now - t < wait) || !BUSY.lock().expect("nothing panics while it is held").insert(s.id.clone()) {
            return;
        }
        TRIED.lock().expect("nothing panics while it is held").insert(s.id.clone(), now);
        let work = async {
            let m = app.machine(&s.id).await?;
            if s.metrics_enabled { ensure(app, &m, &|_| {}).await.map(drop) } else { remove(app, &m).await }
        };
        // One that cannot be reached now is tried again later.
        if let Ok(Err(e)) = timeout(Duration::from_secs(240), work).await {
            tracing::debug!("The metrics agent of {}: {e:#}", s.id);
        }
        BUSY.lock().expect("nothing panics while it is held").remove(&s.id);
    });
    futures_util::future::join_all(each).await;
    Ok(())
}

/* What it sends */

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Host {
    cpu: f64,
    cores: u64,
    mem_total: f64,
    mem_used: f64,
    disk: f64,
    disk_total: f64,
    load: Vec<f64>,
    uptime: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Used {
    id: String,
    cpu: f64,
    memory: f64,
    memory_limit: f64,
    rx: f64,
    tx: f64,
}

#[derive(Debug, Clone, Deserialize)]
struct Sample {
    /// Each run of the agent numbers its own.
    seq: i64,
    t: i64,
    host: Host,
    #[serde(deserialize_with = "good_ones")]
    services: Vec<Used>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Batch {
    boot: String,
    version: String,
    samples: Vec<Sample>,
    #[serde(default)]
    containers: Vec<Value>,
    containers_at: Option<i64>,
}

/// One odd entry must not cost the rest.
fn good_ones<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Vec::<Value>::deserialize(d)?.into_iter().take(5000).filter_map(|v| serde_json::from_value(v).ok()).collect())
}

impl Batch {
    fn is_sound(&self) -> bool {
        let fine = |n: f64| n.is_finite() && n >= 0.0;
        let host = |h: &Host| [h.cpu, h.mem_total, h.mem_used, h.disk, h.disk_total, h.uptime].into_iter().all(fine) && h.load.len() <= 3;
        (1..=64).contains(&self.boot.len()) && self.version.len() <= 64 && self.samples.len() <= 2880 && self.samples.iter().all(|s| s.seq > 0 && s.t > 0 && host(&s.host))
    }
}

/// A container as the checks read it again. None: it does not look like one.
fn container(v: &Value) -> Option<Value> {
    let text = |key: &str, most: usize| v[key].as_str().filter(|t| t.len() <= most);
    text("id", 128).filter(|i| !i.is_empty())?;
    (text("name", 256).is_some() && text("service", 64).is_some() && text("state", 32).is_some() && v["restartCount"].is_i64() && v["created"].is_i64() && v["exitCode"].is_i64())
        .then_some(())?;
    let mut out = json!({});
    for key in ["id", "name", "service", "deployment", "state", "restartCount", "startedAt", "created", "oomKilled", "exitCode"] {
        if !v[key].is_null() {
            out[key] = v[key].clone();
        }
    }
    Some(out)
}

/// Keeps a batch, once: the server's row knows the last number, so one that comes twice is not kept again. The answer is
/// the number up to which the agent can forget; None when metrics are off.
async fn take(app: &App, server_id: &str, batch: Batch, via: &str) -> anyhow::Result<Option<i64>> {
    let mut tx = app.db.begin().await?;
    let (agent, on, hours): (Option<Value>, bool, i32) = sqlx::query_as("select agent, metrics_enabled, metrics_retention_hours from server where id = $1 for update")
        .bind(server_id)
        .fetch_optional(&mut *tx)
        .await?
        .context("Server not found.")?;
    if !on {
        return Ok(None);
    }
    let mut agent = agent.filter(Value::is_object).unwrap_or_else(|| json!({ "image": "", "tokenHash": "", "installedAt": now_iso() }));
    let after = if agent["boot"] == batch.boot { agent["seq"].as_i64().unwrap_or(0) } else { 0 };
    let ack = batch.samples.iter().map(|s| s.seq).fold(after, i64::max);
    let mut fresh: Vec<Sample> = batch.samples.into_iter().filter(|s| s.seq > after).collect();
    fresh.sort_by_key(|s| s.seq);
    let now = Utc::now();
    let oldest_kept = now - TimeDelta::hours(i64::from(hours).clamp(1, RAW_HOURS));
    let ids: HashSet<String> = fresh.iter().flat_map(|s| s.services.iter().map(|u| u.id.clone())).collect();
    let scopes = metrics::scopes(&mut *tx, server_id, &ids.into_iter().collect::<Vec<_>>()).await?;
    // A server whose clock is ahead says what comes: that counts as now.
    let time = |t: i64| DateTime::from_timestamp_millis(t).unwrap_or(now).min(now);
    let (mut rows, mut oldest) = (Vec::new(), None);
    let whole = |n: f64| n.round() as i64;
    for s in &fresh {
        let at = time(s.t);
        if at < oldest_kept {
            continue;
        }
        oldest = Some(oldest.map_or(at, |o: DateTime<Utc>| o.min(at)));
        rows.push(Row {
            scope: metrics::server_scope(server_id),
            cpu: (s.host.cpu * 100.0).round() as i32,
            memory: whole(s.host.mem_used),
            memory_limit: whole(s.host.mem_total),
            net: None,
            disk: Some((whole(s.host.disk), whole(s.host.disk_total))),
            at: Some(at),
        });
        rows.extend(s.services.iter().filter_map(|u| {
            let scope = scopes.get(&u.id)?.clone();
            Some(Row {
                scope,
                cpu: (u.cpu * 100.0).round() as i32,
                memory: whole(u.memory),
                memory_limit: whole(u.memory_limit),
                net: Some((whole(u.rx), whole(u.tx))),
                disk: None,
                at: Some(at),
            })
        }));
    }
    metrics::save(&mut tx, &rows).await?;
    let iso = |t: DateTime<Utc>| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if let Some(s) = fresh.last() {
        let h = &s.host;
        agent["snapshot"] = json!({
            "at": iso(time(s.t)), "cpu": h.cpu, "cores": h.cores, "memory": { "total": h.mem_total, "used": h.mem_used }, "disk": { "total": h.disk_total, "used": h.disk }, "load": h.load,
            "uptime": h.uptime,
        });
    }
    // Batches can change places on the way: only a newer look at the containers counts. No list with a time is a look
    // that found none.
    if let Some(at) = batch.containers_at.filter(|t| *t > 0).map(time) {
        let before = agent["containersAt"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok());
        if before.is_none_or(|b| at > b) {
            agent["containers"] = batch.containers.iter().take(5000).filter_map(container).collect();
            agent["containersAt"] = iso(at).into();
        }
    }
    for (k, v) in
        [("boot", json!(batch.boot)), ("seq", json!(ack)), ("seenAt", json!(iso(now))), ("via", json!(via)), ("version", json!(Some(batch.version).filter(|v| !v.is_empty())))]
    {
        agent[k] = v;
    }
    sqlx::query("update server set agent = $2 where id = $1").bind(server_id).bind(agent).execute(&mut *tx).await?;
    tx.commit().await?;
    // What was kept back while the server was away: the usual round only looks at the last half hour.
    if let Some(from) = oldest.filter(|t| now - *t > TimeDelta::minutes(20)) {
        metrics::add_up(app, from, now).await?;
    }
    Ok(Some(ack))
}

/// The most that one may send at once.
pub const MOST: usize = 8 << 20;

/// POST /api/agent/metrics. The token is "<server>.<secret>". 410 says that metrics are off.
pub async fn push(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let refused = |status: StatusCode, why: &str| (status, Json(json!({ "error": why }))).into_response();
    let bearer = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_default();
    let done = async {
        let Some((id, token)) = bearer.rsplit_once('.').filter(|(id, token)| !id.is_empty() && !token.is_empty()) else {
            return anyhow::Ok(refused(StatusCode::UNAUTHORIZED, "Unknown agent."));
        };
        let agent: Option<Option<Value>> = sqlx::query_scalar("select agent from server where id = $1 and not is_local").bind(id).fetch_optional(&app.db).await?;
        if !agent.flatten().is_some_and(|a| is_token(a["tokenHash"].as_str(), token)) {
            return Ok(refused(StatusCode::UNAUTHORIZED, "Unknown agent."));
        }
        let Ok(batch) = serde_json::from_slice::<Batch>(&body) else { return Ok(refused(StatusCode::BAD_REQUEST, "Unexpected samples.")) };
        if !batch.is_sound() {
            bail!("unsound");
        }
        Ok(match take(&app, id, batch, "push").await? {
            Some(ack) => Json(json!({ "ack": ack })).into_response(),
            None => refused(StatusCode::GONE, "Metrics are off for this server."),
        })
    };
    done.await.unwrap_or_else(|e| {
        if e.to_string() == "unsound" {
            return refused(StatusCode::BAD_REQUEST, "Unexpected samples.");
        }
        tracing::error!("Samples of an agent: {e:#}");
        refused(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches() {
        let host = json!({ "cpu": 1.5, "cores": 2, "memTotal": 10, "memUsed": 5, "disk": 1, "diskTotal": 2, "load": [0.1], "uptime": 9 });
        let service = json!({ "id": "s", "cpu": 1, "memory": 2, "memoryLimit": 3, "rx": 4, "tx": 5 });
        let batch = |samples: Value| serde_json::from_value::<Batch>(json!({ "boot": "b", "version": "1", "samples": samples }));
        let b = batch(json!([{ "seq": 1, "t": 5, "host": host, "services": [service, { "id": 5 }] }])).unwrap();
        assert!(b.is_sound() && b.samples[0].services.len() == 1);
        assert!(!batch(json!([{ "seq": 0, "t": 5, "host": host, "services": [] }])).unwrap().is_sound() && batch(json!([{}])).is_err());
        let c = json!({ "id": "a", "name": "n", "service": "s", "state": "running", "restartCount": 0, "created": 1, "exitCode": 0, "more": 1 });
        assert_eq!(container(&c).unwrap()["more"], Value::Null);
        assert!(container(&json!({ "id": "a" })).is_none());
        assert_eq!((architecture(" X86_64\n"), architecture("aarch64"), architecture("riscv64")), (Some("amd64"), Some("arm64"), None));
    }
}
