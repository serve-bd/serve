//! Uptime checks and incidents.

use std::collections::HashMap;

use axum::{Json, extract::State};
use chrono::{DateTime, Days, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::organization::number;
use crate::{
    Shared,
    access::session::Member,
    api::{iso, iso_opt, org::by_name},
    common::error::{Answer, Result},
};

pub async fn monitoring(State(app): State<Shared>, me: Member) -> Answer {
    Ok(Json(panels(&app.db, &me, None).await?))
}

/// What the monitoring screen shows for the organization, or for one project.
pub async fn panels(db: &PgPool, me: &Member, project_id: Option<&str>) -> Result<Value> {
    let (monitors, open, recent) = tokio::try_join!(monitors(db, me, project_id), incidents(db, me, project_id, true, 50), incidents(db, me, project_id, false, 30))?;
    Ok(json!({ "monitors": monitors, "open": open, "recent": recent, "inProject": project_id.is_some() }))
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Incident {
    id: String,
    kind: String,
    severity: String,
    title: String,
    detail: Option<String>,
    #[serde(serialize_with = "iso")]
    started_at: DateTime<Utc>,
    #[serde(serialize_with = "iso_opt")]
    resolved_at: Option<DateTime<Utc>>,
    service_id: Option<String>,
    service_name: Option<String>,
    project_id: Option<String>,
    server_id: Option<String>,
    server_name: Option<String>,
}

impl Incident {
    pub fn is_resolved(&self) -> bool {
        self.resolved_at.is_some()
    }
}

const INCIDENTS: &str =
    "select i.id, i.kind, i.severity, i.title, i.detail, i.started_at, i.resolved_at, i.service_id, s.name as service_name, s.project_id, i.server_id, v.name as server_name
         from incident i left join service s on s.id = i.service_id left join server v on v.id = i.server_id";

/// Newest first. Members limited to some projects only see those projects' incidents, and the servers'.
pub async fn incidents(db: &PgPool, me: &Member, project_id: Option<&str>, open_only: bool, limit: i64) -> Result<Vec<Incident>> {
    let mut rows: Vec<Incident> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{INCIDENTS}
         where i.organization_id = $1 and ($2::text is null or s.project_id = $2) and (not $3 or i.resolved_at is null)
         order by i.started_at desc limit $4"
    )))
    .bind(&me.org.id)
    .bind(project_id)
    .bind(open_only)
    .bind(limit)
    .fetch_all(db)
    .await?;
    rows.retain(|i| i.project_id.as_ref().is_none_or(|p| me.can_access_project(p)));
    Ok(rows)
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Monitor {
    #[serde(skip)]
    id: String,
    service_id: String,
    service_name: String,
    project_id: String,
    project_name: String,
    environment_name: String,
    kind: String,
    status: String,
    enabled: bool,
    last_latency_ms: Option<i32>,
    #[serde(serialize_with = "iso_opt")]
    last_checked_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    #[sqlx(skip)]
    bars: Vec<Value>,
}

/// The checks of the services a member reaches: those that are down first, then by name.
/// The uptime card of a service: its monitor, 90 days, today's response times and the newest incidents.
pub async fn summary(db: &PgPool, service_id: &str) -> Result<Value> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Saved {
        #[serde(skip)]
        id: String,
        enabled: bool,
        kind: String,
        status: String,
        url: Option<String>,
        path: Option<String>,
        expected_status: Option<String>,
        keyword: Option<String>,
        interval_seconds: i32,
        timeout_ms: i32,
        failure_threshold: i32,
        #[serde(serialize_with = "iso_opt")]
        last_checked_at: Option<DateTime<Utc>>,
        last_latency_ms: Option<i32>,
        last_error: Option<String>,
    }
    let (monitor, incidents) = tokio::try_join!(
        sqlx::query_as::<_, Saved>(
            "select id, enabled, kind, status, url, path, expected_status, keyword, interval_seconds, timeout_ms, failure_threshold, last_checked_at, last_latency_ms, last_error
             from monitor where service_id = $1",
        )
        .bind(service_id)
        .fetch_optional(db),
        sqlx::query_as::<_, Incident>(sqlx::AssertSqlSafe(format!("{INCIDENTS} where i.service_id = $1 order by i.started_at desc limit 5"))).bind(service_id).fetch_all(db),
    )?;
    let now = Utc::now();
    let Some(monitor) = monitor else {
        let bars = daily_bars(&HashMap::new(), 90, now);
        return Ok(json!({ "monitor": null, "bars": bars, "uptime": { "day": null, "month": null, "quarter": null }, "latency": [], "incidents": incidents }));
    };
    let (days, checks) = tokio::try_join!(
        sqlx::query_as::<_, (String, i32, i32)>("select day::text, checks, failures from monitor_daily where monitor_id = $1").bind(&monitor.id).fetch_all(db),
        sqlx::query_as::<_, (bool, Option<i32>, DateTime<Utc>)>("select ok, latency_ms, created_at from monitor_check where monitor_id = $1 and created_at >= $2")
            .bind(&monitor.id)
            .bind(now - Days::new(1))
            .fetch_all(db),
    )?;
    let bars = daily_bars(&days.iter().map(|(day, checks, failures)| (day.as_str(), (*checks, *failures))).collect(), 90, now);
    // The average of every half hour.
    const BUCKET: i64 = 30 * 60_000;
    let (end, start) = (now.timestamp_millis(), (now.timestamp_millis() - 86_400_000) / BUCKET);
    let latency: Vec<Value> = (start..=end / BUCKET)
        .map(|bucket| {
            let (n, sum) =
                checks.iter().filter(|(.., at)| at.timestamp_millis() / BUCKET == bucket).filter_map(|(_, ms, _)| *ms).fold((0, 0.0), |(n, sum), ms| (n + 1, sum + f64::from(ms)));
            json!({ "t": bucket * BUCKET, "v": (n > 0).then(|| number(sum / f64::from(n))) })
        })
        .collect();
    let percent = |failures: i64, checks: i64| (checks > 0).then(|| number((checks - failures) as f64 / checks as f64 * 100.0));
    let uptime = |bars: &[Value]| {
        let sum = |key: &str| bars.iter().filter_map(|b| b[key].as_i64()).sum::<i64>();
        percent(sum("failures"), sum("checks"))
    };
    let day = percent(checks.iter().filter(|(ok, ..)| !ok).count() as i64, checks.len() as i64);
    Ok(json!({
        "monitor": monitor,
        "uptime": { "day": day, "month": uptime(&bars[60..]), "quarter": uptime(&bars) },
        "bars": bars,
        "latency": latency,
        "incidents": incidents,
    }))
}

pub async fn monitors(db: &PgPool, me: &Member, project_id: Option<&str>) -> Result<Vec<Monitor>> {
    #[derive(FromRow)]
    struct Day {
        monitor_id: String,
        day: String,
        checks: i32,
        failures: i32,
    }
    let mut monitors: Vec<Monitor> = sqlx::query_as(
        "select m.id, s.id as service_id, s.name as service_name, p.id as project_id, p.name as project_name, e.name as environment_name, m.kind, m.status, m.enabled,
           m.last_latency_ms, m.last_checked_at, m.last_error
         from monitor m join service s on s.id = m.service_id join project p on p.id = s.project_id join environment e on e.id = s.environment_id
         where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) and ($3::text is null or p.id = $3)",
    )
    .bind(&me.org.id)
    .bind(&me.project_ids)
    .bind(project_id)
    .fetch_all(db)
    .await?;
    let ids: Vec<&str> = monitors.iter().map(|m| m.id.as_str()).collect();
    let days: Vec<Day> = sqlx::query_as("select monitor_id, day::text as day, checks, failures from monitor_daily where monitor_id = any($1) and day::text >= $2")
        .bind(&ids)
        .bind(day_key(Utc::now(), 30))
        .fetch_all(db)
        .await?;
    let now = Utc::now();
    for m in &mut monitors {
        let of_day: HashMap<&str, (i32, i32)> = days.iter().filter(|d| d.monitor_id == m.id).map(|d| (d.day.as_str(), (d.checks, d.failures))).collect();
        m.bars = daily_bars(&of_day, 30, now);
    }
    monitors.sort_by(|a, b| (b.status == "down").cmp(&(a.status == "down")).then_with(|| by_name(&a.service_name, &b.service_name)));
    Ok(monitors)
}

fn day_key(now: DateTime<Utc>, days_ago: u64) -> String {
    (now.date_naive() - Days::new(days_ago)).to_string()
}

/// One bar per UTC day, oldest first; a day without checks has no uptime.
fn daily_bars(of_day: &HashMap<&str, (i32, i32)>, days: u64, now: DateTime<Utc>) -> Vec<Value> {
    (0..days)
        .rev()
        .map(|ago| {
            let day = day_key(now, ago);
            let (checks, failures) = of_day.get(day.as_str()).copied().unwrap_or((0, 0));
            let uptime = (checks > 0).then(|| number(f64::from(checks - failures) / f64::from(checks) * 100.0));
            json!({ "day": day, "checks": checks, "failures": failures, "uptime": uptime })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_end_today_and_keep_gaps() {
        let now: DateTime<Utc> = "2027-03-01T00:30:00Z".parse().unwrap();
        let bars = daily_bars(&HashMap::from([("2027-02-28", (4, 1))]), 3, now);
        assert_eq!(bars[0], json!({ "day": "2027-02-27", "checks": 0, "failures": 0, "uptime": null }));
        assert_eq!(bars[1], json!({ "day": "2027-02-28", "checks": 4, "failures": 1, "uptime": 75 }));
        assert_eq!(bars[2]["day"], "2027-03-01");
    }
}
