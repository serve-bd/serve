use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use const_format::concatcp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgPool};

use super::{Page, Query, iso};
use crate::{
    Shared,
    access::{auth::Auth, permissions::Permission},
    common::error::{Answer, Error, Result},
};

/// What the API shows of a service: never stored secrets.
#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub id: String,
    name: String,
    slug: String,
    r#type: String,
    status: String,
    project_id: String,
    project: String,
    environment_id: String,
    server_id: String,
    hostname: Option<String>,
    icon: Option<String>,
    #[serde(serialize_with = "source_view")]
    source: Option<Value>,
    build: Option<Value>,
    runtime: Value,
    #[serde(serialize_with = "database_view")]
    database: Option<Value>,
    #[serde(serialize_with = "compose_view")]
    compose: Option<Value>,
    distribution: Option<Value>,
    auto_deploy: bool,
    previews_enabled: bool,
    preview_domain: Option<String>,
    parent_service_id: Option<String>,
    preview_pr: Option<i32>,
    maintenance: Option<Value>,
    current_deployment_id: Option<String>,
    #[serde(serialize_with = "iso")]
    created_at: DateTime<Utc>,
    #[serde(serialize_with = "iso")]
    updated_at: DateTime<Utc>,
}

const SELECT: &str = "select s.id, s.name, s.slug, s.type, s.status, s.project_id, p.name as project, s.environment_id, s.server_id, s.hostname, s.icon,
    s.source, s.build, s.runtime, s.database, s.compose, s.distribution, s.auto_deploy, s.previews_enabled, s.preview_domain, s.parent_service_id,
    s.preview_pr, s.maintenance, s.current_deployment_id, s.created_at, s.updated_at
    from service s join project p on p.id = s.project_id ";

/// The given fields of an object: `null` for a missing one, or left out when `optional`.
fn pick(from: &Map<String, Value>, fields: &[(&str, bool)]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|&(name, optional)| match from.get(name) {
            Some(v) => Some((name.to_owned(), v.clone())),
            None if optional => None,
            None => Some((name.to_owned(), Value::Null)),
        })
        .collect()
}

fn object(v: &Option<Value>) -> Option<&Map<String, Value>> {
    v.as_ref().and_then(Value::as_object)
}

fn source_view<S: serde::Serializer>(v: &Option<Value>, s: S) -> std::result::Result<S::Ok, S::Error> {
    match object(v) {
        Some(o) => s.collect_map(o.iter().filter(|(k, _)| *k != "registryPassword")),
        None => s.serialize_none(),
    }
}

fn database_view<S: serde::Serializer>(v: &Option<Value>, s: S) -> std::result::Result<S::Ok, S::Error> {
    const FIELDS: [(&str, bool); 12] = [
        ("engine", true),
        ("version", true),
        ("image", false),
        ("username", true),
        ("database", true),
        ("publicPort", false),
        ("publicBind", false),
        ("publicAllow", false),
        ("tls", false),
        ("domain", false),
        ("backupSchedule", false),
        ("backupRetention", true),
    ];
    object(v).map(|o| pick(o, &FIELDS)).serialize(s)
}

fn compose_view<S: serde::Serializer>(v: &Option<Value>, s: S) -> std::result::Result<S::Ok, S::Error> {
    object(v).map(|o| pick(o, &[("mode", true), ("path", false), ("template", false)])).serialize(s)
}

impl Service {
    pub async fn load(db: &PgPool, auth: &Auth, id: &str) -> Result<Self> {
        sqlx::query_as(concatcp!(SELECT, "where s.id = $1 and p.organization_id = $2"))
            .bind(id)
            .bind(&auth.organization_id)
            .fetch_optional(db)
            .await?
            .filter(|s: &Self| auth.can_access_project(&s.project_id))
            .ok_or_else(|| Error::not_found("Service"))
    }

    pub async fn of_project(db: &PgPool, project_id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(concatcp!(SELECT, "where s.project_id = $1 order by s.name")).bind(project_id).fetch_all(db).await
    }

    pub async fn of_environment(db: &PgPool, environment_id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(concatcp!(SELECT, "where s.environment_id = $1 order by s.name")).bind(environment_id).fetch_all(db).await
    }
}

/// Fails unless the token reaches this service.
pub async fn check(db: &PgPool, auth: &Auth, id: &str) -> Result<()> {
    let project: Option<String> = sqlx::query_scalar("select p.id from service s join project p on p.id = s.project_id where s.id = $1 and p.organization_id = $2")
        .bind(id)
        .bind(&auth.organization_id)
        .fetch_optional(db)
        .await?;
    if project.is_some_and(|p| auth.can_access_project(&p)) { Ok(()) } else { Err(Error::not_found("Service")) }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    project_id: Option<String>,
    environment_id: Option<String>,
    r#type: Option<String>,
    limit: Option<String>,
    offset: Option<String>,
}

pub async fn list(State(app): State<Shared>, auth: Auth, Query(q): Query<ListQuery>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    if q.r#type.as_deref().is_some_and(|t| !matches!(t, "app" | "database" | "compose")) {
        return Err(Error::Status(axum::http::StatusCode::BAD_REQUEST, "query.type: Use app, database or compose".into()));
    }
    let page = Page { limit: q.limit, offset: q.offset };
    let given = |v: Option<String>| v.filter(|v| !v.is_empty());
    let rows: Vec<Service> = sqlx::query_as(concatcp!(
        SELECT,
        "where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) and ($3::text is null or s.project_id = $3)
         and ($4::text is null or s.environment_id = $4) and ($5::text is null or s.type = $5)
         order by p.name, s.name limit $6 offset $7"
    ))
    .bind(&auth.organization_id)
    .bind(&auth.project_ids)
    .bind(given(q.project_id))
    .bind(given(q.environment_id))
    .bind(q.r#type)
    .bind(page.limit()?)
    .bind(page.offset()?)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "services": rows })))
}

pub async fn one(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(Serialize)]
    struct Full {
        #[serde(flatten)]
        service: Service,
        domains: Vec<String>,
        variables: Vec<String>,
    }
    let service = Service::load(&app.db, &auth, &id).await?;
    let (domains, variables) = tokio::try_join!(
        sqlx::query_scalar("select case when https or tunnel_id is not null then 'https://' else 'http://' end || hostname from domain where service_id = $1")
            .bind(&service.id)
            .fetch_all(&app.db),
        sqlx::query_scalar("select key from env_var where service_id = $1 order by key").bind(&service.id).fetch_all(&app.db),
    )?;
    Ok(Json(json!({ "service": Full { service, domains, variables } })))
}

pub async fn domains(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Domain {
        id: String,
        service_id: String,
        hostname: String,
        url: String,
        port: Option<i32>,
        compose_service: Option<String>,
        path_prefix: String,
        https: bool,
        force_https: bool,
        redirect_to: Option<String>,
        certificate_id: Option<String>,
        tunnel_id: Option<String>,
        generated: bool,
        primary: bool,
        cloudflare: Option<Value>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    check(&app.db, &auth, &id).await?;
    let rows: Vec<Domain> = sqlx::query_as(
        "select id, service_id, hostname, case when https or tunnel_id is not null then 'https://' else 'http://' end || hostname as url, port, compose_service,
           path_prefix, https, force_https, redirect_to, certificate_id, tunnel_id, generated, is_primary as \"primary\",
           case when cloudflare_zone_id <> '' then json_build_object('accountId', cloudflare_account_id, 'zoneId', cloudflare_zone_id, 'recordId', cloudflare_record_id) end as cloudflare,
           created_at
         from domain where service_id = $1 order by hostname",
    )
    .bind(&id)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "domains": rows })))
}

pub async fn tags(State(app): State<Shared>, auth: Auth) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Tag {
        id: String,
        name: String,
        color: String,
        service_ids: Vec<String>,
    }
    let rows: Vec<Tag> = sqlx::query_as(
        "select t.id, t.name, t.color, array(
             select s.id from service_tag st join service s on s.id = st.service_id where st.tag_id = t.id and ($2::text[] is null or s.project_id = any($2))
           ) as service_ids
         from tag t where t.organization_id = $1 order by t.name",
    )
    .bind(&auth.organization_id)
    .bind(&auth.project_ids)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "tags": rows })))
}
