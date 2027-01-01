//! What a machine asks while it joins. The secret in the path is all it shows: it works once, for a day, and only its
//! mark is kept.

use std::collections::HashMap;

use axum::{
    Form, Router,
    extract::{Path, State, rejection::FormRejection},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};

use super::join::{self, Refused, USED};
use crate::{Shared, common::error::Result, monitoring::agent, tailscale::join as tailnet};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/servers/join/{token}", get(tunnel_script).post(tunnel_join))
        .route("/api/servers/join/tailscale/{token}", get(tailnet_script).post(tailnet_join))
        .route("/api/agent/metrics", axum::routing::post(agent::push).layer(axum::extract::DefaultBodyLimit::max(agent::MOST)))
}

fn script(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/x-shellscript; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], body).into_response()
}

fn plain(answer: std::result::Result<String, Refused>) -> Response {
    let (status, text) = match answer {
        Ok(text) => (StatusCode::OK, text),
        Err((status, text)) => (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST), text),
    };
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], format!("{}\n", text.trim())).into_response()
}

/// The script, which asks again at the address it came from. A command that is over says so.
async fn load(app: &Shared, way: &str, token: &str, headers: &HeaderMap, uri: &Uri, write: fn(&str, &str) -> String) -> Result<Response> {
    let user: Option<String> = match join::server_of(app, way, token).await? {
        Some(id) => {
            let sql = "select username from server where id = $1 and ($2 = 'tunnel' or (owner_organization_id is null and not is_local))";
            sqlx::query_scalar(sql).bind(id).bind(way).fetch_optional(&app.db).await?
        }
        None => None,
    };
    let Some(user) = user else { return Ok(script(format!("#!/bin/sh\necho \"{USED}\" >&2\nexit 1\n"))) };
    let first = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(|v| v.split(',').next().unwrap_or_default().trim().to_owned());
    let host = first("x-forwarded-host").or_else(|| first("host")).unwrap_or_default();
    let scheme = if first("x-forwarded-proto").as_deref() == Some("https") { "https" } else { "http" };
    Ok(script(write(&format!("{scheme}://{host}{}", uri.path()), &user)))
}

async fn tunnel_script(State(app): State<Shared>, Path(token): Path<String>, headers: HeaderMap, uri: Uri) -> Result<Response> {
    load(&app, "tunnel", &token, &headers, &uri, join::script).await
}

async fn tailnet_script(State(app): State<Shared>, Path(token): Path<String>, headers: HeaderMap, uri: Uri) -> Result<Response> {
    load(&app, "tailscale", &token, &headers, &uri, tailnet::script).await
}

type Fields = std::result::Result<Form<HashMap<String, String>>, FormRejection>;

fn field(form: &Fields) -> impl Fn(&str) -> String {
    let all = form.as_ref().map(|Form(f)| f.clone()).unwrap_or_default();
    move |name| all.get(name).map(|v| v.trim().to_owned()).unwrap_or_default()
}

fn answer(done: anyhow::Result<std::result::Result<String, Refused>>) -> Response {
    plain(done.unwrap_or_else(|e| {
        tracing::error!("A server that joins: {e:#}");
        Err((500, "Serve could not finish this step. Check the dashboard's logs.".into()))
    }))
}

async fn tunnel_join(State(app): State<Shared>, Path(token): Path<String>, form: Fields) -> Response {
    let get = field(&form);
    answer(join::register(&app, &token, &get("publicKey"), &get("hostname")).await)
}

async fn tailnet_join(State(app): State<Shared>, Path(token): Path<String>, form: Fields) -> Response {
    answer(tailnet::step(&app, &token, field(&form)).await)
}
