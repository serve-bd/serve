//! The console of a service, and the terminals of services and servers.

use std::sync::Arc;

use axum::{
    Json,
    extract::{FromRequestParts, Path, RawPathParams, State},
    http::{HeaderMap, StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Query, refused, service};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    common::{
        activity::{self, Entry},
        error::{Error, Result},
    },
    dashboard::Service,
    docker::{
        console::{self, HOST_SHELL, Target},
        terminal::{self, Session},
    },
    servers,
};

async fn log(app: &Shared, me: &Member, s: &Service, action: &str, message: String) {
    let entry = Entry { action, target: Some(("service", &s.id)), project_id: Some(&s.project_id), message, user_id: Some(&me.user.id), ..Entry::default() };
    activity::log(&app.db, entry).await;
}

/* The console */

pub async fn targets(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Response> {
    let s = service(&app, &me, &id, Some(Permission::ConsoleAccess)).await?;
    Ok(match console::targets(&app, &s).await {
        Ok(all) => {
            let shown: Vec<Value> = all.iter().map(|t| json!({ "name": t.name, "composeService": t.compose_service, "key": t.key, "server": t.server })).collect();
            Json(json!({ "targets": shown })).into_response()
        }
        Err(e) => refused(503, format!("{e:#}")),
    })
}

/// Where a command of this person may run.
async fn place(app: &Shared, me: &Member, id: &str, target: Option<&str>) -> Result<(Service, Target)> {
    let s = service(app, me, id, Some(Permission::ConsoleAccess)).await?;
    if console::is_refused(&s, me) {
        return Err(Error::Status(StatusCode::FORBIDDEN, HOST_SHELL.into()));
    }
    let t = console::pick(app, &s, target, None).await.map_err(|e| Error::Status(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok((s, t))
}

#[derive(Deserialize)]
pub struct Command {
    command: String,
    target: Option<String>,
}

pub async fn exec(State(app): State<Shared>, me: Member, Path(id): Path<String>, Json(c): Json<Command>) -> Result<Response> {
    let command = c.command.trim();
    if command.is_empty() || command.len() > 4000 {
        return Ok(refused(400, "Enter a command"));
    }
    let (s, t) = place(&app, &me, &id, c.target.as_deref()).await?;
    log(&app, &me, &s, "service.exec", format!("Ran `{}` in {}", console::short(command), s.name)).await;
    Ok(console::stream(t, command.to_owned(), 900))
}

/* Terminals */

#[derive(Deserialize)]
pub struct Open {
    target: Option<String>,
    cols: Option<f64>,
    rows: Option<f64>,
}

impl Open {
    fn size(&self) -> (u16, u16) {
        terminal::size(self.cols.unwrap_or(80.0), self.rows.unwrap_or(24.0))
    }
}

pub async fn open(State(app): State<Shared>, me: Member, Path(id): Path<String>, Json(o): Json<Open>) -> Result<Response> {
    let (s, t) = place(&app, &me, &id, o.target.as_deref()).await?;
    let open = terminal::of_container(&t.machine, &me.user.id, format!("service:{}", s.id), &t.id, None, o.size()).await;
    let session = match open {
        Ok(s) => s,
        Err(e) => return Ok(refused(500, format!("Could not start a shell: {e:#}"))),
    };
    log(&app, &me, &s, "service.terminal", format!("Opened a terminal in {}", s.name)).await;
    Ok(Json(json!({ "id": session.id, "container": t.name })).into_response())
}

pub async fn open_on_server(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<String>, Json(o): Json<Open>) -> Result<Response> {
    let (me, row) = servers::managed(&app, &headers, &id).await?;
    let session = match terminal::of_server(&app, &me.user.id, &row.id, None, o.size()).await {
        Ok(s) => s,
        Err(e) => return Ok(refused(500, format!("Could not start a shell: {e:#}"))),
    };
    let message = if row.is_local { "Opened a host terminal".into() } else { format!("Opened a terminal on {}", row.name) };
    activity::log(&app.db, Entry { action: "server.terminal", organization_id: Some(&me.org.id), message, user_id: Some(&me.user.id), ..Entry::default() }).await;
    let name = match app.machine(&row.id).await {
        Ok(m) if row.is_local => m.docker.info().await.ok().and_then(|i| i.name),
        _ => None,
    };
    Ok(Json(json!({ "id": session.id, "container": name.unwrap_or(row.name) })).into_response())
}

/// An open shell of the one who asks. Each time it is asked again whether they may: that can change while it is open.
pub struct Own(Arc<Session>);

impl FromRequestParts<Shared> for Own {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> std::result::Result<Self, Response> {
        let ended = || refused(404, "Session ended");
        let of_server = parts.uri.path().starts_with("/api/servers/");
        let params = RawPathParams::from_request_parts(parts, app).await.map_err(|_| ended())?;
        let get = |name: &str| params.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_owned()).unwrap_or_default();
        let (id, session) = (get("id"), get("session"));
        let me = Member::from_request_parts(parts, app).await.map_err(IntoResponse::into_response)?;
        let scope = if of_server { terminal::host_scope(&id) } else { format!("service:{id}") };
        let s = terminal::find(&session, &me.user.id, &scope).ok_or_else(ended)?;
        let may = if of_server {
            servers::managed(app, &parts.headers, &id).await.is_ok()
        } else {
            service(app, &me, &id, Some(Permission::ConsoleAccess)).await.is_ok_and(|s| !console::is_refused(&s, &me))
        };
        if !may {
            terminal::close(&s.id);
            return Err(ended());
        }
        Ok(Self(s))
    }
}

#[derive(Deserialize)]
pub struct Since {
    since: Option<String>,
}

pub async fn output(Own(s): Own, headers: HeaderMap, Query(q): Query<Since>) -> Response {
    // A browser that connects again on its own says what it got last.
    let last = headers.get("last-event-id").and_then(|v| v.to_str().ok()).or(q.since.as_deref()).and_then(|v| v.parse().ok());
    s.events(last.unwrap_or(0))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Input {
    Input { data: String },
    Resize { cols: f64, rows: f64 },
}

pub async fn input(Own(s): Own, Json(i): Json<Input>) -> StatusCode {
    match i {
        Input::Input { data } => s.write(&data),
        Input::Resize { cols, rows } => s.resize(cols, rows),
    }
    StatusCode::NO_CONTENT
}

pub async fn close(own: std::result::Result<Own, Response>) -> StatusCode {
    if let Ok(Own(s)) = own {
        terminal::close(&s.id);
    }
    StatusCode::NO_CONTENT
}
