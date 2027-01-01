//! The pages of one project.

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::{monitoring, network, organization};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    api::{Query, iso, iso_opt},
    common::error::{Answer, Error, Result},
};

#[derive(FromRow)]
pub struct Project {
    pub id: String,
    pub name: String,
    description: Option<String>,
    pub color: String,
    pub group_services: bool,
    pub deploy_rules: Option<Value>,
}

impl Project {
    /// A project the member may open; anything else is "not found".
    pub async fn open(db: &PgPool, me: &Member, id: &str) -> Result<Self> {
        sqlx::query_as("select id, name, description, color, group_services, deploy_rules from project where id = $1 and organization_id = $2")
            .bind(id)
            .bind(&me.org.id)
            .fetch_optional(db)
            .await?
            .filter(|p: &Self| me.can_access_project(&p.id))
            .ok_or_else(|| Error::not_found("Project"))
    }

    /// For the page's header.
    fn named(&self) -> Value {
        json!({ "id": self.id, "name": self.name })
    }
}

#[derive(FromRow)]
pub struct Environment {
    pub id: String,
    pub name: String,
    services: i32,
}

/// A project's environments, oldest first, with how many services each has.
pub async fn environments(db: &PgPool, project_id: &str) -> Result<Vec<Environment>> {
    Ok(sqlx::query_as(
        "select id, name, (select count(*)::int from service s where s.environment_id = e.id) as services from environment e where project_id = $1 order by created_at",
    )
    .bind(project_id)
    .fetch_all(db)
    .await?)
}

/// The environment with this name, else production, else the first.
pub fn current<'a>(all: &'a [Environment], name: Option<&str>) -> Result<&'a Environment> {
    let named = |name: &str| all.iter().find(|e| e.name == name);
    name.and_then(named).or_else(|| named("production")).or(all.first()).ok_or_else(|| Error::not_found("Environment"))
}

pub async fn activity(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let project = Project::open(&app.db, &me, &id).await?;
    Ok(Json(json!({ "project": project.named(), "items": organization::activity_items(&app.db, &me, Some(&project.id)).await? })))
}

pub async fn domains(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let project = Project::open(&app.db, &me, &id).await?;
    Ok(Json(json!({ "project": project.named(), "list": network::domain_list(&app.db, &me, Some(&project.id)).await? })))
}

pub async fn uptime(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let project = Project::open(&app.db, &me, &id).await?;
    Ok(Json(json!({ "project": project.named(), "monitoring": monitoring::panels(&app.db, &me, Some(&project.id)).await? })))
}

/// A deployment as the timelines show it.
#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentRow {
    id: String,
    status: String,
    trigger: String,
    commit_sha: Option<String>,
    commit_message: Option<String>,
    branch: Option<String>,
    #[serde(serialize_with = "iso")]
    created_at: DateTime<Utc>,
    #[serde(serialize_with = "iso_opt")]
    started_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "iso_opt")]
    finished_at: Option<DateTime<Utc>>,
    service_id: String,
    service_name: String,
    project_id: String,
    project_name: String,
    environment_name: Option<String>,
    server_id: Option<String>,
    server_name: Option<String>,
}

pub async fn recent_deployments(db: &PgPool, me: &Member, project_id: Option<&str>, limit: i64) -> Result<Vec<DeploymentRow>> {
    Ok(sqlx::query_as(
        "select d.id, d.status, d.trigger, d.commit_sha, d.commit_message, d.branch, d.created_at, d.started_at, d.finished_at, s.id as service_id, s.name as service_name,
           p.id as project_id, p.name as project_name, e.name as environment_name, v.id as server_id, v.name as server_name
         from deployment d join service s on s.id = d.service_id join project p on p.id = s.project_id
         left join environment e on e.id = s.environment_id left join server v on v.id = s.server_id
         where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) and ($3::text is null or p.id = $3)
         order by d.created_at desc limit $4",
    )
    .bind(&me.org.id)
    .bind(&me.project_ids)
    .bind(project_id)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

#[derive(Deserialize)]
pub struct ShowQuery {
    show: Option<i64>,
}

pub async fn deployments(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<ShowQuery>) -> Answer {
    let project = Project::open(&app.db, &me, &id).await?;
    let show = q.show.filter(|n| *n > 0).unwrap_or(50).min(1000);
    // One more than shown tells whether there are older ones.
    let mut rows = recent_deployments(&app.db, &me, Some(&project.id), show + 1).await?;
    let more = rows.len() as i64 > show;
    rows.truncate(show as usize);
    Ok(Json(json!({ "project": project.named(), "rows": rows, "more": more })))
}

#[derive(Deserialize)]
pub struct EnvironmentQuery {
    env: Option<String>,
}

pub async fn settings(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<EnvironmentQuery>) -> Answer {
    let project = Project::open(&app.db, &me, &id).await?;
    let all = environments(&app.db, &project.id).await?;
    let open = current(&all, q.env.as_deref())?;
    // Shared values are edited as one text block, so editing them needs seeing them.
    let can_edit = me.can(Permission::VariablesEdit) && me.can(Permission::VariablesViewSecrets);
    let shared: Vec<(String, String)> = sqlx::query_as("select key, value from shared_var where environment_id = $1 order by key").bind(&open.id).fetch_all(&app.db).await?;
    let shared: Vec<Value> =
        shared.iter().map(|(key, value)| json!({ "key": key, "value": if can_edit { app.cipher.decrypt(value).unwrap_or_default() } else { String::new() } })).collect();
    Ok(Json(json!({
        "project": {
            "id": project.id,
            "name": project.name,
            "description": project.description.unwrap_or_default(),
            "color": project.color,
            "groupServices": project.group_services,
        },
        "environments": all.iter().map(|e| json!({ "id": e.id, "name": e.name, "services": e.services })).collect::<Vec<_>>(),
        "environment": { "id": open.id, "name": open.name },
        "shared": shared,
        "canEditShared": can_edit,
        "canManage": me.can(Permission::ProjectsManage),
        "canDeploy": me.can(Permission::ServicesDeploy),
    })))
}

pub async fn deploy_rules(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let project = Project::open(&app.db, &me, &id).await?;
    let envs: Vec<Value> = environments(&app.db, &project.id).await?.iter().map(|e| json!({ "id": e.id, "name": e.name })).collect();
    Ok(Json(json!({ "projectId": project.id, "rules": project.deploy_rules, "envs": envs, "canManage": me.can(Permission::ProjectsManage) })))
}
