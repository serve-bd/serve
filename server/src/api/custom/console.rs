//! Shells, commands, files and logs of services and servers. The same checks as in the dashboard.

use std::time::Duration;

use axum::{http::StatusCode, response::IntoResponse};
use bollard::query_parameters::LogsOptionsBuilder;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::{
    api::router::{Done, Req, bad, status},
    common::{
        activity::{self, Entry},
        error::{Error, Result},
    },
    dashboard::Service,
    docker::{
        self,
        console::{self, HOST_SHELL, Target},
        label, removed, terminal,
    },
    files,
    machine::Row,
};

/// A service that this token may run commands in.
async fn service(c: &Req) -> Result<Service> {
    let s = c.service().await?;
    if console::is_refused(&s, &c.me) { Err(status(403, HOST_SHELL)) } else { Ok(s) }
}

async fn target(c: &Req, s: &Service) -> Result<Target> {
    console::pick(&c.app, s, c.body["target"].as_str(), c.body["replica"].as_i64()).await.map_err(|e| status(409, format!("{e:#}")))
}

fn unreachable(e: impl std::fmt::Display) -> Error {
    status(503, format!("The server of this service is unreachable: {e}"))
}

pub async fn targets(c: &Req) -> Done {
    let s = service(c).await?;
    let all = console::targets(&c.app, &s).await.map_err(unreachable)?;
    Ok(json!({ "containers": console::listed(&all) }).into())
}

async fn log(c: &Req, s: &Service, action: &str, message: String) {
    let entry = Entry { action, target: Some(("service", &s.id)), project_id: Some(&s.project_id), message, user_id: Some(&c.auth.user_id), ..Entry::default() };
    activity::log(&c.app.db, entry).await;
}

pub async fn exec(c: &Req) -> Done {
    let s = service(c).await?;
    let command = c.body["command"].as_str().unwrap_or_default().trim().to_owned();
    if command.is_empty() {
        return Err(bad("body.command: Enter a command"));
    }
    let t = target(c, &s).await?;
    let seconds = c.body["timeoutSeconds"].as_u64().unwrap_or(900);
    log(c, &s, "service.exec", format!("Ran `{}` in {}", console::short(&command), s.name)).await;
    if c.body["json"] != true {
        return Ok(console::stream(t, command, seconds).into());
    }
    Ok(console::run(&t, &command, seconds).await.map_err(|e| status(502, format!("Could not run the command: {e:#}")))?.into())
}

/* Terminals */

fn size(c: &Req) -> (u16, u16) {
    terminal::size(c.body["cols"].as_f64().unwrap_or(80.0), c.body["rows"].as_f64().unwrap_or(24.0))
}

fn command(c: &Req) -> Option<&str> {
    c.body["command"].as_str().map(str::trim).filter(|t| !t.is_empty())
}

pub async fn open(c: &Req) -> Done {
    let s = service(c).await?;
    let t = target(c, &s).await?;
    let open = terminal::of_container(&t.machine, &c.auth.user_id, format!("service:{}", s.id), &t.id, command(c), size(c)).await;
    let session = open.map_err(|e| status(502, format!("Could not start a shell: {e:#}")))?;
    let said = command(c).map_or_else(|| format!("Opened a terminal in {}", s.name), |t| format!("Ran `{}` in {}", console::short(t), s.name));
    log(c, &s, "service.terminal", said).await;
    Ok(json!({ "id": session.id, "container": t.name }).into())
}

async fn managed(c: &Req) -> Result<Row> {
    let row = Row::find(&c.app.db, c.param("serverId")).await?.ok_or_else(|| Error::not_found("Server"))?;
    if row.managed_by(&c.me) { Ok(row) } else { Err(status(403, "Only admins who manage this server can open a shell on it.")) }
}

pub async fn open_on_server(c: &Req) -> Done {
    let row = managed(c).await?;
    let open = terminal::of_server(&c.app, &c.auth.user_id, &row.id, command(c), size(c)).await;
    let session = open.map_err(|e| status(502, format!("Could not start a shell on {}: {e:#}", row.name)))?;
    let place = if row.is_local { "the host" } else { &row.name };
    let message = match command(c) {
        Some(t) => format!("Ran `{}` on {place}", console::short(t)),
        None if row.is_local => "Opened a host terminal".into(),
        None => format!("Opened a terminal on {place}"),
    };
    activity::log(&c.app.db, Entry { action: "server.terminal", organization_id: Some(&c.me.org.id), message, user_id: Some(&c.auth.user_id), ..Entry::default() }).await;
    Ok(json!({ "id": session.id, "server": row.name }).into())
}

/// An open shell of this person. Each request asks again whether they may: that can change while it is open.
async fn session(c: &Req) -> Result<std::sync::Arc<terminal::Session>> {
    let ended = || status(404, "Session ended");
    let of_server = !c.param("serverId").is_empty();
    let scope = if of_server { terminal::host_scope(c.param("serverId")) } else { format!("service:{}", c.param("serviceId")) };
    let s = terminal::find(c.param("sessionId"), &c.auth.user_id, &scope).ok_or_else(ended)?;
    let may = if of_server { managed(c).await.is_ok() } else { service(c).await.is_ok() };
    if !may {
        terminal::close(&s.id);
        return Err(ended());
    }
    Ok(s)
}

pub async fn output(c: &Req) -> Done {
    let last = c.headers.get("last-event-id").and_then(|v| v.to_str().ok()?.parse().ok());
    Ok(session(c).await?.events(last.or(c.query["since"].as_u64()).unwrap_or(0)).into())
}

pub async fn input(c: &Req) -> Done {
    let s = session(c).await?;
    if c.body["type"] == "input" {
        s.write(c.body["data"].as_str().unwrap_or_default());
    } else {
        s.resize(c.body["cols"].as_f64().unwrap_or(80.0), c.body["rows"].as_f64().unwrap_or(24.0));
    }
    Ok(StatusCode::NO_CONTENT.into_response().into())
}

pub async fn close(c: &Req) -> Done {
    if let Ok(s) = session(c).await {
        terminal::close(&s.id);
    }
    Ok(StatusCode::NO_CONTENT.into_response().into())
}

/* Files */

impl From<files::Failed> for Error {
    fn from(e: files::Failed) -> Self {
        status(e.status(), e.message)
    }
}

async fn place(c: &Req) -> Result<files::Target> {
    if !c.param("serverId").is_empty() {
        return Ok(files::of_server(&c.app, &c.me, c.param("serverId")).await?);
    }
    let s = c.service().await?;
    Ok(files::of_service(&c.app, &c.me, &s, c.query["container"].as_str(), c.query["replica"].as_i64()).await?)
}

fn path(c: &Req) -> &str {
    c.query["path"].as_str().unwrap_or("/")
}

pub async fn files(c: &Req) -> Done {
    Ok(files::http::listed(&place(c).await?, path(c)).await.map_err(Error::from)?.into())
}

pub async fn change_files(c: &Req) -> Done {
    let change = serde_json::from_value(c.body.clone()).map_err(|_| bad("body: Use op mkdir, move or delete."))?;
    if matches!(change, files::http::Change::Save { .. }) {
        return Err(bad("body.op: Use mkdir, move or delete. PUT …/files/content writes a file."));
    }
    Ok(files::http::change(&place(c).await?, change).await.map_err(Error::from)?.into())
}

pub async fn download(c: &Req) -> Done {
    Ok(files::http::download(&place(c).await?, path(c), &[]).await.map_err(Error::from)?.into())
}

pub async fn upload(c: &Req) -> Done {
    let t = place(c).await?;
    Ok(files::http::upload(&t, path(c), c.take_file(), c.asks("replace"), c.asks("extract")).await.map_err(Error::from)?.into())
}

/* Containers and logs */

pub async fn containers(c: &Req) -> Done {
    let s = c.service().await?;
    let m = c.app.machine(&s.server_id).await.map_err(|e| unreachable(format!("{e:#}")))?;
    let all = docker::of_service(&m.docker, &s.id, true).await.map_err(|e| unreachable(docker::reason(&e)))?;
    let shown: Vec<Value> = all
        .into_iter()
        .map(|x| {
            let labels = x.labels.unwrap_or_default();
            json!({
                "id": x.id.unwrap_or_default().chars().take(12).collect::<String>(),
                "name": x.names.as_ref().and_then(|n| n.first()).map(|n| n.trim_start_matches('/')),
                "image": x.image,
                "state": x.state.map(|s| s.to_string()),
                "status": x.status,
                "deploymentId": labels.get(label::DEPLOYMENT),
                "composeService": labels.get("com.docker.compose.service"),
                "createdAt": DateTime::from_timestamp(x.created.unwrap_or(0), 0).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
            })
        })
        .collect();
    Ok(json!({ "containers": shown }).into())
}

/// Since when: an RFC 3339 time, or seconds.
pub fn since(text: &str) -> Option<DateTime<Utc>> {
    let t = text.trim();
    if t.starts_with(|c: char| c.is_ascii_digit()) && t.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        let (seconds, part) = t.split_once('.').unwrap_or((t, ""));
        return DateTime::from_timestamp(seconds.parse().ok()?, format!("{part:0<9}").get(..9)?.parse().ok()?);
    }
    DateTime::parse_from_rfc3339(t).ok().map(|t| t.to_utc())
}

/// Lines with their time in front, not those before `from`: Docker is asked for whole seconds only.
fn lines_since(text: &str, from: Option<DateTime<Utc>>) -> Vec<&str> {
    let is_new = |l: &&str| from.is_none_or(|f| l.split(' ').next().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).is_none_or(|t| t >= f));
    text.split('\n').filter(|l| !l.is_empty()).filter(is_new).collect()
}

pub async fn logs(c: &Req) -> Done {
    let s = c.service().await?;
    let from = match c.query["since"].as_str() {
        Some(t) => Some(since(t).ok_or_else(|| bad("query.since: Use an RFC 3339 time or Unix seconds"))?),
        None => None,
    };
    let m = c.app.machine(&s.server_id).await.map_err(|e| unreachable(format!("{e:#}")))?;
    let all = docker::of_service(&m.docker, &s.id, true).await.map_err(|e| unreachable(docker::reason(&e)))?;
    let wanted = c.query["container"].as_str().filter(|w| !w.is_empty());
    let mut out = Vec::new();
    for x in all {
        let (labels, id) = (x.labels.unwrap_or_default(), x.id.unwrap_or_default());
        let current = s.r#type != "app" || s.current_deployment_id.is_none() || labels.get(label::DEPLOYMENT) == s.current_deployment_id.as_ref();
        let picked = wanted.is_none_or(|w| labels.get("com.docker.compose.service").is_some_and(|n| n == w) || id.starts_with(w));
        if !current || !picked {
            continue;
        }
        let tail = c.query["tail"].as_i64().unwrap_or(200).to_string();
        let mut options = LogsOptionsBuilder::default().stdout(true).stderr(true).timestamps(true).tail(&tail);
        if let Some(from) = from {
            options = options.since(i32::try_from(from.timestamp()).unwrap_or(i32::MAX));
        }
        let mut parts = m.docker.logs(&id, Some(options.build()));
        let mut text = Vec::new();
        let read = async {
            while let Some(Ok(p)) = parts.next().await {
                text.extend_from_slice(&p.into_bytes());
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(30), read).await;
        let text = String::from_utf8_lossy(&text);
        out.push(json!({
            "id": &id[..12.min(id.len())],
            "name": x.names.as_ref().and_then(|n| n.first()).map_or(&id[..12.min(id.len())], |n| n.trim_start_matches('/')),
            "state": x.state.map(|s| s.to_string()),
            "lines": lines_since(&text, from),
        }));
    }
    Ok(json!({ "containers": out }).into())
}

pub async fn removed_logs(c: &Req) -> Done {
    let s = c.service().await?;
    let all = removed::list(&c.app.db, &s.id).await?;
    let wanted = c.query["container"].as_str().filter(|w| !w.is_empty());
    let chosen = match wanted {
        None => all.first(),
        Some(w) => {
            let is = |r: &&Value| r["id"] == w || (w.len() >= 12 && r["containerId"].as_str().is_some_and(|i| i.starts_with(w)));
            Some(all.iter().find(is).ok_or_else(|| status(404, "No logs are kept for that container."))?)
        }
    };
    let id = chosen.and_then(|r| r["id"].as_str());
    let text = match id {
        Some(id) => removed::logs(&c.app.db, &s.id, id).await?.unwrap_or_default(),
        None => String::new(),
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    let tail = c.query["tail"].as_u64().unwrap_or(200) as usize;
    Ok(json!({ "containers": all, "container": id, "lines": &lines[lines.len().saturating_sub(tail)..] }).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(since("1700000000.25").unwrap().timestamp_subsec_millis(), 250);
        assert_eq!(since("2027-01-01T00:00:00.123456789Z").unwrap().timestamp_subsec_nanos(), 123_456_789);
        assert!(since("yesterday").is_none() && since("2027-01-01").is_none());
        let text = "2027-01-01T00:00:00.1Z a\n2027-01-01T00:00:00.3Z b\n\nno time\n";
        assert_eq!(lines_since(text, since("2027-01-01T00:00:00.2Z")), ["2027-01-01T00:00:00.3Z b", "no time"]);
    }
}
