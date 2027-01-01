//! Uptime checks, alerts of servers and the log of requests.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Result, sized, told, whole};
use crate::{
    access::{permissions::Permission, session::Member},
    common::{activity::Entry, ids::new_id},
    dashboard::{Service, request_log_config},
    monitoring::{
        self, Monitor, accepts, incidents,
        resources::{self, Alerts},
    },
    servers,
};

const INTERVALS: [i64; 5] = [30, 60, 120, 300, 600];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    enabled: bool,
    kind: String,
    url: Option<String>,
    path: Option<String>,
    expected_status: String,
    keyword: Option<String>,
    interval_seconds: i64,
    timeout_ms: i64,
    failure_threshold: i64,
}

async fn service(call: &Call, permission: Permission) -> Result<(Member, Service)> {
    let me = call.member_who_can(permission).await?;
    let s = Service::find(call.db(), &me, &call.text(0)?).await?;
    Ok((me, s))
}

pub async fn save(call: &Call) -> Done {
    let (me, s) = service(call, Permission::ServicesManage).await?;
    let i: Input = call.arg(1)?;
    if !matches!(i.kind.as_str(), "http" | "container") {
        return Err(told("kind: Choose what to check"));
    }
    let url = sized(i.url.as_deref().unwrap_or_default(), "url", 0, 2000, "")?;
    let lower = url.to_lowercase();
    let rest = lower.strip_prefix("https://").or(lower.strip_prefix("http://"));
    if !url.is_empty() && rest.is_none_or(|r| r.is_empty() || r.contains(char::is_whitespace)) {
        return Err(told("url: Use a full http:// or https:// URL"));
    }
    let path = sized(i.path.as_deref().unwrap_or("/"), "path", 0, 500, "")?;
    if !path.starts_with('/') || path.contains(char::is_whitespace) {
        return Err(told("path: Start the path with /"));
    }
    let expected = sized(&i.expected_status, "expectedStatus", 0, 60, "")?;
    if accepts(&expected).is_none() {
        return Err(told("expectedStatus: Use codes and ranges like 200-399 or 200,204 or 2xx"));
    }
    let keyword = Some(sized(i.keyword.as_deref().unwrap_or_default(), "keyword", 0, 200, "")?).filter(|k| !k.is_empty());
    if !INTERVALS.contains(&i.interval_seconds) {
        return Err(told("intervalSeconds: Pick an interval from the list"));
    }
    let timeout = whole(i.timeout_ms, "timeoutMs", 1000, 30_000)?;
    let failures = whole(i.failure_threshold, "failureThreshold", 1, 10)?;
    let before = Monitor::of(&call.app, &s.id).await?;
    // A new status begins, and the history stays. One that is down stays so until a check passes: then its incident ends
    // as it always does.
    let status = match (&before, i.enabled) {
        (_, false) => "paused",
        (Some(m), true) if m.status == "down" => "down",
        _ => "pending",
    };
    let sql = if before.is_some() {
        "update monitor set enabled = $3, kind = $4, url = $5, path = $6, expected_status = $7, keyword = $8, interval_seconds = $9, timeout_ms = $10, failure_threshold = $11, status = $12,
           consecutive_failures = 0, last_checked_at = null, updated_at = now() where id = $1 and service_id = $2"
    } else {
        "insert into monitor (id, service_id, enabled, kind, url, path, expected_status, keyword, interval_seconds, timeout_ms, failure_threshold, status)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)"
    };
    sqlx::query(sql)
        .bind(before.as_ref().map_or_else(new_id, |m| m.id.clone()))
        .bind(&s.id)
        .bind(i.enabled)
        .bind(&i.kind)
        .bind(Some(url).filter(|u| !u.is_empty()))
        .bind(path)
        .bind(expected)
        .bind(keyword)
        .bind(i.interval_seconds as i32)
        .bind(timeout as i32)
        .bind(failures as i32)
        .bind(status)
        .execute(call.db())
        .await?;
    // A paused check is no outage, like a service that was stopped on purpose.
    if before.is_some() && !i.enabled {
        incidents::resolve(&call.app, &format!("down:{}", s.id), None).await?;
    }
    call.log_on(&me, &s, "monitor.update", format!("{} the uptime check of {}", if i.enabled { "Updated" } else { "Paused" }, s.name)).await;
    Ok(Value::Null)
}

/// Runs the check now.
pub async fn check(call: &Call) -> Done {
    let (me, s) = service(call, Permission::ProjectsView).await?;
    let m = Monitor::of(&call.app, &s.id).await?.ok_or_else(|| told("Save the check first."))?;
    let c = monitoring::check(&call.app, &m, &s).await?;
    // Only those who may deploy change the state, with its incidents and alerts; others just see the answer. A paused
    // one stays as it is.
    if me.can(Permission::ServicesDeploy) && m.enabled {
        monitoring::record(&call.app, &m, &s, &c).await?;
    }
    Ok(json!(c))
}

pub async fn save_alerts(call: &Call) -> Done {
    let (me, server) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    let a: Alerts = call.arg(1)?;
    for (value, field, min, max) in [
        (a.disk_warn, "diskWarn", 50, 99),
        (a.disk_critical, "diskCritical", 50, 100),
        (a.memory, "memory", 50, 100),
        (a.cpu, "cpu", 50, 100),
        (a.cpu_minutes, "cpuMinutes", 1, 60),
    ] {
        whole(value, field, min, max)?;
    }
    if a.disk_critical < a.disk_warn {
        return Err(told("The critical disk level must be at or above the warning level."));
    }
    resources::save(&call.app, &server.id, &a).await?;
    call.log(&me, Entry { action: "server.alerts", message: format!("Updated resource alerts of {}", server.name), ..Entry::default() }).await;
    Ok(Value::Null)
}

/// Whether requests are kept, which ones and for how long.
pub async fn save_requests(call: &Call) -> Done {
    let (me, s) = service(call, Permission::ServicesManage).await?;
    if s.is_database() {
        return Err(told("Databases get no requests through the proxy."));
    }
    if s.parent_service_id.is_some() {
        return Err(told("Previews use the request log settings of their service."));
    }
    let wanted: Value = call.arg(1)?;
    if wanted["days"].as_i64().is_none_or(|d| d < 1) {
        return Err(told("days: Keep requests for at least 1 day."));
    }
    let Some(statuses) = wanted["statuses"].as_array().filter(|all| all.iter().all(|s| s.as_i64().is_some_and(|n| (2..=5).contains(&n)))) else {
        return Err(told("statuses: Choose from 2, 3, 4 and 5"));
    };
    if wanted["enabled"] == true && statuses.is_empty() {
        return Err(told("Choose at least one kind of response to keep."));
    }
    let (next, was) = (request_log_config(&wanted), request_log_config(s.request_log.as_ref().unwrap_or(&Value::Null)));
    sqlx::query("update service set request_log = $2, updated_at = now() where id = $1").bind(&s.id).bind(&next).execute(call.db()).await?;
    // Addresses of visitors turned off: those that are kept go too, also of its previews.
    if next["ips"] != true && was["ips"] == true {
        sqlx::query("update request_log set ip = null where ip is not null and service_id in (select id from service where id = $1 or parent_service_id = $1)")
            .bind(&s.id)
            .execute(call.db())
            .await?;
    }
    if next["enabled"] != was["enabled"] {
        call.log_on(&me, &s, "service.request_log", format!("{} the request log of {}", if next["enabled"] == true { "Turned on" } else { "Turned off" }, s.name)).await;
    }
    Ok(Value::Null)
}

pub async fn delete_requests(call: &Call) -> Done {
    let (me, s) = service(call, Permission::ServicesManage).await?;
    // Some at a time: no long locks.
    loop {
        let gone = sqlx::query(
            "delete from request_log where id in (select id from request_log where service_id in (select id from service where id = $1 or parent_service_id = $1) limit 10000)",
        )
        .bind(&s.id)
        .execute(call.db())
        .await?;
        if gone.rows_affected() < 10_000 {
            break;
        }
    }
    call.log_on(&me, &s, "service.request_log", format!("Deleted the request log of {}", s.name)).await;
    Ok(Value::Null)
}
