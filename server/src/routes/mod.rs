//! What the dashboard asks for beside its pages and actions: live logs, shells, charts, downloads.

mod downloads;
mod events;
mod hooks;
#[cfg(test)]
mod live;
mod logins;
mod logs;
mod requests;
mod returns;
mod servers;
mod services;
mod shells;

use axum::{
    Json, Router,
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::{
    App, Shared,
    access::{
        oauth,
        permissions::Permission,
        session::{Member, require_member},
    },
    ai,
    api::mcp,
    common::error::Result,
    dashboard::Service,
    files,
};

pub fn routes(app: Shared) -> Router<Shared> {
    let session = get(shells::output).post(shells::input).delete(shells::close);
    Router::new()
        .route("/api/events", get(events::stream))
        .route("/api/deployments/active", get(services::active))
        .route("/api/deployments/{id}/logs", get(logs::of_deployment))
        .route("/api/services/{id}/live", get(services::live))
        .route("/api/services/{id}/containers/{container}", get(services::container))
        .route("/api/services/{id}/removed-containers", get(services::removed))
        .route("/api/services/{id}/scan", get(services::scan))
        .route("/api/services/{id}/tasks", get(services::tasks))
        .route("/api/services/{id}/requests", get(requests::series))
        .route("/api/services/{id}/request-log", get(requests::page))
        .route("/api/services/{id}/backups", get(downloads::backups))
        .route("/api/services/{id}/backups/import", post(downloads::import))
        .route("/api/services/{id}/database/ca", get(downloads::authority))
        .route("/api/services/{id}/volumes/archive", get(downloads::volume))
        .route("/api/services/{id}/exec", get(shells::targets).post(shells::exec))
        .route("/api/services/{id}/terminal", post(shells::open))
        .route("/api/services/{id}/terminal/{session}", session.clone())
        .route("/api/servers/{id}/terminal", post(shells::open_on_server))
        .route("/api/servers/{id}/terminal/{session}", session)
        .route("/api/servers/{id}/metrics", get(servers::metrics))
        .route("/api/servers/{id}/metrics/top", get(servers::top))
        .route("/api/servers/{id}/resources/stats", get(servers::stats))
        .route("/api/servers/{id}/mesh", get(servers::mesh))
        .route("/api/app/server/{id}/{part}", get(servers::part))
        .route("/api/app/domains/{id}", get(services::ports))
        .route("/api/app/storage/{id}", get(services::storage))
        .route("/api/app/visitor", get(visitor))
        .route("/api/metrics", get(services::metrics))
        .route("/api/search", get(services::search))
        .route("/api/backups/{id}/download", get(downloads::backup))
        .route("/api/instance/backups/{id}/download", get(downloads::instance_backup))
        .merge(files::http::routes())
        .route_layer(middleware::from_fn_with_state(app, require_member))
        // These say on their own who may, in a way that a stream can.
        .route("/api/services/{id}/logs", get(logs::stream))
        .route("/api/services/{id}/request-log/stream", get(requests::stream))
        .route("/api/branding/{asset}", get(downloads::branding))
        .route("/api/health", get(health))
        .route("/api/webhooks/git/{id}", post(hooks::git))
        .route("/api/webhooks/github/{id}", post(hooks::github))
        .route("/api/deploy-hooks/{id}", get(hooks::deploy).post(hooks::deploy))
        .route("/api/deploy-hooks/tags/{id}", get(hooks::deploy_all).post(hooks::deploy_all))
        .route("/api/cli/login", post(logins::start))
        .route("/api/cli/login/poll", post(logins::poll))
        .route("/api/ci/login/{id}", post(logins::ci))
        .route("/api/github/manifest", get(returns::github_made))
        .route("/api/github/setup", get(returns::github_installed))
        .route("/api/git/oauth/{provider}/callback", get(returns::git))
        .route("/api/cloudflare/oauth/callback", get(returns::cloudflare))
        .merge(oauth::routes())
        .merge(mcp::routes())
        .merge(ai::http::routes())
        .merge(crate::sign_in::screens())
}

/// Parameters after the "?". All of them are optional.
struct Query<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Query<T> {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> std::result::Result<Self, Response> {
        axum::extract::Query::try_from_uri(&parts.uri).map(|q| Self(q.0)).map_err(|_| refused(400, "Invalid request"))
    }
}

fn refused(status: u16, why: impl Into<String>) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
    (status, Json(json!({ "error": why.into() }))).into_response()
}

/// A service of the member's, for someone with a permission.
async fn service(app: &App, me: &Member, id: &str, needs: Option<Permission>) -> Result<Service> {
    if let Some(p) = needs {
        me.need(p)?;
    }
    Service::find(&app.db, me, id).await
}

async fn health(axum::extract::State(app): axum::extract::State<Shared>) -> Response {
    match sqlx::query("select 1").execute(&app.db).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "ok": false }))).into_response(),
    }
}

/// The address the person comes from, to fill in lists of who may in. None on this machine itself.
async fn visitor(axum::extract::State(app): axum::extract::State<Shared>, _: Member, headers: axum::http::HeaderMap) -> Result<Json<serde_json::Value>> {
    let ip = crate::access::visitor::address(&app, &headers).await;
    let is_here = |ip: &std::net::IpAddr| ip.to_canonical().is_loopback();
    Ok(Json(json!({ "ip": ip.filter(|ip| !is_here(ip)) })))
}
