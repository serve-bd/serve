//! Registries, backup storage, notifications and the metrics export of the open organization.

use axum::{Json, extract::State};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::organization::number;
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    api::{iso, iso_opt},
    common::{error::Answer, settings},
};

/// A service that uses one of these, for a link to it.
#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct User {
    id: String,
    name: String,
    project_id: String,
    #[serde(skip)]
    uses: String,
}

pub async fn registries(State(app): State<Shared>, me: Member) -> Answer {
    me.need(Permission::IntegrationsManage)?;
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Registry {
        id: String,
        name: String,
        kind: String,
        host: String,
        username: String,
        namespace: Option<String>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        #[sqlx(skip)]
        services: Vec<User>,
    }
    let (mut registries, users) = tokio::try_join!(
        sqlx::query_as::<_, Registry>("select id, name, kind, host, username, namespace, created_at from container_registry where organization_id = $1 order by created_at desc")
            .bind(&me.org.id)
            .fetch_all(&app.db),
        sqlx::query_as::<_, User>(
            "select s.id, s.name, s.project_id, s.distribution->>'registryId' as uses from service s join project p on p.id = s.project_id
             where p.organization_id = $1 and s.distribution->>'registryId' is not null",
        )
        .bind(&me.org.id)
        .fetch_all(&app.db),
    )?;
    for u in users {
        if let Some(r) = registries.iter_mut().find(|r| r.id == u.uses) {
            r.services.push(u);
        }
    }
    Ok(Json(json!({ "registries": registries, "isAdmin": true })))
}

pub async fn storage(State(app): State<Shared>, me: Member) -> Answer {
    me.need(Permission::IntegrationsManage)?;
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Destination {
        id: String,
        name: String,
        kind: String,
        endpoint: String,
        bucket: String,
        region: String,
        path_prefix: String,
        access_key_id: String,
        own_certificate: bool,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        #[sqlx(skip)]
        databases: Vec<User>,
        backups: i32,
        #[serde(serialize_with = "whole")]
        bytes: f64,
        #[serde(serialize_with = "iso_opt")]
        last_upload: Option<DateTime<Utc>>,
    }
    fn whole<S: serde::Serializer>(n: &f64, s: S) -> Result<S::Ok, S::Error> {
        number(*n).serialize(s)
    }
    let (mut destinations, users) = tokio::try_join!(
        sqlx::query_as::<_, Destination>(
            "select d.id, d.name, d.kind, d.endpoint, d.bucket, d.region, d.path_prefix, d.access_key_id, d.kind <> 'sftp' and coalesce(d.host_key, '') <> '' as own_certificate,
               d.created_at, count(b.id)::int as backups, coalesce(sum(b.size), 0)::float8 as bytes, max(b.finished_at) as last_upload
             from s3_destination d
             left join (service s join project p on p.id = s.project_id and p.organization_id = $1) on s.database->>'s3DestinationId' = d.id
             left join backup b on b.service_id = s.id and b.s3_status = 'uploaded'
             where d.organization_id = $1 group by d.id order by d.created_at desc",
        )
        .bind(&me.org.id)
        .fetch_all(&app.db),
        sqlx::query_as::<_, User>(
            "select s.id, s.name, s.project_id, s.database->>'s3DestinationId' as uses from service s join project p on p.id = s.project_id
             where p.organization_id = $1 and s.database->>'s3DestinationId' is not null",
        )
        .bind(&me.org.id)
        .fetch_all(&app.db),
    )?;
    for d in &mut destinations {
        // A user name is no secret; an access key shows its ends only.
        if d.kind == "s3" {
            d.access_key_id = ends(&d.access_key_id);
        }
    }
    for u in users {
        if let Some(d) = destinations.iter_mut().find(|d| d.id == u.uses) {
            d.databases.push(u);
        }
    }
    Ok(Json(json!({ "destinations": destinations, "isAdmin": true })))
}

/// The first and last four characters of a key.
fn ends(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    let n = chars.len();
    format!("{}…{}", chars[..n.min(4)].iter().collect::<String>(), chars[n.saturating_sub(4)..].iter().collect::<String>())
}

pub async fn notifications(State(app): State<Shared>, me: Member) -> Answer {
    // Channels cover every project.
    me.need_everywhere(Permission::IntegrationsManage)?;
    #[derive(FromRow)]
    struct Channel {
        id: String,
        name: String,
        kind: String,
        enabled: bool,
        events: Vec<String>,
        min_severity: String,
        scope: Option<Value>,
        quiet_hours: Option<Value>,
        throttle_minutes: i32,
        last_delivery_at: Option<DateTime<Utc>>,
        last_delivery_status: Option<String>,
        last_delivery_error: Option<String>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Delivery {
        id: String,
        channel_id: String,
        event: String,
        severity: String,
        title: String,
        status: String,
        error: Option<String>,
        attempts: i32,
        #[serde(serialize_with = "iso_opt")]
        next_attempt_at: Option<DateTime<Utc>>,
        test: bool,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    #[derive(Serialize)]
    struct At(#[serde(serialize_with = "iso")] DateTime<Utc>);
    let (channels, deliveries) = tokio::try_join!(
        sqlx::query_as::<_, Channel>(
            "select id, name, kind, enabled, events, min_severity, scope, quiet_hours, throttle_minutes, last_delivery_at, last_delivery_status, last_delivery_error
             from notification_channel where organization_id = $1 order by created_at desc",
        )
        .bind(&me.org.id)
        .fetch_all(&app.db),
        sqlx::query_as::<_, Delivery>(
            "select id, channel_id, event, severity, title, status, error, attempts, next_attempt_at, test, created_at
             from notification_delivery where organization_id = $1 order by created_at desc limit 100",
        )
        .bind(&me.org.id)
        .fetch_all(&app.db),
    )?;
    let channels: Vec<Value> = channels
        .iter()
        .map(|c| {
            let limited = |s: &Value| ["projectIds", "environmentIds", "serviceIds"].iter().any(|k| s[*k].as_array().is_some_and(|a| !a.is_empty()));
            let quiet = c.quiet_hours.as_ref().filter(|q| q["enabled"] == Value::Bool(true));
            json!({
                "id": c.id,
                "name": c.name,
                "kind": c.kind,
                "enabled": c.enabled,
                "events": c.events,
                "minSeverity": c.min_severity,
                "scoped": c.scope.as_ref().is_some_and(limited),
                "quietHours": quiet.map(|q| format!("{}–{}", q["start"].as_str().unwrap_or_default(), q["end"].as_str().unwrap_or_default())),
                "throttleMinutes": c.throttle_minutes,
                "lastDelivery": c.last_delivery_at.map(|at| json!({ "at": At(at), "status": c.last_delivery_status.as_deref().unwrap_or("sent"), "error": c.last_delivery_error })),
            })
        })
        .collect();
    Ok(Json(json!({ "channels": channels, "deliveries": deliveries, "isAdmin": true })))
}

pub async fn metrics_export(State(app): State<Shared>, me: Member) -> Answer {
    // Its menu entry is under Integrations, which only roles that manage them open.
    me.need(Permission::IntegrationsManage)?;
    Ok(Json(json!({
        "baseUrl": settings::public_base_url(&app.db).await?,
        "apiEnabled": settings::api(&app.db).await?.enabled,
        "canReadRequests": me.can(Permission::LogsView),
        // Host figures go to Root admins only, through tokens of the Root organization.
        "hostMetrics": me.is_instance_admin && me.is_root && me.project_ids.is_none(),
    })))
}

#[cfg(test)]
mod tests {
    use super::ends;

    #[test]
    fn a_key_shows_its_ends() {
        assert_eq!(ends("AKIAIOSFODNN7EXAMPLE"), "AKIA…MPLE");
        assert_eq!(ends("ab"), "ab…ab");
    }
}
