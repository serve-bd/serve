//! Problems that are open until something says they are over.

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;
use sqlx::FromRow;

use crate::{
    App,
    common::ids::new_id,
    notify::{Event, To, notify},
};

/// A problem that comes back this soon is the same one.
const SAME: TimeDelta = TimeDelta::minutes(10);

#[derive(Debug, Clone, FromRow)]
pub struct Incident {
    pub id: String,
    pub organization_id: String,
    pub key: String,
    pub severity: String,
    pub title: String,
    pub detail: Option<String>,
    pub service_id: Option<String>,
    pub server_id: Option<String>,
    pub started_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

const COLUMNS: &str = "id, organization_id, key, severity, title, detail, service_id, server_id, started_at, resolved_at";

pub struct New<'a> {
    pub organization_id: &'a str,
    pub key: &'a str,
    pub kind: &'a str,
    pub event: &'a str,
    pub severity: &'static str,
    pub title: String,
    pub detail: Option<String>,
    pub url: Option<String>,
    pub service_id: Option<&'a str>,
    pub server_id: Option<&'a str>,
}

pub async fn open_for(app: &App, key: &str) -> sqlx::Result<Option<Incident>> {
    let sql = format!("select {COLUMNS} from incident where key = $1 and resolved_at is null limit 1");
    sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(key).fetch_optional(&app.db).await
}

/// Opens the incident of a key, or keeps it open. People hear about it once, again when a warning becomes
/// critical, and again when it comes back: they were told it was over.
pub async fn open(app: &App, n: New<'_>) -> sqlx::Result<Incident> {
    let mut tx = app.db.begin().await?;
    // The worker and "check now" may report the same problem together.
    sqlx::query("select pg_advisory_xact_lock(hashtext($1))").bind(format!("serve-incident:{}", n.key)).execute(&mut *tx).await?;
    let newest: Option<Incident> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("select {COLUMNS} from incident where key = $1 order by resolved_at is null desc, started_at desc limit 1")))
            .bind(n.key)
            .fetch_optional(&mut *tx)
            .await?;
    let known = newest.filter(|i| i.resolved_at.is_none_or(|at| Utc::now() - at < SAME));
    let (row, tell) = match known {
        Some(i) => {
            let was_open = i.resolved_at.is_none();
            let worse = i.severity == "warning" && n.severity == "critical";
            let severity = if was_open && !worse { &i.severity } else { n.severity };
            let row: Incident = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "update incident set resolved_at = null, severity = $2, title = $3, detail = coalesce($4, detail) where id = $1 returning {COLUMNS}"
            )))
            .bind(&i.id)
            .bind(severity)
            .bind(&n.title)
            .bind(&n.detail)
            .fetch_one(&mut *tx)
            .await?;
            (row, !was_open || worse)
        }
        None => {
            let row: Incident = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "insert into incident (id, organization_id, key, kind, severity, title, detail, service_id, server_id) values ($1, $2, $3, $4, $5, $6, $7, $8, $9) returning {COLUMNS}"
            )))
            .bind(new_id())
            .bind(n.organization_id)
            .bind(n.key)
            .bind(n.kind)
            .bind(n.severity)
            .bind(&n.title)
            .bind(&n.detail)
            .bind(n.service_id)
            .bind(n.server_id)
            .fetch_one(&mut *tx)
            .await?;
            (row, true)
        }
    };
    tx.commit().await?;
    if tell {
        let e = Event {
            title: row.title.clone(),
            body: row.detail.clone().unwrap_or_default(),
            url: n.url,
            severity: Some(if row.severity == "warning" { "warning" } else { "critical" }),
            status: Some((if n.kind == "down" { "down" } else { "alert" }).into()),
            service_id: n.service_id.map(str::to_owned),
            server_id: n.server_id.map(str::to_owned),
            dedup_key: Some(row.key.clone()),
            data: json!({ "incidentId": row.id, "kind": n.kind }),
            ..Event::default()
        };
        notify(app, n.organization_id, n.event, e, To::Followers).await;
    }
    Ok(row)
}

/// What people hear when it is over.
pub struct Recovered<'a> {
    pub event: &'a str,
    pub title: String,
    pub body: &'a str,
    pub url: Option<String>,
}

/// Closes the open incident of a key. Only one caller closes it, and tells.
pub async fn resolve(app: &App, key: &str, recovered: Option<Recovered<'_>>) -> sqlx::Result<Option<Incident>> {
    let sql = format!("update incident set resolved_at = now() where key = $1 and resolved_at is null returning {COLUMNS}");
    let row: Option<Incident> = sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(key).fetch_optional(&app.db).await?;
    let (Some(i), Some(r)) = (&row, recovered) else { return Ok(row) };
    let minutes = ((Utc::now() - i.started_at).num_seconds() as f64 / 60.0).round().max(1.0);
    let time = if minutes < 60.0 { format!("{minutes} min") } else { format!("{:.1} h", minutes / 60.0) };
    let e = Event {
        ok: true,
        title: r.title,
        body: format!("{} It was down for {time}.", r.body),
        url: r.url,
        status: Some("recovered".into()),
        service_id: i.service_id.clone(),
        server_id: i.server_id.clone(),
        dedup_key: Some(i.key.clone()),
        data: json!({ "incidentId": i.id, "downMinutes": minutes as i64 }),
        ..Event::default()
    };
    notify(app, &i.organization_id, r.event, e, To::Followers).await;
    Ok(row)
}
