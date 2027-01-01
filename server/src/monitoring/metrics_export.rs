//! GET /api/v1/metrics: what the worker and the servers' agents store already, as Prometheus reads it (text format
//! 0.0.4).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use bollard::query_parameters::ListContainersOptionsBuilder;
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::{StreamExt, future::join_all, stream};
use serde_json::Value;
use sqlx::FromRow;
use tokio::{sync::Mutex, time::timeout};

use crate::{
    App,
    docker::{self, label},
    monitoring::{agent, metrics::server_scope},
};

pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
/// Scrapes of one token in a minute.
pub const MOST: i64 = 60;

/// Prometheus may ask from several places every few seconds: an answer is good for this long.
const KEEP: Duration = Duration::from_secs(5);
const LIST_FRESH: Duration = Duration::from_secs(30);
const LIST_USABLE: Duration = Duration::from_secs(300);
/// An older figure is not shown: the service stopped, or its server no longer reports.
const SAMPLE_SECONDS: i32 = 180;
/// Rates are over this many whole minutes before the current one.
const MINUTES: i32 = 5;
const AGENT_LIST: TimeDelta = TimeDelta::seconds(60);

const SERVICE: [&str; 8] = ["idle", "building", "deploying", "running", "stopped", "failed", "crashed", "restarting"];
const DEPLOYMENT: [&str; 8] = ["waiting", "queued", "building", "deploying", "success", "failed", "cancelled", "superseded"];

/// How far a token reaches.
pub struct Scope<'a> {
    pub organization_id: &'a str,
    pub project_ids: Option<&'a [String]>,
    /// They come from the access log: for tokens that may read logs.
    pub requests: bool,
    /// The servers' own figures are of every organization: for admins of the Root organization.
    pub hosts: bool,
}

/* The format */

type Labels = Vec<(&'static str, String)>;

#[derive(Default)]
struct Page(Vec<(&'static str, &'static str, String, String)>);

/// One metric of the page.
#[derive(Clone, Copy)]
struct Metric(usize);

fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

impl Page {
    fn gauge(&mut self, name: &'static str, help: impl Into<String>) -> Metric {
        self.0.push((name, "gauge", help.into(), String::new()));
        Metric(self.0.len() - 1)
    }

    fn counter(&mut self, name: &'static str, help: impl Into<String>) -> Metric {
        self.0.push((name, "counter", help.into(), String::new()));
        Metric(self.0.len() - 1)
    }

    /// Nothing without a value, and no counter below zero.
    fn add(&mut self, m: Metric, labels: &Labels, value: impl Into<Option<f64>>) {
        let (name, kind, _, samples) = &mut self.0[m.0];
        let Some(value) = value.into().filter(|v| *kind != "counter" || *v >= 0.0) else { return };
        let labels = labels.iter().map(|(k, v)| format!("{k}=\"{}\"", escaped(v))).collect::<Vec<_>>().join(",");
        let _ = writeln!(samples, "{name}{{{labels}}} {value}");
    }

    fn render(self) -> String {
        let with = self.0.into_iter().filter(|f| !f.3.is_empty());
        with.map(|(name, kind, help, samples)| format!("# HELP {name} {}\n# TYPE {name} {kind}\n{samples}", help.replace('\\', "\\\\").replace('\n', "\\n"))).collect()
    }
}

fn round(n: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (n * f).round() / f
}

/* What is stored */

#[derive(FromRow, Clone, Default)]
struct Service {
    id: String,
    name: String,
    slug: String,
    r#type: String,
    status: String,
    server_id: String,
    distribution: Option<Value>,
    organization: String,
    project: String,
    environment: String,
}

#[derive(FromRow)]
struct Server {
    id: String,
    name: String,
    is_local: bool,
    status: String,
    agent: Option<Value>,
    info: Value,
}

#[derive(FromRow, Clone)]
struct Sample {
    scope: String,
    cpu: i64,
    memory: i64,
    memory_limit: Option<i64>,
    net_rx: Option<i64>,
    net_tx: Option<i64>,
    disk: Option<i64>,
    disk_total: Option<i64>,
    created_at: DateTime<Utc>,
}

#[derive(Clone)]
struct Container {
    service_id: String,
    server_id: String,
    name: String,
    state: String,
    restarts: Option<i64>,
}

async fn samples(app: &App, scopes: &[String]) -> sqlx::Result<HashMap<String, Sample>> {
    let rows: Vec<Sample> = sqlx::query_as(
        "select distinct on (scope) scope, cpu::bigint, memory::bigint, memory_limit::bigint, net_rx::bigint, net_tx::bigint, disk::bigint, disk_total::bigint, created_at
         from metric where scope = any($1) and created_at >= now() - make_interval(secs => $2) order by scope, created_at desc",
    )
    .bind(scopes)
    .bind(f64::from(SAMPLE_SECONDS))
    .fetch_all(&app.db)
    .await?;
    Ok(rows.into_iter().map(|r| (r.scope.clone(), r)).collect())
}

/// What a server's agent said of its containers, when it is new.
fn told(s: &Server) -> Option<Vec<Container>> {
    let a = s.agent.as_ref()?;
    let at: DateTime<Utc> = a["containersAt"].as_str()?.parse().ok()?;
    if a["error"].as_str().is_some_and(|e| !e.is_empty()) || Utc::now() - at >= AGENT_LIST {
        return None;
    }
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let one = |c: &Value| Container {
        service_id: text(&c["service"]),
        server_id: s.id.clone(),
        name: text(&c["name"]).trim_start_matches('/').to_owned(),
        state: text(&c["state"]),
        restarts: c["restartCount"].as_i64(),
    };
    Some(a["containers"].as_array()?.iter().map(one).filter(|c| !c.service_id.is_empty()).collect())
}

async fn asked(app: &App, server_id: &str) -> anyhow::Result<Vec<Container>> {
    let m = app.machine(server_id).await?;
    let filters = HashMap::from([("label", vec![label::SERVICE.to_owned()])]);
    let all = m.docker.list_containers(Some(ListContainersOptionsBuilder::default().all(true).filters(&filters).build())).await?;
    let one = async |c: bollard::models::ContainerSummary| {
        let id = c.id.unwrap_or_default();
        let info = docker::found(m.docker.inspect_container(&id, None).await).ok().flatten();
        let state = info.as_ref().and_then(|i| i.state.as_ref()?.status).map(|s| s.to_string());
        Container {
            service_id: c.labels.and_then(|mut l| l.remove(label::SERVICE)).unwrap_or_default(),
            server_id: server_id.to_owned(),
            name: c.names.and_then(|n| n.first().map(|n| n.trim_start_matches('/').to_owned())).unwrap_or_else(|| id.chars().take(12).collect()),
            state: state.or_else(|| c.state.map(|s| s.to_string())).unwrap_or_default(),
            restarts: info.map(|i| i.restart_count.unwrap_or(0)),
        }
    };
    Ok(stream::iter(all).map(one).buffer_unordered(8).collect().await)
}

/// The containers of a server, whose Docker is asked at most every 30 seconds however many scrape.
async fn containers(app: &App, s: &Server) -> Vec<Container> {
    type Kept = Arc<Mutex<Option<(Instant, Vec<Container>)>>>;
    static KNOWN: LazyLock<Mutex<HashMap<String, Kept>>> = LazyLock::new(Mutex::default);
    if let Some(all) = told(s) {
        return all;
    }
    // One that cannot be reached would hold up the scrape.
    if !s.is_local && s.status != "ready" {
        return Vec::new();
    }
    let one = KNOWN.lock().await.entry(s.id.clone()).or_default().clone();
    let mut kept = one.lock().await;
    if kept.as_ref().is_none_or(|(at, _)| at.elapsed() > LIST_FRESH) {
        match timeout(Duration::from_secs(5), asked(app, &s.id)).await {
            Ok(Ok(all)) => *kept = Some((Instant::now(), all)),
            _ if kept.as_ref().is_some_and(|(at, _)| at.elapsed() > LIST_USABLE) => *kept = None,
            _ => {}
        }
    }
    kept.as_ref().map(|(_, all)| all.clone()).unwrap_or_default()
}

/* The page */

/// The number of a replica of an app (slug-deployment-number); else the container's name.
fn replica_of<'a>(slug: &str, name: &'a str) -> &'a str {
    let number = || {
        let (deployment, n) = name.strip_prefix(slug)?.strip_prefix('-')?.split_once('-')?;
        (deployment.len() == 6 && deployment.bytes().all(|b| b.is_ascii_alphanumeric()) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(n)
    };
    number().unwrap_or(name)
}

pub async fn text(app: &App, scope: &Scope<'_>) -> anyhow::Result<String> {
    type Kept = Arc<Mutex<Option<(Instant, String)>>>;
    static KNOWN: LazyLock<Mutex<HashMap<String, Kept>>> = LazyLock::new(Mutex::default);
    let projects = scope.project_ids.map_or_else(|| "*".to_owned(), |p| p.join(","));
    let key = format!("{}|{projects}|{}|{}", scope.organization_id, scope.requests, scope.hosts);
    let one = {
        let mut all = KNOWN.lock().await;
        if all.len() > 100 {
            all.retain(|_, v| v.try_lock().is_ok_and(|v| v.as_ref().is_some_and(|(at, _)| at.elapsed() < KEEP)));
        }
        all.entry(key).or_default().clone()
    };
    let mut kept = one.lock().await;
    if let Some((_, text)) = kept.as_ref().filter(|(at, _)| at.elapsed() < KEEP) {
        return Ok(text.clone());
    }
    let text = page(app, scope).await?;
    *kept = Some((Instant::now(), text.clone()));
    Ok(text)
}

async fn page(app: &App, scope: &Scope<'_>) -> anyhow::Result<String> {
    let db = &app.db;
    let services: Vec<Service> = sqlx::query_as(
        "select s.id, s.name, s.slug, s.type, s.status, s.server_id, s.distribution, o.slug as organization, p.name as project, e.name as environment
         from service s join project p on p.id = s.project_id join organization o on o.id = p.organization_id join environment e on e.id = s.environment_id
         where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) order by p.name, e.name, s.name",
    )
    .bind(scope.organization_id)
    .bind(scope.project_ids)
    .fetch_all(db)
    .await?;
    let ids: Vec<String> = services.iter().map(|s| s.id.clone()).collect();
    let servers: Vec<Server> = sqlx::query_as("select id, name, is_local, status, agent, info from server").fetch_all(db).await?;
    let used: HashSet<&str> = services
        .iter()
        .flat_map(|s| {
            let more = s.distribution.as_ref().and_then(|d| d["extraServerIds"].as_array()).into_iter().flatten().filter_map(Value::as_str);
            more.chain([s.server_id.as_str()])
        })
        .collect();
    let on = join_all(servers.iter().filter(|s| used.contains(s.id.as_str())).map(|s| containers(app, s)));
    let requests = async {
        if !scope.requests {
            return Ok(None);
        }
        let rows: Vec<(String, f64, f64)> = sqlx::query_as(
            "select d.service_id, sum(r.requests)::float8, sum(r.s5xx)::float8 from request_metric r join domain d on d.hostname = r.hostname
             where d.service_id = any($1) and r.minute >= date_trunc('minute', now()) - make_interval(mins => $2) and r.minute < date_trunc('minute', now()) group by d.service_id",
        )
        .bind(&ids)
        .bind(MINUTES)
        .fetch_all(db)
        .await?;
        sqlx::Result::Ok(Some(rows.into_iter().map(|(id, all, bad)| (id, (all, bad))).collect::<HashMap<_, _>>()))
    };
    let hosts = async {
        let scopes: Vec<String> = servers.iter().filter(|_| scope.hosts).map(|s| server_scope(&s.id)).collect();
        samples(app, &scopes).await
    };
    let (own, deploys, last, requests, hosts, mut on) = tokio::try_join!(
        samples(app, &ids),
        sqlx::query_as::<_, (String, String, i64)>("select service_id, status, count(*) from deployment where service_id = any($1) group by service_id, status")
            .bind(&ids)
            .fetch_all(db),
        sqlx::query_as::<_, (String, DateTime<Utc>)>(
            "select service_id, max(coalesce(finished_at, created_at)) from deployment where service_id = any($1) and status = 'success' group by service_id"
        )
        .bind(&ids)
        .fetch_all(db),
        requests,
        hosts,
        async { Ok(on.await.into_iter().flatten().collect::<Vec<Container>>()) },
    )?;
    on.sort_by(|a, b| a.name.cmp(&b.name));
    let names: HashMap<&str, &str> = servers.iter().map(|s| (s.id.as_str(), s.name.as_str())).collect();
    let server = |id: &str| (*names.get(id).unwrap_or(&id)).to_owned();
    let base = |s: &Service| -> Labels {
        vec![
            ("organization", s.organization.clone()),
            ("project", s.project.clone()),
            ("environment", s.environment.clone()),
            ("service", s.name.clone()),
            ("service_id", s.id.clone()),
            ("server", server(&s.server_id)),
        ]
    };
    let with = |mut l: Labels, k: &'static str, v: &str| {
        l.push((k, v.to_owned()));
        l
    };
    let yes = |b: bool| f64::from(u8::from(b));
    let n = |v: i64| v as f64;
    let mut p = Page::default();

    let info = p.gauge("serve_service_info", "Services of the organization; always 1. The type label says app, database or compose.");
    let up = p.gauge("serve_service_up", "1 when the service is running, else 0.");
    let status = p.gauge("serve_service_status", "Status of the service: 1 for the current status, 0 for the others.");
    for s in &services {
        p.add(info, &with(base(s), "type", &s.r#type), 1.0);
        p.add(up, &base(s), yes(s.status == "running"));
        for one in SERVICE {
            p.add(status, &with(base(s), "status", one), yes(s.status == one));
        }
    }

    let cpu = p.gauge("serve_service_cpu_cores", "CPU the service uses, in cores (1 = one full core), summed over its containers.");
    let memory = p.gauge("serve_service_memory_bytes", "Memory the service uses in bytes (without file cache), summed over its containers.");
    let limit = p.gauge("serve_service_memory_limit_bytes", "Memory limit of one container of the service in bytes (the host memory when it has no limit).");
    let received = p.counter("serve_service_network_receive_bytes_total", "Bytes received by the service's containers since they started.");
    let sent = p.counter("serve_service_network_transmit_bytes_total", "Bytes sent by the service's containers since they started.");
    let at = p.gauge("serve_service_sample_timestamp_seconds", "When the resource figures above were sampled (Unix seconds).");
    for s in &services {
        let Some(x) = own.get(&s.id) else { continue };
        let l = base(s);
        p.add(cpu, &l, round(n(x.cpu) / 10_000.0, 4));
        p.add(memory, &l, n(x.memory));
        p.add(limit, &l, x.memory_limit.filter(|m| *m != 0).map(n));
        p.add(received, &l, x.net_rx.map(n));
        p.add(sent, &l, x.net_tx.map(n));
        p.add(at, &l, n(x.created_at.timestamp()));
    }

    let replicas = p.gauge("serve_service_replicas_running", "Containers of the service that are running.");
    let replica_up = p.gauge("serve_replica_up", "1 when the container is running, else 0.");
    let state = p.gauge("serve_replica_state", "Docker state of the container (running, restarting, exited, ...); 1 for the current state.");
    let restarts = p.counter("serve_replica_restarts_total", "Times Docker restarted the container since it was created.");
    let by_id: HashMap<&str, &Service> = services.iter().map(|s| (s.id.as_str(), s)).collect();
    let (mut running, mut seen) = (HashMap::<&str, i64>::new(), HashSet::new());
    for c in &on {
        // Another organization's on a shared server, or one seen twice.
        let Some(s) = by_id.get(c.service_id.as_str()).filter(|_| seen.insert((&c.server_id, &c.name))) else { continue };
        let mut l = base(s);
        l.pop();
        l.extend([("server", server(&c.server_id)), ("replica", replica_of(&s.slug, &c.name).to_owned()), ("container", c.name.clone())]);
        let is_up = c.state == "running";
        *running.entry(&s.id).or_default() += i64::from(is_up);
        p.add(replica_up, &l, yes(is_up));
        p.add(state, &with(l.clone(), "state", if c.state.is_empty() { "unknown" } else { &c.state }), 1.0);
        p.add(restarts, &l, c.restarts.map(n));
    }
    for s in &services {
        p.add(replicas, &base(s), n(running.get(s.id.as_str()).copied().unwrap_or(0)));
    }

    if let Some(requests) = requests {
        let seconds = f64::from(MINUTES * 60);
        let rate = p.gauge(
            "serve_service_http_requests_per_second",
            format!("Requests to the service's domains per second, averaged over the last {MINUTES} full minutes (from the proxy access log)."),
        );
        let errors = p.gauge("serve_service_http_5xx_per_second", format!("Answers with a 5xx status per second, averaged over the last {MINUTES} full minutes."));
        for s in &services {
            let (all, bad) = requests.get(&s.id).copied().unwrap_or_default();
            p.add(rate, &base(s), round(all / seconds, 4));
            p.add(errors, &base(s), round(bad / seconds, 4));
        }
    }

    let total = p.counter("serve_service_deployments_total", "Deployments of the service ever started.");
    let by_status = p.gauge("serve_service_deployments", "Deployments of the service by their current status.");
    let last_at = p.gauge("serve_service_last_deploy_timestamp_seconds", "When the last successful deployment of the service finished (Unix seconds).");
    let mut counts: HashMap<&str, BTreeMap<&str, i64>> = HashMap::new();
    for (id, status, count) in &deploys {
        counts.entry(id).or_default().insert(status, *count);
    }
    let last: HashMap<String, DateTime<Utc>> = last.into_iter().collect();
    for s in &services {
        let own = counts.remove(s.id.as_str()).unwrap_or_default();
        p.add(total, &base(s), n(own.values().sum()));
        let others = own.keys().copied().filter(|k| !DEPLOYMENT.contains(k));
        for one in DEPLOYMENT.into_iter().chain(others) {
            p.add(by_status, &with(base(s), "status", one), n(own.get(one).copied().unwrap_or(0)));
        }
        p.add(last_at, &base(s), last.get(&s.id).map(|t| n(t.timestamp())));
    }

    if scope.hosts {
        let up = p.gauge("serve_server_up", "1 when Serve can reach the server, else 0.");
        let cpu = p.gauge("serve_server_cpu_usage_ratio", "CPU use of the whole server, from 0 to 1.");
        let cores = p.gauge("serve_server_cpu_cores", "CPU cores of the server.");
        let used = p.gauge("serve_server_memory_used_bytes", "Memory in use on the server (total minus available).");
        let total = p.gauge("serve_server_memory_total_bytes", "Memory of the server.");
        let disk = p.gauge("serve_server_disk_used_bytes", "Disk space used on the volume that holds Serve's data.");
        let disk_total = p.gauge("serve_server_disk_total_bytes", "Size of the volume that holds Serve's data.");
        let load = [
            p.gauge("serve_server_load1", "Load average over 1 minute."),
            p.gauge("serve_server_load5", "Load average over 5 minutes."),
            p.gauge("serve_server_load15", "Load average over 15 minutes."),
        ];
        for s in &servers {
            let l: Labels = vec![("server", s.name.clone()), ("server_id", s.id.clone())];
            let x = hosts.get(&server_scope(&s.id));
            let fresh = s.agent.as_ref().filter(|a| a["snapshot"]["at"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok()).is_some_and(|t| Utc::now() - t < agent::FRESH));
            let (own_cores, own_load) = if s.is_local {
                // This machine: a container sees the host's load.
                let load = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
                let cores = std::thread::available_parallelism().ok().map(|c| c.get() as f64);
                (cores, load.split_whitespace().take(3).filter_map(|v| v.parse().ok()).collect())
            } else if let Some(a) = fresh {
                (a["snapshot"]["cores"].as_f64(), a["snapshot"]["load"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect::<Vec<f64>>())
            } else {
                (s.info["cpus"].as_f64(), Vec::new())
            };
            p.add(up, &l, yes(s.is_local || s.status == "ready"));
            p.add(cpu, &l, x.map(|x| round(n(x.cpu) / 10_000.0, 4)));
            p.add(cores, &l, own_cores);
            p.add(used, &l, x.map(|x| n(x.memory)));
            p.add(total, &l, x.and_then(|x| x.memory_limit).map(n));
            p.add(disk, &l, x.and_then(|x| x.disk).map(n));
            p.add(disk_total, &l, x.and_then(|x| x.disk_total).map(n));
            for (m, v) in load.iter().zip(own_load) {
                p.add(*m, &l, round(v, 2));
            }
        }
    }
    Ok(p.render())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format() {
        let mut p = Page::default();
        let (a, b, _empty) = (p.gauge("a", "One\nline \\"), p.counter("b_total", "B"), p.gauge("c", "C"));
        p.add(a, &vec![("x", "a\"b\\c\nd".into())], 0.25);
        p.add(a, &vec![("x", "y".into())], 12.0);
        p.add(a, &vec![], None);
        p.add(b, &vec![("x", "y".into())], -1.0);
        assert_eq!(p.render(), "# HELP a One\\nline \\\\\n# TYPE a gauge\na{x=\"a\\\"b\\\\c\\nd\"} 0.25\na{x=\"y\"} 12\n");
        assert_eq!((replica_of("web-1", "web-1-a1b2c3-2"), replica_of("web", "web-db-1"), replica_of("web", "other")), ("2", "web-db-1", "other"));
    }
}
