//! Whether services answer, containers run and servers have room.

pub mod agent;
pub mod containers;
pub mod incidents;
pub mod log_drains;
pub mod metrics;
pub mod metrics_export;
pub mod request_log;
pub mod resources;

use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::FromRow;

use crate::{
    App, Shared,
    access::gate,
    common::{ids::new_id, net},
    dashboard::Service,
    docker::{self, label},
    monitoring::incidents::Recovered,
    variables::vars::{self, Domain},
    worker::queue::{Job, enqueue},
};

/// What is read of a page when it has to hold a word.
const MOST_BODY: usize = 512 * 1024;
const AT_ONCE: usize = 8;

#[derive(Debug, Clone, FromRow)]
pub struct Monitor {
    pub id: String,
    pub service_id: String,
    pub enabled: bool,
    pub kind: String,
    pub url: Option<String>,
    pub path: String,
    pub expected_status: String,
    pub keyword: Option<String>,
    pub interval_seconds: i32,
    pub timeout_ms: i32,
    pub failure_threshold: i32,
    pub status: String,
    pub consecutive_failures: i32,
    pub last_checked_at: Option<DateTime<Utc>>,
}

const COLUMNS: &str = "m.id, m.service_id, m.enabled, m.kind, m.url, m.path, m.expected_status, m.keyword, m.interval_seconds, m.timeout_ms, m.failure_threshold, m.status, m.consecutive_failures, m.last_checked_at";

impl Monitor {
    pub async fn of(app: &App, service_id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("select {COLUMNS} from monitor m where m.service_id = $1 limit 1"))).bind(service_id).fetch_optional(&app.db).await
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Checked {
    pub ok: bool,
    pub latency_ms: Option<i32>,
    pub status_code: Option<i32>,
    pub error: Option<String>,
    /// There is nothing to check yet: it has no domain. That is no failure.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
}

impl Checked {
    fn failed(error: impl Into<String>) -> Self {
        Self { error: Some(error.into().chars().take(300).collect()), ..Self::default() }
    }
}

/// Whether a code is one of "200-399", "200,204" or "2xx,301". None: the text cannot be read.
pub fn accepts(spec: &str) -> Option<impl Fn(u16) -> bool + use<>> {
    let mut ranges: Vec<(u16, u16)> = Vec::new();
    for part in spec.split(',').map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()) {
        let code = |t: &str| (t.len() == 3 && t.bytes().all(|b| b.is_ascii_digit())).then(|| t.parse::<u16>().ok()).flatten();
        ranges.push(match (part.strip_suffix("xx"), part.split_once('-')) {
            (Some(first @ ("1" | "2" | "3" | "4" | "5")), _) => {
                let base = first.parse::<u16>().ok()? * 100;
                (base, base + 99)
            }
            (_, Some((low, high))) => (code(low)?, code(high)?),
            _ => (code(&part)?, code(&part)?),
        });
    }
    if ranges.is_empty() || ranges.iter().any(|(low, high)| low > high) {
        return None;
    }
    Some(move |code| ranges.iter().any(|(low, high)| (*low..=*high).contains(&code)))
}

/* Checking */

/// The address it checks: its own, or the service's first domain with the path.
async fn address(app: &App, m: &Monitor) -> sqlx::Result<Option<String>> {
    if let Some(url) = m.url.as_ref().filter(|u| !u.is_empty()) {
        return Ok(Some(url.clone()));
    }
    let all: Vec<Domain> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("select {} from domain d where d.service_id = $1", Domain::COLUMNS))).bind(&m.service_id).fetch_all(&app.db).await?;
    let slash = if m.path.starts_with('/') { "" } else { "/" };
    Ok(vars::primary(&all).map(|d| format!("{}://{}{slash}{}", if d.is_secure() { "https" } else { "http" }, d.hostname, m.path)))
}

fn ms(since: Instant) -> Option<i32> {
    i32::try_from(since.elapsed().as_millis()).ok()
}

async fn over_http(app: &App, m: &Monitor) -> sqlx::Result<Checked> {
    let Some(url) = address(app, m).await? else {
        return Ok(Checked { waiting: true, ..Checked::failed("Waiting for a domain: add one, or set a URL to check.") });
    };
    let mut headers = HeaderMap::new();
    // Its own domain: past its login wall, since this is about the app.
    if m.url.as_ref().is_none_or(String::is_empty)
        && let Ok(key) = HeaderValue::from_str(&gate::key(app, &m.service_id))
    {
        headers.insert(HeaderName::from_static(gate::KEY_HEADER), key);
    }
    let started = Instant::now();
    let asked = async {
        let res = net::get(&url, headers, 5, Duration::from_millis(u64::try_from(m.timeout_ms).unwrap_or(10_000))).await?;
        let (code, mut latency) = (res.status().as_u16(), ms(started));
        let fine = accepts(&m.expected_status).is_none_or(|ok| ok(code));
        let mut error = (!fine).then(|| format!("HTTP {code}"));
        if let Some(word) = m.keyword.as_ref().filter(|w| fine && !w.is_empty()) {
            let body = page(res).await?;
            latency = ms(started);
            if !String::from_utf8_lossy(&body).contains(word.as_str()) {
                error = Some(format!("The response does not contain \"{word}\""));
            }
        }
        anyhow::Ok(Checked { ok: error.is_none(), latency_ms: latency, status_code: Some(code.into()), error, waiting: false })
    };
    Ok(asked.await.unwrap_or_else(|e| Checked::failed(format!("{e:#}"))))
}

/// The start of a page: more is not read.
async fn page(mut res: reqwest::Response) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(part) = res.chunk().await.map_err(|e| anyhow::anyhow!(net::reason(&e)))? {
        out.extend_from_slice(&part);
        if out.len() > MOST_BODY {
            break;
        }
    }
    Ok(out)
}

/// Every container of what is deployed runs, and none is unhealthy.
async fn of_containers(app: &App, s: &Service) -> Checked {
    let started = Instant::now();
    let asked = async {
        let m = app.machine(&s.server_id).await?;
        let mut all = docker::of_service(&m.docker, &s.id, true).await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))?;
        all.retain(|c| {
            let of = |key: &str| c.labels.as_ref().and_then(|l| l.get(key)).map(String::as_str);
            match s.r#type.as_str() {
                "app" => of(label::DEPLOYMENT) == s.current_deployment_id.as_deref(),
                // Read replicas are not the database: one that stopped is shown in their own list.
                "database" => of(label::KIND).is_none_or(|k| !k.starts_with("replica-")),
                _ => true,
            }
        });
        if all.is_empty() {
            return anyhow::Ok(Checked::failed("No containers"));
        }
        for c in &all {
            let (state, status) = (c.state.map(|s| s.to_string()).unwrap_or_default(), c.status.as_deref().unwrap_or_default());
            let sick = status.contains("(unhealthy)");
            if state != "running" || sick {
                let name = c.names.as_ref().and_then(|n| n.first()).map_or("A container", |n| n.trim_start_matches('/'));
                return Ok(Checked { latency_ms: ms(started), ..Checked::failed(format!("{name} is {}", if sick { "unhealthy" } else { &state })) });
            }
        }
        Ok(Checked { ok: true, latency_ms: ms(started), ..Checked::default() })
    };
    asked.await.unwrap_or_else(|e| Checked::failed(format!("{e:#}")))
}

pub async fn check(app: &App, m: &Monitor, s: &Service) -> sqlx::Result<Checked> {
    if m.kind == "container" { Ok(of_containers(app, s).await) } else { over_http(app, m).await }
}

/* What a check means */

#[derive(Debug, PartialEq)]
enum Turn {
    Down,
    Recovered,
}

/// A service is down after so many failures in a row, so one slow answer wakes nobody, and up at the first success.
fn next(status: &str, failures: i32, ok: bool, limit: i32) -> (&str, i32, Option<Turn>) {
    if ok {
        return ("up", 0, (status == "down").then_some(Turn::Recovered));
    }
    let failures = failures + 1;
    if failures >= limit.max(1) {
        return ("down", failures, (status != "down").then_some(Turn::Down));
    }
    (if status == "paused" { "pending" } else { status }, failures, None)
}

async fn tell_pages(app: &App, service_id: &str, incident_id: &str) -> sqlx::Result<()> {
    // In the background: what a status page tells others can take long.
    enqueue(&app.db, Job { kind: "status.outage", payload: json!({ "serviceId": service_id, "incidentId": incident_id }), ..Job::default() }).await.map(drop)
}

/// Keeps a check, and opens or closes the incident.
pub async fn record(app: &App, m: &Monitor, s: &Service, c: &Checked) -> sqlx::Result<()> {
    if c.waiting {
        // Not down, and the history stays clean.
        let set = "update monitor set status = 'pending', consecutive_failures = 0, last_checked_at = now(), last_error = $2, updated_at = now() where id = $1";
        return sqlx::query(set).bind(&m.id).bind(&c.error).execute(&app.db).await.map(drop);
    }
    sqlx::query("insert into monitor_check (id, monitor_id, ok, latency_ms, status_code, error) values ($1, $2, $3, $4, $5, $6)")
        .bind(new_id())
        .bind(&m.id)
        .bind(c.ok)
        .bind(c.latency_ms)
        .bind(c.status_code)
        .bind(&c.error)
        .execute(&app.db)
        .await?;
    sqlx::query(
        "insert into monitor_daily (monitor_id, day, checks, failures, latency_sum, latency_count) values ($1, to_char(now() at time zone 'UTC', 'YYYY-MM-DD'), 1, $2, $3, $4)
         on conflict (monitor_id, day) do update set checks = monitor_daily.checks + 1, failures = monitor_daily.failures + excluded.failures,
           latency_sum = monitor_daily.latency_sum + excluded.latency_sum, latency_count = monitor_daily.latency_count + excluded.latency_count",
    )
    .bind(&m.id)
    .bind(i32::from(!c.ok))
    .bind(i64::from(c.latency_ms.unwrap_or(0)))
    .bind(i32::from(c.latency_ms.is_some()))
    .execute(&app.db)
    .await?;
    let (status, failures, turn) = next(&m.status, m.consecutive_failures, c.ok, m.failure_threshold);
    sqlx::query("update monitor set status = $2, consecutive_failures = $3, last_checked_at = now(), last_latency_ms = $4, last_error = $5, updated_at = now() where id = $1")
        .bind(&m.id)
        .bind(status)
        .bind(failures)
        .bind(c.latency_ms)
        .bind(&c.error)
        .execute(&app.db)
        .await?;
    let (key, url) = (format!("down:{}", s.id), Some(s.href()));
    let incident = match turn {
        None => None,
        Some(Turn::Down) => {
            let new = incidents::New {
                organization_id: &s.organization_id,
                key: &key,
                kind: "down",
                event: "service.down",
                severity: "critical",
                title: format!("{} is down", s.name),
                detail: Some(format!("{} ({failures} checks in a row).", c.error.as_deref().unwrap_or("The check failed"))),
                url,
                service_id: Some(&s.id),
                server_id: None,
            };
            Some(incidents::open(app, new).await?)
        }
        Some(Turn::Recovered) => {
            let over = Recovered { event: "service.recovered", title: format!("{} is back up", s.name), body: "The uptime check passes again.", url };
            incidents::resolve(app, &key, Some(over)).await?
        }
    };
    match incident {
        Some(i) => tell_pages(app, &s.id, &i.id).await,
        None => Ok(()),
    }
}

/* The worker's rounds */

/// Servers whose Docker can be asked now.
pub async fn reachable(app: &App) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("select id from server where is_local or status = 'ready'").fetch_all(&app.db).await
}

/// Runs every check that is due. One of a service that was stopped on purpose is paused.
pub async fn run_due(app: &Shared) -> anyhow::Result<()> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        monitor: Monitor,
        service_status: String,
        is_preview: bool,
        in_maintenance: bool,
        server_id: String,
    }
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select {COLUMNS}, s.status as service_status, s.parent_service_id is not null as is_preview, coalesce(s.maintenance->'enabled' = 'true', false) as in_maintenance, s.server_id
         from monitor m join service s on s.id = m.service_id where m.enabled"
    )))
    .fetch_all(&app.db)
    .await?;
    let reachable = reachable(app).await?;
    let mut due = Vec::new();
    for r in rows {
        let m = r.monitor;
        // In maintenance its domains answer 503 on purpose.
        if matches!(r.service_status.as_str(), "stopped" | "idle") || r.is_preview || (m.kind == "http" && r.in_maintenance) {
            if m.status != "paused" {
                sqlx::query("update monitor set status = 'paused', consecutive_failures = 0, updated_at = now() where id = $1").bind(&m.id).execute(&app.db).await?;
                incidents::resolve(app, &format!("down:{}", m.service_id), None).await?;
            }
            continue;
        }
        // One that cannot be reached is told of by its own check.
        if m.kind == "container" && !reachable.contains(&r.server_id) {
            continue;
        }
        let wait = TimeDelta::seconds(i64::from(m.interval_seconds)) - TimeDelta::seconds(2);
        if m.last_checked_at.is_none_or(|at| Utc::now() - at >= wait) {
            due.push(m);
        }
    }
    use futures_util::StreamExt;
    futures_util::stream::iter(due)
        .for_each_concurrent(AT_ONCE, async |m| {
            let done = async {
                let Some(s) = Service::load(&app.db, &m.service_id).await? else { return Ok(()) };
                let c = check(app, &m, &s).await?;
                record(app, &m, &s, &c).await
            };
            if let Err(e) = done.await {
                tracing::error!("The uptime check {}: {e}", m.id);
            }
        })
        .await;
    Ok(())
}

/// Single checks stay two days, and what is added up 120.
pub async fn prune(app: &App) -> sqlx::Result<()> {
    sqlx::query("delete from monitor_check where created_at < now() - interval '2 days'").execute(&app.db).await?;
    sqlx::query("delete from monitor_daily where day < to_char((now() - interval '120 days') at time zone 'UTC', 'YYYY-MM-DD')").execute(&app.db).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        let ok = |spec: &str, code: u16| accepts(spec).map(|f| f(code));
        assert_eq!(
            (ok("200-399", 302), ok("200-399", 404), ok("2xx, 301", 299), ok("2XX,301", 301), ok("200,204", 201)),
            (Some(true), Some(false), Some(true), Some(true), Some(false))
        );
        assert!(["", "abc", "399-200", "20", "6xx", "200-", "200-3000", "+20", ","].iter().all(|s| accepts(s).is_none()));
    }

    #[test]
    fn states() {
        assert_eq!(next("up", 0, false, 3), ("up", 1, None));
        assert_eq!(next("up", 2, false, 3), ("down", 3, Some(Turn::Down)));
        assert_eq!(next("down", 3, false, 3), ("down", 4, None));
        assert_eq!(next("down", 4, true, 3), ("up", 0, Some(Turn::Recovered)));
        assert_eq!((next("paused", 0, false, 2), next("pending", 0, true, 0)), (("pending", 1, None), ("up", 0, None)));
    }
}
