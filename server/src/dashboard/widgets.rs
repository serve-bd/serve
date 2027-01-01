//! Data of the overview's widgets that need more than projects, servers and deployments. Each is read only when a
//! widget shows it, and limited to the services of `projects`: the ones the member can open.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;
use croner::Cron;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgPool};

use super::{
    data::ProjectSummary,
    layout::{Kind, Widget},
    metrics, monitoring,
    organization::number,
    volumes,
};
use crate::{
    access::{permissions::Permission, session::Member},
    api::{iso, iso_opt},
    common::{error::Result, settings},
};

/// A date in a `json!`.
#[derive(Serialize)]
struct At(#[serde(serialize_with = "iso_opt")] Option<DateTime<Utc>>);

/// The next time a cron expression fires; None when it cannot be read.
pub fn next_run(cron: &str, timezone: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let tz: Tz = timezone.parse().ok()?;
    let next = cron.parse::<Cron>().ok()?.find_next_occurrence(&now.with_timezone(&tz), false).ok()?;
    Some(next.with_timezone(&Utc))
}

pub async fn timezone(db: &PgPool) -> Result<String> {
    Ok(settings::get(db, "timezone").await?.and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| "UTC".into()))
}

/// Every service of the projects, by id: rows of other tables are named and limited by it.
struct Names<'a>(HashMap<&'a str, (&'a str, &'a str, &'a str)>);

impl<'a> Names<'a> {
    fn new(projects: &'a [ProjectSummary]) -> Self {
        Self(projects.iter().flat_map(|p| p.services.iter().map(|s| (s.id.as_str(), (s.name.as_str(), p.id.as_str(), p.name.as_str())))).collect())
    }

    /// The row with the names of its service and project.
    fn on(&self, service_id: &str, row: impl Serialize) -> Option<Value> {
        let (service, project, project_name) = self.0.get(service_id)?;
        let mut row = serde_json::to_value(row).ok()?;
        for (k, v) in [("serviceId", service_id), ("serviceName", service), ("projectId", project), ("projectName", project_name)] {
            row[k] = json!(v);
        }
        Some(row)
    }
}

pub async fn load(db: &PgPool, me: &Member, widgets: &[&Widget], projects: &[ProjectSummary]) -> Result<Value> {
    let has = |kind: Kind| widgets.iter().any(|w| w.r#type == kind);
    let names = Names::new(projects);
    let ids: Vec<&str> = names.0.keys().copied().collect();
    let mut out = Map::new();
    let mut put = |key: &str, v: Value| out.insert(key.to_owned(), v);

    if has(Kind::Progress) {
        put("progress", progress(db, &ids, &names).await?);
    }
    if has(Kind::Builds) {
        put("builds", builds(db, &ids, &names).await?);
    }
    if has(Kind::Incidents) {
        // Open ones first, then the latest closed ones.
        let (open, recent) = tokio::try_join!(monitoring::incidents(db, me, None, true, 200), monitoring::incidents(db, me, None, false, 200))?;
        let closed = recent.into_iter().filter(monitoring::Incident::is_resolved);
        put("incidents", json!(open.into_iter().chain(closed).collect::<Vec<_>>()));
    }
    if has(Kind::Uptime) {
        put("uptime", json!(monitoring::monitors(db, me, None).await?));
    }
    // The same permission as a service's Backups page.
    if !me.can(Permission::DatabasesBackups) {
        put("backups", Value::Null);
    } else if has(Kind::Backups) {
        put("backups", backups(db, &ids, &names).await?);
    }
    if has(Kind::Certificates) {
        put("certificates", certificates(db, &me.org.id).await?);
    }
    if has(Kind::Security) {
        put("security", security(db, &ids, &names).await?);
    }
    if has(Kind::Updates) {
        put("updates", updates(db, &ids, &names).await?);
    }
    if has(Kind::Busiest) {
        let mut samples = metrics::latest_service_samples(db).await?;
        samples.sort_by_key(|s| std::cmp::Reverse(s.memory));
        put("busiest", samples.iter().filter_map(|s| names.on(&s.service_id, s)).collect());
    }
    if has(Kind::Storage) {
        put("storage", storage(db, &ids, &names).await?);
    }
    if has(Kind::Sites) {
        put("sites", sites(db, &ids, &names).await?);
    }
    if has(Kind::Tasks) {
        put("tasks", tasks(db, &ids, &names).await?);
    }
    if has(Kind::Feed) {
        let limit = widgets.iter().filter(|w| w.r#type == Kind::Feed).map(|w| w.limit()).max().unwrap_or(1);
        put("feed", feed(db, me, limit).await?);
    }
    if has(Kind::Ai) {
        put("ai", if me.can(Permission::AgentUse) { ai(db, me).await? } else { Value::Null });
    }
    let mut traffic_of = Map::new();
    let mut series_of = Map::new();
    for w in widgets {
        match w.r#type {
            // Request numbers need the same permission as on a service's own page.
            Kind::Traffic => {
                let v = if me.can(Permission::LogsView) { traffic(db, w, projects).await? } else { Value::Null };
                traffic_of.insert(w.id.clone(), v);
            }
            Kind::Service => {
                let id = w.options.service_id.as_deref().filter(|id| names.0.contains_key(id));
                let v = match id {
                    Some(id) => names.on(id, json!({ "series": metrics::series(db, id, 6, 48).await? })).unwrap_or_default(),
                    None => Value::Null,
                };
                series_of.insert(w.id.clone(), v);
            }
            _ => {}
        }
    }
    put("traffic", Value::Object(traffic_of));
    put("service", Value::Object(series_of));
    Ok(Value::Object(out))
}

async fn progress(db: &PgPool, ids: &[&str], names: &Names<'_>) -> Result<Value> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: String,
        #[serde(skip)]
        service_id: String,
        status: String,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select id, service_id, status, created_at from deployment where service_id = any($1) and status in ('waiting', 'queued', 'building', 'deploying') order by created_at limit 50",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().filter_map(|r| names.on(&r.service_id, r)).collect())
}

/// How long successful deploys take per service, over 30 days, slowest first.
async fn builds(db: &PgPool, ids: &[&str], names: &Names<'_>) -> Result<Value> {
    let rows: Vec<(String, f64, i32)> = sqlx::query_as(
        "select service_id, avg(extract(epoch from finished_at - started_at) * 1000)::float8 as ms, count(*)::int from deployment
         where service_id = any($1) and status = 'success' and started_at is not null and finished_at is not null and created_at >= now() - interval '30 days'
         group by service_id order by ms desc",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().filter_map(|(id, ms, n)| names.on(id, json!({ "ms": number(*ms), "n": n }))).collect())
}

/// Every database and stack backup with how its last run went: trouble first.
async fn backups(db: &PgPool, ids: &[&str], names: &Names<'_>) -> Result<Value> {
    #[derive(FromRow)]
    struct Service {
        id: String,
        r#type: String,
        database: Option<Value>,
        compose_backups: Option<Value>,
    }
    #[derive(FromRow)]
    struct Run {
        service_id: String,
        target: Option<String>,
        status: String,
        created_at: DateTime<Utc>,
    }
    let (services, last) = tokio::try_join!(
        sqlx::query_as::<_, Service>("select id, type, database, compose_backups from service where id = any($1) and parent_service_id is null").bind(ids).fetch_all(db),
        sqlx::query_as::<_, Run>(
            "select distinct on (service_id, target) service_id, target, status, created_at from backup where service_id = any($1) order by service_id, target, created_at desc",
        )
        .bind(ids)
        .fetch_all(db),
    )?;
    let timezone = timezone(db).await?;
    let now = Utc::now();
    let mut planned: Vec<(&str, Option<&str>, Option<&str>)> = Vec::new();
    for s in &services {
        if s.r#type == "database" {
            planned.push((&s.id, None, s.database.as_ref().and_then(|d| d["backupSchedule"].as_str())));
        }
        for (target, cfg) in s.compose_backups.as_ref().and_then(Value::as_object).into_iter().flatten() {
            planned.push((&s.id, Some(target), cfg["schedule"].as_str()));
        }
    }
    const ORDER: [&str; 4] = ["failed", "none", "running", "ok"];
    let mut rows: Vec<(usize, i64, Value)> = planned
        .into_iter()
        .filter_map(|(id, target, cron)| {
            let run = last.iter().find(|r| r.service_id == id && r.target.as_deref() == target);
            let state = match run.map(|r| r.status.as_str()) {
                None => 1,
                Some("failed") => 0,
                Some("running") => 2,
                Some(_) => 3,
            };
            let at = run.map(|r| r.created_at);
            let next = cron.filter(|c| !c.is_empty()).and_then(|c| next_run(c, &timezone, now));
            let row = json!({ "target": target, "state": ORDER[state], "at": At(at), "next": At(next) });
            Some((state, at.map_or(0, |a| a.timestamp_millis()), names.on(id, row)?))
        })
        .collect();
    rows.sort_by_key(|(state, at, _)| (*state, *at));
    Ok(rows.into_iter().map(|(_, _, v)| v).collect())
}

/// Failed and expired ones first, then the next to expire.
async fn certificates(db: &PgPool, organization_id: &str) -> Result<Value> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: String,
        name: String,
        status: String,
        #[serde(serialize_with = "iso_opt")]
        expires_at: Option<DateTime<Utc>>,
        auto_renew: bool,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select id, name, status, expires_at, auto_renew from certificate where organization_id = $1
         order by status in ('failed', 'expired') desc, expires_at nulls last, created_at",
    )
    .bind(organization_id)
    .fetch_all(db)
    .await?;
    Ok(json!(rows))
}

/// Known holes in the images services run. `on`: whether any of their servers scans at all.
async fn security(db: &PgPool, ids: &[&str], names: &Names<'_>) -> Result<Value> {
    let on: bool =
        sqlx::query_scalar("select exists (select from server v join service s on s.server_id = v.id where v.image_scan and s.id = any($1))").bind(ids).fetch_one(db).await?;
    let rows: Vec<(String, i64, i64)> = sqlx::query_as(
        "select service_id, critical, high from (
           select service_id, coalesce(sum((counts->>'critical')::int), 0) as critical, coalesce(sum((counts->>'high')::int), 0) as high
           from image_scan where service_id = any($1) group by service_id) s
         where critical > 0 or high > 0 order by critical desc, high desc",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    let rows: Vec<Value> = rows.iter().filter_map(|(id, critical, high)| names.on(id, json!({ "critical": critical, "high": high }))).collect();
    Ok(json!({ "on": on, "rows": rows }))
}

/// Services whose registry has a newer build of the same tag, or a higher version.
async fn updates(db: &PgPool, ids: &[&str], names: &Names<'_>) -> Result<Value> {
    let rows: Vec<(String, Value)> = sqlx::query_as("select id, image_check from service where id = any($1) and image_check is not null").bind(ids).fetch_all(db).await?;
    Ok(rows
        .iter()
        .filter_map(|(id, check)| {
            let images = check["images"].as_array()?;
            let build = images.iter().any(|i| i["newerBuild"] == Value::Bool(true));
            let version = images.iter().find_map(|i| i["newerVersion"].as_str().filter(|v| !v.is_empty()));
            (build || version.is_some()).then(|| names.on(id, json!({ "build": build, "version": version })))?
        })
        .collect())
}

/// Measured volumes, largest first. A volume two services share shows once.
async fn storage(db: &PgPool, ids: &[&str], names: &Names<'_>) -> Result<Value> {
    #[derive(FromRow)]
    struct Service {
        id: String,
        r#type: String,
        name: String,
        slug: String,
        server_id: String,
        runtime: Value,
        database: Option<Value>,
    }
    let services: Vec<Service> = sqlx::query_as("select id, type, name, slug, server_id, runtime, database from service where id = any($1)").bind(ids).fetch_all(db).await?;
    let servers: Vec<&str> = services.iter().map(|s| s.server_id.as_str()).collect::<HashSet<_>>().into_iter().collect();
    let sizes = volumes::sizes(db, &servers).await?;
    let mut seen = HashSet::new();
    let mut rows: Vec<(i64, Value)> = Vec::new();
    for s in &services {
        let shape = volumes::Service { kind: &s.r#type, name: &s.name, slug: &s.slug, server_id: &s.server_id, runtime: &s.runtime, database: s.database.as_ref() };
        for v in volumes::of_service(&shape, &sizes) {
            let key = format!("{}:{}", s.server_id, v.name);
            let Some(bytes) = v.bytes else { continue };
            if seen.insert(key.clone())
                && let Some(row) = names.on(&s.id, json!({ "key": key, "label": v.label, "bytes": bytes }))
            {
                rows.push((bytes, row));
            }
        }
    }
    rows.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
    Ok(rows.into_iter().map(|(_, v)| v).collect())
}

/// The main address of each service that has one.
async fn sites(db: &PgPool, ids: &[&str], names: &Names<'_>) -> Result<Value> {
    let rows: Vec<(String, String, String, bool)> = sqlx::query_as(
        "select service_id, hostname, path_prefix, secure from (
           select distinct on (service_id) service_id, hostname, path_prefix, https or tunnel_id is not null as secure, min(created_at) over (partition by service_id) as since
           from domain where service_id = any($1) and coalesce(redirect_to, '') = '' order by service_id, is_primary desc, generated, created_at) d
         order by since, service_id",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        // A wildcard name is not an address anyone can open.
        .filter(|(_, hostname, ..)| !hostname.contains('*'))
        .filter_map(|(id, hostname, prefix, secure)| {
            let address = format!("{hostname}{}", if prefix == "/" { "" } else { prefix });
            let url = format!("{}://{address}", if *secure { "https" } else { "http" });
            names.on(id, json!({ "address": address, "url": url }))
        })
        .collect())
}

/// Scheduled tasks that are on: a failed last run first, then the next to run.
async fn tasks(db: &PgPool, ids: &[&str], names: &Names<'_>) -> Result<Value> {
    #[derive(FromRow)]
    struct Task {
        id: String,
        service_id: String,
        name: String,
        schedule: String,
        last_status: Option<String>,
        last_run_at: Option<DateTime<Utc>>,
    }
    let tasks: Vec<Task> = sqlx::query_as("select id, service_id, name, schedule, last_status, last_run_at from scheduled_task where service_id = any($1) and enabled")
        .bind(ids)
        .fetch_all(db)
        .await?;
    let timezone = timezone(db).await?;
    let now = Utc::now();
    let mut rows: Vec<(bool, i64, Value)> = tasks
        .iter()
        .filter_map(|t| {
            let next = next_run(&t.schedule, &timezone, now);
            let row = json!({ "id": t.id, "name": t.name, "lastStatus": t.last_status, "lastRunAt": At(t.last_run_at), "next": At(next) });
            Some((t.last_status.as_deref() != Some("failed"), next.map_or(i64::MAX, |n| n.timestamp_millis()), names.on(&t.service_id, row)?))
        })
        .collect();
    rows.sort_by_key(|(fine, next, _)| (*fine, *next));
    Ok(rows.into_iter().map(|(_, _, v)| v).collect())
}

async fn feed(db: &PgPool, me: &Member, limit: i64) -> Result<Value> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: String,
        action: String,
        message: String,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        project_id: Option<String>,
        target_id: Option<String>,
        target_type: Option<String>,
        user_name: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select a.id, a.action, a.message, a.created_at, a.project_id, a.target_id, a.target_type, u.name as user_name from activity a left join \"user\" u on u.id = a.user_id
         where a.organization_id = $1 and ($2::text[] is null or a.project_id is null or a.project_id = any($2)) order by a.created_at desc limit $3",
    )
    .bind(&me.org.id)
    .bind(&me.project_ids)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(json!(rows))
}

/// This month's AI use: the member's own, and everyone's for who manages the providers.
async fn ai(db: &PgPool, me: &Member) -> Result<Value> {
    let now = Utc::now();
    let month = Utc.with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0).single().unwrap_or(now - TimeDelta::days(31));
    let used = async |user: Option<&str>| -> Result<Value> {
        let (tokens, cost): (i64, f64) = sqlx::query_as(
            "select coalesce(sum(input_tokens::int8 + cached_tokens + cache_write_tokens + output_tokens), 0)::int8, coalesce(sum(cost), 0)::float8 from ai_usage
             where organization_id = $1 and created_at >= $2 and ($3::text is null or user_id = $3)",
        )
        .bind(&me.org.id)
        .bind(month)
        .bind(user)
        .fetch_one(db)
        .await?;
        Ok(json!({ "tokens": tokens, "cost": number(cost) }))
    };
    let mine = used(Some(&me.user.id)).await?;
    if !me.can(Permission::IntegrationsManage) {
        return Ok(json!({ "mine": mine, "all": null, "limit": null }));
    }
    let limit: Option<Option<f64>> = sqlx::query_scalar("select monthly_limit from ai_settings where organization_id = $1").bind(&me.org.id).fetch_optional(db).await?;
    Ok(json!({ "mine": mine, "all": used(None).await?, "limit": limit.flatten().map(number) }))
}

/// Requests through the proxy to the domains of one project, or of all.
async fn traffic(db: &PgPool, w: &Widget, projects: &[ProjectSummary]) -> Result<Value> {
    let hours = w.options.hours.unwrap_or(24);
    let asked = w.options.project_id.as_deref().filter(|id| !id.is_empty());
    let picked: Vec<&ProjectSummary> = projects.iter().filter(|p| asked.is_none_or(|id| p.id == id)).collect();
    let ids: Vec<&str> = picked.iter().flat_map(|p| p.services.iter().map(|s| s.id.as_str())).collect();
    let hostnames: Vec<String> = sqlx::query_scalar("select hostname from domain where service_id = any($1)").bind(&ids).fetch_all(db).await?;
    let series = metrics::requests(db, &hostnames, hours, 48).await?;
    let requests: i64 = series.iter().map(|p| p.requests).sum();
    let ms: f64 = series.iter().map(|p| p.ms).sum();
    Ok(json!({
        "hours": hours,
        "hasDomains": !hostnames.is_empty(),
        "projectName": asked.and_then(|_| picked.first()).map(|p| &p.name),
        "points": series.iter().map(|p| json!({ "t": p.t, "v": p.requests })).collect::<Vec<_>>(),
        "requests": requests,
        "errors": series.iter().map(|p| p.errors).sum::<i64>(),
        "avgMs": (requests > 0).then(|| number(ms / requests as f64)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_fires_in_the_instances_timezone() {
        let now: DateTime<Utc> = "2027-01-01T00:00:00Z".parse().unwrap();
        let next = |cron, tz| next_run(cron, tz, now).map(|d| d.to_rfc3339());
        assert_eq!(next("0 3 * * *", "UTC").as_deref(), Some("2027-01-01T03:00:00+00:00"));
        assert_eq!(next("0 3 * * *", "Asia/Dhaka").as_deref(), Some("2027-01-01T21:00:00+00:00"));
        // A day of the month or a day of the week: either fires.
        assert_eq!(next("0 0 13 * 6", "UTC").as_deref(), Some("2027-01-02T00:00:00+00:00"));
        assert_eq!(next("nonsense", "UTC"), None);
        assert_eq!(next("0 3 * * *", "Mars/Base"), None);
    }
}
