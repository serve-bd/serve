use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use const_format::concatcp;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgPool};

use super::{iso, iso_opt};
use crate::{
    Shared,
    access::{
        auth::{Auth, is_instance_admin},
        permissions::Permission,
    },
    common::error::{Answer, Error, Result},
};

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Server {
    id: String,
    name: String,
    description: Option<String>,
    is_local: bool,
    host: String,
    port: i32,
    username: String,
    status: String,
    status_message: Option<String>,
    public_ip: Option<String>,
    wildcard_domain: Option<String>,
    proxy_kind: String,
    proxy_http_port: i32,
    proxy_https_port: i32,
    proxy_stopped: bool,
    build_concurrency: i32,
    metrics_enabled: bool,
    image_scan: bool,
    metrics_retention_hours: i32,
    info: Value,
    #[serde(serialize_with = "iso_opt")]
    last_seen_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "iso")]
    created_at: DateTime<Utc>,
}

/// The servers an organization deploys to: its own, and shared ones (`organization_ids` null: shared with all).
const SELECT: &str = "select id, name, description, is_local, host, port, username, status, status_message, public_ip, wildcard_domain, proxy_kind, proxy_http_port,
    proxy_https_port, proxy_stopped, build_concurrency, metrics_enabled, image_scan, metrics_retention_hours, info, last_seen_at, created_at
    from server where (owner_organization_id = $1 or organization_ids is null or $1 = any(organization_ids))";

async fn load(db: &PgPool, auth: &Auth, id: &str) -> Result<Server> {
    sqlx::query_as(concatcp!(SELECT, " and id = $2")).bind(&auth.organization_id).bind(id).fetch_optional(db).await?.ok_or_else(|| Error::not_found("Server"))
}

/// Fails unless the organization may use this server.
pub async fn check(db: &PgPool, auth: &Auth, id: &str) -> Result<()> {
    load(db, auth, id).await.map(drop)
}

pub async fn list(State(app): State<Shared>, auth: Auth) -> Answer {
    auth.need(Permission::ProjectsView)?;
    let rows: Vec<Server> = sqlx::query_as(SELECT).bind(&auth.organization_id).fetch_all(&app.db).await?;
    Ok(Json(json!({ "servers": rows })))
}

pub async fn one(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(Serialize)]
    struct Full {
        #[serde(flatten)]
        server: Server,
        #[serde(flatten)]
        admin: Option<AdminView>,
        services: Vec<ServiceOnServer>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ServiceOnServer {
        id: String,
        name: String,
        r#type: String,
        status: String,
        project_id: String,
    }
    let server = load(&app.db, &auth, &id).await?;
    let services: Vec<ServiceOnServer> = sqlx::query_as(
        "select s.id, s.name, s.type, s.status, s.project_id from service s join project p on p.id = s.project_id
         where s.server_id = $1 and p.organization_id = $2 and ($3::text[] is null or p.id = any($3))",
    )
    .bind(&server.id)
    .bind(&auth.organization_id)
    .bind(&auth.project_ids)
    .fetch_all(&app.db)
    .await?;
    let admin = AdminView::load(&app.db, &auth, &server.id).await?;
    Ok(Json(json!({ "server": Full { server, admin, services } })))
}

/// What only those who manage the server see; a server shared from another organization stays read-only.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdminView {
    setup_log: String,
    alerts: Map<String, Value>,
    proxy_switch: Option<Value>,
}

impl AdminView {
    async fn load(db: &PgPool, auth: &Auth, server_id: &str) -> Result<Option<Self>> {
        if !auth.admin {
            return Ok(None);
        }
        let (owner, setup_log, proxy_switch, config): (Option<String>, String, Option<Value>, Option<Value>) =
            sqlx::query_as("select s.owner_organization_id, s.setup_log, s.proxy_switch, a.config from server s left join server_alerts a on a.server_id = s.id where s.id = $1")
                .bind(server_id)
                .fetch_one(db)
                .await?;
        if owner.as_deref() != Some(&auth.organization_id) && !is_instance_admin(db, &auth.user_id).await? {
            return Ok(None);
        }
        let mut alerts = Map::from_iter(
            [("enabled", json!(true)), ("diskWarn", json!(85)), ("diskCritical", json!(95)), ("memory", json!(90)), ("cpu", json!(90)), ("cpuMinutes", json!(10))]
                .map(|(k, v)| (k.to_owned(), v)),
        );
        if let Some(Value::Object(saved)) = config {
            alerts.extend(saved);
        }
        Ok(Some(Self { setup_log, alerts, proxy_switch }))
    }
}
