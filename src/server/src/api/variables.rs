use axum::{
    Json,
    extract::{Path, State},
};
use serde::Serialize;
use serde_json::json;
use sqlx::FromRow;

use super::{projects, servers, services};
use crate::{
    App, Shared,
    access::{auth::Auth, permissions::Permission},
    common::error::Answer,
};

/// A shared variable; its value only with variables.view-secrets.
#[derive(FromRow, Serialize)]
struct Variable {
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
}

/// Opens a stored value when the token may see it. One that cannot be opened (another key) shows empty.
fn shown(app: &App, auth: &Auth, stored: Option<String>) -> Option<String> {
    stored.filter(|_| auth.can(Permission::VariablesViewSecrets)).map(|v| app.cipher.decrypt(&v).unwrap_or_default())
}

async fn answer(app: &App, auth: &Auth, query: &'static str, id: &str) -> Answer {
    let mut rows: Vec<Variable> = sqlx::query_as(query).bind(id).bind(&auth.organization_id).fetch_all(&app.db).await?;
    for r in &mut rows {
        r.value = shown(app, auth, r.value.take());
    }
    Ok(Json(json!({ "variables": rows })))
}

pub async fn of_organization(State(app): State<Shared>, auth: Auth) -> Answer {
    auth.need(Permission::ProjectsView)?;
    answer(&app, &auth, "select key, value from shared_var where organization_id = $1 and organization_id = $2 order by key", &auth.organization_id).await
}

pub async fn of_project(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    projects::load(&app.db, &auth, &id).await?;
    answer(&app, &auth, "select v.key, v.value from shared_var v join project p on p.id = v.project_id where p.id = $1 and p.organization_id = $2 order by v.key", &id).await
}

pub async fn of_environment(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    let environment = projects::load_environment(&app.db, &auth, &id).await?;
    answer(
        &app,
        &auth,
        "select v.key, v.value from shared_var v join environment e on e.id = v.environment_id join project p on p.id = e.project_id
         where e.id = $1 and p.organization_id = $2 order by v.key",
        &environment.id,
    )
    .await
}

pub async fn of_server(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    servers::check(&app.db, &auth, &id).await?;
    answer(&app, &auth, "select key, value from server_var where server_id = $1 and organization_id = $2 order by key", &id).await
}

pub async fn of_service(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ServiceVariable {
        #[sqlx(flatten)]
        #[serde(flatten)]
        variable: Variable,
        build_time: bool,
        runtime: bool,
        literal: bool,
        multiline: bool,
    }
    services::check(&app.db, &auth, &id).await?;
    let mut rows: Vec<ServiceVariable> =
        sqlx::query_as("select key, value, build_time, runtime, literal, multiline from env_var where service_id = $1 order by key").bind(&id).fetch_all(&app.db).await?;
    for r in &mut rows {
        r.variable.value = shown(&app, &auth, r.variable.value.take());
    }
    Ok(Json(json!({ "variables": rows })))
}
