//! How much servers and services use. A sample every 30 seconds for two days, and averages of five minutes for as
//! long as a server keeps them.

use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context, bail};
use bollard::{
    models::ContainerStatsResponse,
    query_parameters::{ListContainersOptionsBuilder, StatsOptionsBuilder},
};
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sqlx::{FromRow, PgExecutor, QueryBuilder};
use tokio::time::timeout;

use crate::{
    App,
    docker::label,
    machine::{LOCAL, Machine, process::Options, sh},
    monitoring::agent,
};

/// Single samples are kept this long at most.
pub const RAW_HOURS: i64 = 48;
const WAIT: Duration = Duration::from_secs(20);

/// What a server's own numbers are kept under.
pub fn server_scope(server_id: &str) -> String {
    if server_id == LOCAL { "server".into() } else { format!("server:{server_id}") }
}

/// What services on a server are kept under. An app's replicas on one of its extra servers are "<service>@<server>",
/// which its charts add up. Containers of another Serve on the same machine have none.
pub async fn scopes(db: impl PgExecutor<'_>, server_id: &str, ids: &[String]) -> sqlx::Result<HashMap<String, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(String, bool, bool)> = sqlx::query_as("select id, server_id = $2, coalesce(distribution->'extraServerIds' ? $2, false) from service where id = any($1)")
        .bind(ids)
        .bind(server_id)
        .fetch_all(db)
        .await?;
    let one = |(id, own, extra): (String, bool, bool)| {
        let scope = if own { id.clone() } else { format!("{id}@{server_id}") };
        (own || extra).then_some((id, scope))
    };
    Ok(rows.into_iter().filter_map(one).collect())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row {
    pub scope: String,
    /// In hundredths of a percent.
    pub cpu: i32,
    pub memory: i64,
    pub memory_limit: i64,
    /// Bytes received and sent.
    pub net: Option<(i64, i64)>,
    /// Used and total.
    pub disk: Option<(i64, i64)>,
    pub at: Option<DateTime<Utc>>,
}

pub async fn save(db: &mut sqlx::PgConnection, rows: &[Row]) -> sqlx::Result<()> {
    for some in rows.chunks(1000) {
        let mut q = QueryBuilder::new("insert into metric (scope, cpu, memory, memory_limit, net_rx, net_tx, disk, disk_total, created_at) ");
        q.push_values(some, |mut b, r| {
            b.push_bind(&r.scope).push_bind(r.cpu).push_bind(r.memory).push_bind(r.memory_limit);
            b.push_bind(r.net.map(|n| n.0)).push_bind(r.net.map(|n| n.1)).push_bind(r.disk.map(|d| d.0)).push_bind(r.disk.map(|d| d.1)).push_bind(r.at.unwrap_or_else(Utc::now));
        });
        q.build().execute(&mut *db).await?;
    }
    Ok(())
}

/* A server as it is now */

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Times {
    idle: u64,
    total: u64,
}

impl Times {
    /// Of the first line of /proc/stat.
    fn read(line: &str) -> Self {
        let n: Vec<u64> = line.split_whitespace().skip(1).map(|v| v.parse().unwrap_or(0)).collect();
        Self { idle: n.get(3).unwrap_or(&0) + n.get(4).unwrap_or(&0), total: n.iter().sum() }
    }

    fn used_since(self, before: Self) -> f64 {
        let total = self.total.saturating_sub(before.total);
        if total == 0 { 0.0 } else { ((1.0 - self.idle.saturating_sub(before.idle) as f64 / total as f64) * 100.0).clamp(0.0, 100.0) }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub cpu: f64,
    pub cores: u64,
    /// Used and total.
    pub memory: (u64, u64),
    pub disk: (u64, u64),
    pub load: Vec<f64>,
    pub uptime: f64,
}

impl Snapshot {
    pub fn view(&self) -> Value {
        json!({
            "cpu": self.cpu, "cores": self.cores, "memory": { "used": self.memory.0, "total": self.memory.1 }, "disk": { "used": self.disk.0, "total": self.disk.1 }, "load": self.load,
            "uptime": self.uptime,
        })
    }

    /// What an agent said, when it is new.
    fn of_agent(agent: &Value) -> Option<Self> {
        let s = &agent["snapshot"];
        let at: DateTime<Utc> = s["at"].as_str()?.parse().ok()?;
        let pair = |v: &Value| (v["used"].as_f64().unwrap_or(0.0) as u64, v["total"].as_f64().unwrap_or(0.0) as u64);
        (Utc::now() - at < agent::FRESH).then(|| Self {
            cpu: s["cpu"].as_f64().unwrap_or(0.0),
            cores: s["cores"].as_u64().unwrap_or(1),
            memory: pair(&s["memory"]),
            disk: pair(&s["disk"]),
            load: s["load"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect(),
            uptime: s["uptime"].as_f64().unwrap_or(0.0),
        })
    }

    fn read(text: &str, before: Option<Times>) -> (Self, Times) {
        let lines: Vec<&str> = text.lines().collect();
        let line = |i: usize| lines.get(i).copied().unwrap_or_default();
        let first = Times::read(line(0));
        let (cpu, last) = match before {
            Some(before) => (first.used_since(before), first),
            None => {
                let second = Times::read(line(1));
                (second.used_since(first), second)
            }
        };
        let numbers = |text: &str| text.split_whitespace().map(|v| v.parse::<f64>().unwrap_or(0.0)).collect::<Vec<_>>();
        let memory = numbers(line(2));
        let (total, free) = (memory.first().unwrap_or(&0.0) * 1024.0, memory.get(1).unwrap_or(&0.0) * 1024.0);
        let disk = numbers(line(3));
        let kilobytes = |i: usize| (disk.get(i).unwrap_or(&0.0) * 1024.0) as u64;
        let out = Self {
            cpu,
            cores: line(6).trim().parse().unwrap_or(1),
            memory: ((total - free).max(0.0) as u64, total as u64),
            disk: (kilobytes(2), kilobytes(1)),
            load: numbers(line(4)),
            uptime: numbers(line(5)).first().copied().unwrap_or(0.0),
        };
        (out, last)
    }
}

/// CPU, memory and disk of a server. A remote server's agent tells them every 30 seconds; only when it has not, the
/// server is asked.
pub async fn snapshot(app: &App, m: &Machine) -> anyhow::Result<Snapshot> {
    static LAST: LazyLock<Mutex<HashMap<String, Times>>> = LazyLock::new(Mutex::default);
    if !m.is_local() {
        let agent: Option<Value> = sqlx::query_scalar("select agent from server where id = $1").bind(&m.row.id).fetch_optional(&app.db).await?.flatten();
        if let Some(s) = agent.as_ref().and_then(Snapshot::of_agent) {
            return Ok(s);
        }
    }
    let before = LAST.lock().expect("nothing panics while it is held").get(&m.row.id).copied();
    let dir = sh(&m.dir());
    // In one go: the CPU twice when there is no earlier look, memory, disk, load, uptime and cores.
    let script = [
        "head -1 /proc/stat".to_owned(),
        if before.is_some() { "echo" } else { "sleep 0.3; head -1 /proc/stat" }.into(),
        "grep -E '^(MemTotal|MemAvailable):' /proc/meminfo | tr -s ' ' | cut -d' ' -f2 | paste -sd' ' -".into(),
        format!("(df -Pk {dir} 2>/dev/null || df -Pk /) | tail -1"),
        "cut -d' ' -f1-3 /proc/loadavg".into(),
        "cut -d' ' -f1 /proc/uptime".into(),
        "nproc 2>/dev/null || grep -c ^processor /proc/cpuinfo".into(),
    ];
    let out = m.run_with(&script.join("; "), Options { limit: Some(Duration::from_secs(15)), ..Options::default() }).await?;
    if out.code != 0 {
        let why = out.stderr.trim();
        bail!(if why.is_empty() { "Could not read server statistics".to_owned() } else { why.to_owned() });
    }
    let (s, last) = Snapshot::read(&out.stdout, before);
    LAST.lock().expect("nothing panics while it is held").insert(m.row.id.clone(), last);
    Ok(s)
}

/* Containers */

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Use {
    /// In percent of one core.
    pub cpu: f64,
    pub memory: u64,
    pub memory_limit: u64,
    pub rx: u64,
    pub tx: u64,
}

impl Use {
    pub fn of(s: &ContainerStatsResponse) -> Self {
        let cpu = |c: &Option<bollard::models::ContainerCpuStats>| {
            let c = c.as_ref();
            (c.and_then(|c| c.cpu_usage.as_ref()?.total_usage).unwrap_or(0), c.and_then(|c| c.system_cpu_usage).unwrap_or(0))
        };
        let ((now, system), (before, system_before)) = (cpu(&s.cpu_stats), cpu(&s.precpu_stats));
        let cores = s.cpu_stats.as_ref().and_then(|c| c.online_cpus).unwrap_or(1);
        let (own, all) = (now.saturating_sub(before), system.saturating_sub(system_before));
        let memory = s.memory_stats.as_ref();
        // Files that Docker counts but the system can let go at any time are not in use.
        let cache = memory.and_then(|m| m.stats.as_ref()).and_then(|s| s.get("inactive_file").or_else(|| s.get("cache"))).copied().unwrap_or(0);
        let net = |f: fn(&bollard::models::ContainerNetworkStats) -> Option<u64>| s.networks.iter().flat_map(HashMap::values).filter_map(f).sum();
        Self {
            cpu: if all > 0 { own as f64 / all as f64 * f64::from(cores) * 100.0 } else { 0.0 },
            memory: memory.and_then(|m| m.usage).unwrap_or(0).saturating_sub(cache),
            memory_limit: memory.and_then(|m| m.limit).unwrap_or(0),
            rx: net(|n| n.rx_bytes),
            tx: net(|n| n.tx_bytes),
        }
    }

    pub async fn now(d: &bollard::Docker, id: &str) -> Option<Self> {
        let stats = d.stats(id, Some(StatsOptionsBuilder::default().stream(false).build())).next().await?.ok()?;
        Some(Self::of(&stats))
    }
}

fn bytes(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// One look at a server and the services on it.
async fn look(app: &App, m: &Machine) -> anyhow::Result<()> {
    let filters = HashMap::from([("label", vec![format!("{}=true", label::MANAGED)])]);
    let all = m.docker.list_containers(Some(ListContainersOptionsBuilder::default().filters(&filters).build())).await?;
    let own = all.into_iter().filter_map(|c| Some((c.labels?.get(label::SERVICE)?.clone(), c.id?)));
    // One that went away meanwhile counts for nothing.
    let used = futures_util::future::join_all(own.map(async |(service, id)| Some((service, Use::now(&m.docker, &id).await?)))).await;
    let mut services: HashMap<String, Use> = HashMap::new();
    for (id, u) in used.into_iter().flatten() {
        let sum = services.entry(id).or_default();
        sum.cpu += u.cpu;
        sum.memory += u.memory;
        sum.memory_limit = sum.memory_limit.max(u.memory_limit);
        sum.rx += u.rx;
        sum.tx += u.tx;
    }
    let scopes = scopes(&app.db, &m.row.id, &services.keys().cloned().collect::<Vec<_>>()).await?;
    let s = snapshot(app, m).await?;
    let mut rows = vec![Row {
        scope: server_scope(&m.row.id),
        cpu: (s.cpu * 100.0).round() as i32,
        memory: bytes(s.memory.0),
        memory_limit: bytes(s.memory.1),
        disk: Some((bytes(s.disk.0), bytes(s.disk.1))),
        ..Row::default()
    }];
    rows.extend(services.into_iter().filter_map(|(id, u)| {
        Some(Row {
            scope: scopes.get(&id)?.clone(),
            cpu: (u.cpu * 100.0).round() as i32,
            memory: bytes(u.memory),
            memory_limit: bytes(u.memory_limit),
            net: Some((bytes(u.rx), bytes(u.tx))),
            ..Row::default()
        })
    }));
    Ok(save(&mut *app.db.acquire().await?, &rows).await?)
}

/// Every 30 seconds. An agent sends its server's numbers itself; when it has not for a while, since the server cannot
/// reach the dashboard, they are collected. Each server on its own: a slow one holds up no other.
pub async fn collect(app: &App) -> anyhow::Result<()> {
    static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    #[derive(FromRow)]
    struct Server {
        id: String,
        name: String,
        is_local: bool,
        agent: Option<Value>,
    }
    let servers: Vec<Server> = sqlx::query_as("select id, name, is_local, agent from server where metrics_enabled and (is_local or status = 'ready')").fetch_all(&app.db).await?;
    let due = servers.into_iter().filter(|s| !s.agent.as_ref().is_some_and(agent::is_fresh));
    let each = due.map(async |s| {
        if !BUSY.lock().expect("nothing panics while it is held").insert(s.id.clone()) {
            return None;
        }
        let asked = async {
            let m = app.machine(&s.id).await?;
            let has_agent = s.agent.as_ref().is_some_and(|a| a["image"].as_str().is_some_and(|i| !i.is_empty()) && a["error"].as_str().is_none_or(str::is_empty));
            if !s.is_local && has_agent { agent::drain(app, &m).await } else { look(app, &m).await }
        };
        let done = timeout(WAIT, asked).await.context("no answer within 20 seconds").and_then(|r| r);
        BUSY.lock().expect("nothing panics while it is held").remove(&s.id);
        done.err().map(|e| format!("{}: {e:#}", s.name))
    });
    let failed: Vec<String> = futures_util::future::join_all(each).await.into_iter().flatten().collect();
    if failed.is_empty() { Ok(()) } else { bail!(failed.join("; ")) }
}

/* Keeping them */

/// Averages of five minutes between two moments. To do it again changes nothing. The last, which still fills up, is
/// left for later.
pub async fn add_up(app: &App, from: DateTime<Utc>, to: DateTime<Utc>) -> sqlx::Result<()> {
    sqlx::query(
        "insert into metric_rollup (scope, bucket, cpu, memory, memory_limit, net_rx, net_tx, disk, disk_total)
         select scope, date_bin('5 minutes', created_at, timestamptz '2000-01-01') as bucket, round(avg(cpu))::int, round(avg(memory))::bigint, max(memory_limit), max(net_rx), max(net_tx),
           round(avg(disk))::bigint, max(disk_total)
         from metric where created_at >= date_bin('5 minutes', $1, timestamptz '2000-01-01') and created_at < date_bin('5 minutes', $2, timestamptz '2000-01-01') group by 1, 2
         on conflict (scope, bucket) do update set cpu = excluded.cpu, memory = excluded.memory, memory_limit = excluded.memory_limit, net_rx = excluded.net_rx, net_tx = excluded.net_tx,
           disk = excluded.disk, disk_total = excluded.disk_total",
    )
    .bind(from)
    .bind(to)
    .execute(&app.db)
    .await
    .map(drop)
}

/// The last half hour: also samples that came a little late.
pub async fn add_up_recent(app: &App) -> sqlx::Result<()> {
    add_up(app, Utc::now() - TimeDelta::minutes(30), Utc::now()).await
}

/// Each server keeps its own history, with that of the services on it. What belongs to none any more goes with the
/// longest.
pub async fn prune(app: &App) -> sqlx::Result<()> {
    let servers: Vec<(String, i32)> = sqlx::query_as("select id, metrics_retention_hours from server").fetch_all(&app.db).await?;
    let longest = servers.iter().map(|(_, h)| i64::from(*h)).max().unwrap_or(0).max(48);
    let before = |hours: i64| Utc::now() - TimeDelta::hours(hours.max(1));
    for (table, time, most) in [("metric", "created_at", RAW_HOURS), ("metric_rollup", "bucket", i64::MAX)] {
        for (id, hours) in &servers {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "delete from {table} where {time} < $1 and (scope = $2 or scope in (select id from service where server_id = $3) or right(scope, length($3) + 1) = '@' || $3)"
            )))
            .bind(before(i64::from(*hours).min(most)))
            .bind(server_scope(id))
            .bind(id)
            .execute(&app.db)
            .await?;
        }
        sqlx::query(sqlx::AssertSqlSafe(format!("delete from {table} where {time} < $1"))).bind(before(longest.min(most))).execute(&app.db).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server() {
        let text = "cpu  100 0 100 700 100 0 0 0\ncpu  150 0 150 1050 150 0 0 0\n8000 2000\n/dev/sda1 1000 400 600 40% /\n0.50 0.25 0.10\n12345.67\n4\n";
        let (s, last) = Snapshot::read(text, None);
        assert!((s.cpu - 20.0).abs() < 1e-9);
        assert_eq!((s.cores, s.memory, s.disk), (4, (6000 * 1024, 8000 * 1024), (400 * 1024, 1000 * 1024)));
        assert_eq!((s.load, s.uptime, last), (vec![0.5, 0.25, 0.1], 12345.67, Times { idle: 1200, total: 1500 }));
        let (s, _) = Snapshot::read("cpu  200 0 200 1050 150 0 0 0\n\n8000 2000\n", Some(last));
        assert_eq!((s.cpu, s.disk), (100.0, (0, 0)));
    }

    #[test]
    fn a_container() {
        let s: ContainerStatsResponse = serde_json::from_value(json!({
            "cpu_stats": { "cpu_usage": { "total_usage": 300 }, "system_cpu_usage": 2000, "online_cpus": 2 }, "precpu_stats": { "cpu_usage": { "total_usage": 100 }, "system_cpu_usage": 1000 },
            "memory_stats": { "usage": 500, "limit": 1000, "stats": { "inactive_file": 100 } }, "networks": { "a": { "rx_bytes": 1, "tx_bytes": 2 }, "b": { "rx_bytes": 3, "tx_bytes": 4 } }
        }))
        .unwrap();
        assert_eq!(Use::of(&s), Use { cpu: 40.0, memory: 400, memory_limit: 1000, rx: 4, tx: 6 });
        assert_eq!(Use::of(&ContainerStatsResponse::default()), Use::default());
    }
}
