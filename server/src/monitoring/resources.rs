//! A server that runs out of disk, memory or CPU.

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, types::Json};

use crate::{
    App,
    common::settings,
    monitoring::incidents::{self, Recovered},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Alerts {
    pub enabled: bool,
    pub disk_warn: i64,
    pub disk_critical: i64,
    pub memory: i64,
    pub cpu: i64,
    pub cpu_minutes: i64,
}

impl Default for Alerts {
    fn default() -> Self {
        Self { enabled: true, disk_warn: 85, disk_critical: 95, memory: 90, cpu: 90, cpu_minutes: 10 }
    }
}

/// It begins at the limit and ends five points below it: a value near the line does not come and go.
fn is_over(value: f64, limit: f64, was: bool) -> bool {
    value >= if was { limit - 5.0 } else { limit }
}

#[derive(Debug, Clone, FromRow)]
struct Sample {
    cpu: i32,
    memory: i64,
    memory_limit: Option<i64>,
    disk: Option<i64>,
    disk_total: Option<i64>,
    created_at: DateTime<Utc>,
}

fn percent(part: i64, of: Option<i64>) -> Option<f64> {
    of.filter(|t| *t > 0).map(|t| part as f64 / t as f64 * 100.0)
}

/// The newest disk and memory, and the CPU when it stayed high for the whole time.
fn values(samples: &[Sample], minutes: i64, now: DateTime<Utc>) -> [Option<f64>; 3] {
    let Some(last) = samples.first() else { return [None; 3] };
    let recent: Vec<f64> = samples.iter().filter(|s| now - s.created_at <= TimeDelta::minutes(minutes)).map(|s| f64::from(s.cpu) / 100.0).collect();
    let cpu = (recent.len() >= 2).then(|| recent.into_iter().fold(f64::INFINITY, f64::min));
    [percent(last.disk.unwrap_or(0), last.disk_total), percent(last.memory, last.memory_limit), cpu]
}

pub async fn check(app: &App) -> anyhow::Result<()> {
    #[derive(FromRow)]
    struct Server {
        id: String,
        name: String,
        is_local: bool,
        metrics_enabled: bool,
        owner_organization_id: Option<String>,
        alerts: Option<Json<Value>>,
    }
    let root = settings::root_organization(&app.db).await?;
    let servers: Vec<Server> = sqlx::query_as(
        "select s.id, s.name, s.is_local, s.metrics_enabled, s.owner_organization_id, a.config as alerts from server s left join server_alerts a on a.server_id = s.id",
    )
    .fetch_all(&app.db)
    .await?;
    for s in servers {
        // An organization's own server is its matter; the instance's are Root's.
        let Some(organization) = s.owner_organization_id.as_ref().or(root.as_ref()) else { continue };
        let alerts: Alerts = s.alerts.and_then(|a| serde_json::from_value(a.0).ok()).unwrap_or_default();
        let key = |what: &str| format!("resource:{}:{what}", s.id);
        // Without numbers nothing can be said, and an old alert would never end.
        if !alerts.enabled || !s.metrics_enabled {
            for what in ["disk", "memory", "cpu"] {
                incidents::resolve(app, &key(what), None).await?;
            }
            continue;
        }
        let since = Utc::now() - TimeDelta::minutes(alerts.cpu_minutes.max(3)) - TimeDelta::seconds(30);
        let samples: Vec<Sample> =
            sqlx::query_as("select cpu, memory, memory_limit, disk, disk_total, created_at from metric where scope = $1 and created_at >= $2 order by created_at desc")
                .bind(crate::monitoring::metrics::server_scope(&s.id))
                .bind(since)
                .fetch_all(&app.db)
                .await?;
        let place = if s.is_local { "this server" } else { &s.name };
        let url = Some(format!("/servers/{}", s.id));
        let all = [("disk", "Disk", alerts.disk_warn), ("memory", "Memory", alerts.memory), ("cpu", "CPU", alerts.cpu)];
        for ((what, label, limit), value) in all.into_iter().zip(values(&samples, alerts.cpu_minutes, Utc::now())) {
            let Some(value) = value else { continue };
            let (key, was) = (key(what), incidents::open_for(app, &key(what)).await?.is_some());
            if is_over(value, limit as f64, was) {
                let worst = if what == "disk" { alerts.disk_critical } else { (limit + 5).min(99) };
                let detail = match what {
                    "disk" => "Remove unused images and volumes (Server → Docker cleanup) or grow the disk.".into(),
                    "memory" => "Containers may be killed when memory runs out. Set memory limits or add memory.".into(),
                    _ => format!("CPU stayed above {limit}% for {} minutes.", alerts.cpu_minutes),
                };
                let new = incidents::New {
                    organization_id: organization,
                    key: &key,
                    kind: "resource",
                    event: "server.resource",
                    severity: if value >= worst as f64 { "critical" } else { "warning" },
                    title: format!("{label} at {}% on {place}", value.round()),
                    detail: Some(detail),
                    url: url.clone(),
                    service_id: None,
                    server_id: Some(&s.id),
                };
                incidents::open(app, new).await?;
            } else if was {
                let over =
                    Recovered { event: "server.resource", title: format!("{label} back to normal on {place}"), body: &format!("Now at {}%.", value.round()), url: url.clone() };
                incidents::resolve(app, &key, Some(over)).await?;
            }
        }
    }
    Ok(())
}

/// What the page of a server saves.
pub async fn save(app: &App, server_id: &str, a: &Alerts) -> sqlx::Result<()> {
    sqlx::query("insert into server_alerts (server_id, config) values ($1, $2) on conflict (server_id) do update set config = excluded.config, updated_at = now()")
        .bind(server_id)
        .bind(json!(a))
        .execute(&app.db)
        .await
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        let now = Utc::now();
        let s = |minutes: i64, cpu: i32| Sample { cpu, memory: 50, memory_limit: Some(100), disk: Some(9), disk_total: Some(10), created_at: now - TimeDelta::minutes(minutes) };
        assert_eq!(values(&[s(0, 9500), s(5, 9100), s(12, 10)], 10, now), [Some(90.0), Some(50.0), Some(91.0)]);
        assert_eq!(values(&[s(0, 9500)], 10, now)[2], None);
        assert!(is_over(85.0, 85.0, false) && !is_over(84.0, 85.0, false) && is_over(80.0, 85.0, true) && !is_over(79.9, 85.0, true));
    }
}
