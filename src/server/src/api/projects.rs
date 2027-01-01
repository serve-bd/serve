use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::{FromRow, PgPool};

use super::{iso, services::Service};
use crate::{
    Shared,
    access::{auth::Auth, permissions::Permission},
    common::error::{Answer, Error, Result},
};

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub color: String,
    #[serde(serialize_with = "iso")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "iso")]
    pub updated_at: DateTime<Utc>,
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    pub id: String,
    pub project_id: String,
    pub name: String,
    #[serde(serialize_with = "iso")]
    pub created_at: DateTime<Utc>,
}

pub async fn load(db: &PgPool, auth: &Auth, id: &str) -> Result<Project> {
    sqlx::query_as("select id, name, description, color, created_at, updated_at from project where id = $1 and organization_id = $2")
        .bind(id)
        .bind(&auth.organization_id)
        .fetch_optional(db)
        .await?
        .filter(|p: &Project| auth.can_access_project(&p.id))
        .ok_or_else(|| Error::not_found("Project"))
}

pub async fn load_environment(db: &PgPool, auth: &Auth, id: &str) -> Result<Environment> {
    sqlx::query_as("select e.id, e.project_id, e.name, e.created_at from environment e join project p on p.id = e.project_id where e.id = $1 and p.organization_id = $2")
        .bind(id)
        .bind(&auth.organization_id)
        .fetch_optional(db)
        .await?
        .filter(|e: &Environment| auth.can_access_project(&e.project_id))
        .ok_or_else(|| Error::not_found("Environment"))
}

async fn environments_of(db: &PgPool, project_id: &str) -> sqlx::Result<Vec<Environment>> {
    sqlx::query_as("select id, project_id, name, created_at from environment where project_id = $1 order by created_at").bind(project_id).fetch_all(db).await
}

pub async fn list(State(app): State<Shared>, auth: Auth) -> Answer {
    auth.need(Permission::ProjectsView)?;
    let rows: Vec<Project> = sqlx::query_as(
        "select id, name, description, color, created_at, updated_at from project
         where organization_id = $1 and ($2::text[] is null or id = any($2)) order by name",
    )
    .bind(&auth.organization_id)
    .bind(&auth.project_ids)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "projects": rows })))
}

pub async fn one(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(Serialize)]
    struct Full {
        #[serde(flatten)]
        project: Project,
        environments: Vec<Environment>,
        services: Vec<Service>,
    }
    let project = load(&app.db, &auth, &id).await?;
    let (environments, services) = tokio::try_join!(environments_of(&app.db, &project.id), Service::of_project(&app.db, &project.id))?;
    Ok(Json(json!({ "project": Full { project, environments, services } })))
}

pub async fn environments(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    let project = load(&app.db, &auth, &id).await?;
    Ok(Json(json!({ "environments": environments_of(&app.db, &project.id).await? })))
}

pub async fn environment(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(Serialize)]
    struct Full {
        #[serde(flatten)]
        environment: Environment,
        services: Vec<Service>,
    }
    let environment = load_environment(&app.db, &auth, &id).await?;
    let services = Service::of_environment(&app.db, &environment.id).await?;
    Ok(Json(json!({ "environment": Full { environment, services } })))
}
