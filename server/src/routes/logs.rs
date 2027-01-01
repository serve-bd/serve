//! Logs as they are written.

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
    response::{Response, sse::Event},
};
use bollard::{container::LogOutput, models::ContainerSummary, query_parameters::LogsOptionsBuilder};
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, future::join_all, stream, stream::FuturesUnordered};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;
use tokio::sync::mpsc;

use super::Query;
use crate::{
    Shared,
    access::{
        permissions::Permission,
        session::{self, Member},
    },
    api::iso_opt,
    common::{
        error::{Error, Result},
        sse,
    },
    dashboard::Service,
    databases::addons,
    docker::label,
    machine::Machine,
};

const SOON: Duration = Duration::from_secs(10);
const LATER: Duration = Duration::from_secs(60);

/* Of a service */

#[derive(Deserialize)]
pub struct Asked {
    tail: Option<String>,
    /// The page has lines already, and comes back.
    resume: Option<String>,
    /// The last line that it has of each container: id:time,…
    since: Option<String>,
    /// One part of it: a service of a stack, a replica's number, a database's pooler or replica.
    container: Option<String>,
}

struct Found {
    c: ContainerSummary,
    machine: Arc<Machine>,
}

impl Found {
    fn label(&self, key: &str) -> Option<&str> {
        self.c.labels.as_ref()?.get(key).map(String::as_str)
    }

    fn name(&self) -> &str {
        self.c.names.as_ref().and_then(|n| n.first()).map_or("", |n| n.trim_start_matches('/'))
    }

    /// The number that an app's container ends with.
    fn replica(&self) -> &str {
        self.name().rsplit('-').next().unwrap_or_default()
    }

    fn short_id(&self) -> &str {
        self.c.id.as_deref().map_or("", |i| i.get(..12).unwrap_or(i))
    }

    fn state(&self) -> String {
        self.c.state.map(|s| s.to_string()).unwrap_or_default()
    }
}

/// The containers to follow, and servers that did not answer.
async fn find(app: &Shared, s: &Service, only: Option<&str>) -> anyhow::Result<(Vec<Found>, Vec<String>)> {
    let on = s.servers();
    let list = async |id: &str| -> anyhow::Result<Vec<Found>> {
        let machine = app.machine(id).await?;
        let all = crate::docker::of_service(&machine.docker, &s.id, true).await.map_err(|e| anyhow::anyhow!(crate::docker::reason(&e)))?;
        Ok(all.into_iter().map(|c| Found { c, machine: machine.clone() }).collect())
    };
    let is_current = |f: &Found| f.label(label::DEPLOYMENT) == s.current_deployment_id.as_deref();
    if s.r#type != "app" || on.len() < 2 {
        // A replica of a database may be on another server.
        let replica = only.filter(|_| s.is_database()).and_then(|o| o.strip_prefix("replica-"));
        let at = replica.and_then(|id| addons::instances(s).into_iter().find(|r| r.id == id)).map_or_else(|| s.server_id.clone(), |r| r.server_id);
        let mut all = list(&at).await?;
        if s.r#type == "app" && s.current_deployment_id.is_some() {
            all.retain(is_current);
        }
        return Ok((all, Vec::new()));
    }
    let (mut all, mut lost) = (Vec::new(), Vec::new());
    for (i, (id, found)) in on.iter().zip(join_all(on.iter().map(|id| list(id))).await).enumerate() {
        let Ok(found) = found else {
            lost.push(id.clone());
            continue;
        };
        let (now, before): (Vec<_>, Vec<_>) = found.into_iter().filter(|f| f.label(label::KIND).is_none_or(|k| k == "app")).partition(is_current);
        // One whose deploy failed still has an older version.
        all.extend(if i == 0 || !now.is_empty() { now } else { before.into_iter().filter(|f| f.state() == "running").collect() });
    }
    anyhow::ensure!(lost.len() < on.len(), "no server answered");
    Ok((all, lost))
}

fn time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|t| t.to_utc())
}

fn event(name: &str, data: &Value) -> Event {
    Event::default().event(name).data(data.to_string())
}

/// Sends the lines of one container until its log ends. True: it ran, so the page has to ask again for those that run
/// then.
async fn follow(f: &Found, name: Option<String>, after: Option<DateTime<Utc>>, tail: &str, to: &mpsc::Sender<Event>) -> bool {
    let id = f.short_id();
    let mut options = LogsOptionsBuilder::default().follow(true).stdout(true).stderr(true).timestamps(true);
    options = match after {
        // Whole seconds: lines of that second that the page has are left out below.
        Some(t) => options.since(i32::try_from(t.timestamp()).unwrap_or(0)),
        None => options.tail(tail),
    };
    let mut parts = f.machine.docker.logs(f.c.id.as_deref().unwrap_or_default(), Some(options.build())).ready_chunks(500);
    let mut open = [Vec::new(), Vec::new()];
    while let Some(some) = parts.next().await {
        let mut lines = Vec::new();
        for part in some {
            let (i, bytes) = match part {
                Ok(LogOutput::StdErr { message }) => (1, message),
                Ok(p) => (0, p.into_bytes()),
                Err(e) => {
                    let _ = to.send(event("info", &json!({ "message": format!("Could not read {}: {}", f.name(), crate::docker::reason(&e)) }))).await;
                    continue;
                }
            };
            open[i].extend_from_slice(&bytes);
            while let Some(end) = open[i].iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = open[i].drain(..=end).collect();
                let line = String::from_utf8_lossy(&line[..end]);
                if line.is_empty() {
                    continue;
                }
                let (t, m) = line.split_once(' ').unwrap_or((&line, ""));
                if after.is_none_or(|a| time(t).is_none_or(|t| t > a)) {
                    lines.push(json!({ "c": id, "t": t, "m": m, "s": name, "e": i == 1 }));
                }
            }
        }
        if !lines.is_empty() && to.send(event("logs", &json!(lines))).await.is_err() {
            return true;
        }
    }
    let state = f.state();
    if state == "running" {
        let _ = to.send(event("info", &json!({ "message": format!("{} stopped streaming", name.as_deref().unwrap_or("container")) }))).await;
    }
    matches!(state.as_str(), "running" | "restarting")
}

pub async fn stream(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<String>, Query(q): Query<Asked>) -> Response {
    // A browser cannot read why a stream was refused, so it is said in the stream.
    let Ok(me) = session::member(&app, &headers).await else { return sse::problem("You are signed out. Sign in again to see the logs.", LATER) };
    if let Err(e) = me.need(Permission::LogsView) {
        return sse::problem(&e.to_string(), LATER);
    }
    let Ok(s) = Service::find(&app.db, &me, &id).await else { return sse::problem("This service no longer exists.", LATER) };
    let tail = q.tail.as_deref().and_then(|t| t.parse::<i64>().ok()).unwrap_or(300).clamp(10, 5000).to_string();
    let resume = q.resume.as_deref() == Some("1");
    let since: HashMap<String, DateTime<Utc>> =
        q.since.as_deref().unwrap_or_default().split(',').filter_map(|p| p.split_once(':')).filter_map(|(id, t)| Some((id.to_owned(), time(t)?))).collect();
    let only = q.container.filter(|c| !c.is_empty());
    let (mut all, lost) = match find(&app, &s, only.as_deref()).await {
        Ok(found) => found,
        Err(e) => return sse::problem(&format!("The server of this service cannot be reached: {e:#}"), SOON),
    };
    let several = s.r#type == "app" && s.servers().len() > 1;
    if let Some(only) = &only {
        all.retain(|f| match s.r#type.as_str() {
            "database" => f.label(label::KIND) == Some(only),
            "app" if f.label("com.docker.compose.service").is_none() => *only == if several { format!("{}:{}", f.machine.row.id, f.replica()) } else { f.replica().to_owned() },
            _ => f.label("com.docker.compose.service") == Some(only),
        });
    }
    let (to, from) = mpsc::channel::<Event>(64);
    let work = async move {
        if !lost.is_empty() && !resume {
            let names: Vec<String> = sqlx::query_scalar("select name from server where id = any($1)").bind(&lost).fetch_all(&app.db).await.unwrap_or_default();
            let _ = to.send(event("info", &json!({ "message": format!("Not showing {}: the server cannot be reached.", names.join(", ")) }))).await;
        }
        if all.is_empty() {
            // Said once: one that comes back hears nothing while there is nothing to show.
            if !resume {
                let message = only.map_or_else(|| "No containers are running for this service.".to_owned(), |o| format!("No container is running for {o}."));
                let _ = to.send(event("info", &json!({ "message": message }))).await;
            }
            return tokio::time::sleep(Duration::from_secs(15)).await;
        }
        let many = all.len() > 1;
        let (to, tail) = (&to, &tail);
        let mut open: FuturesUnordered<_> = all
            .iter()
            .map(|f| {
                let name = match f.label("com.docker.compose.service") {
                    Some(name) => Some(name.to_owned()),
                    None if several => Some(format!("{} · {}", f.machine.row.name, f.replica())),
                    None => many.then(|| f.replica().to_owned()),
                };
                follow(f, name, since.get(f.short_id()).copied(), tail, to)
            })
            .collect();
        while let Some(ended) = open.next().await {
            if ended {
                return;
            }
        }
        // Those of containers that had stopped before stay as they are.
        std::future::pending::<()>().await;
    };
    let work = stream::once(work).filter_map(async |()| None);
    sse::events(stream::select(work, sse::receiver(from)), sse::loud_ping())
}

/* Of a deployment */

#[derive(Deserialize)]
pub struct From {
    offset: Option<String>,
}

/// What was added to its log after so many characters.
pub async fn of_deployment(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<From>) -> Result<Json<Value>> {
    #[derive(FromRow, serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        #[serde(skip)]
        service_id: String,
        status: String,
        error: Option<String>,
        #[serde(serialize_with = "iso_opt")]
        started_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso_opt")]
        finished_at: Option<DateTime<Utc>>,
        targets: Option<Value>,
        registry_image: Option<String>,
        chunk: String,
        #[sqlx(rename = "length")]
        offset: i32,
        #[sqlx(default)]
        reset: bool,
    }
    me.need(Permission::LogsView)?;
    let from = q.offset.and_then(|o| o.parse::<f64>().ok()).unwrap_or(0.0).clamp(0.0, 2e9) as i32;
    let row: Option<Row> = sqlx::query_as(
        "select service_id, status, error, started_at, finished_at, targets, registry_image, substring(logs from $2 + 1) as chunk, length(logs) as length from deployment where id = $1",
    )
    .bind(&id)
    .bind(from)
    .fetch_optional(&app.db)
    .await?;
    let gone = || Error::Status(axum::http::StatusCode::NOT_FOUND, "Not found".into());
    let mut row = row.ok_or_else(gone)?;
    Service::find(&app.db, &me, &row.service_id).await.map_err(|_| gone())?;
    // A long log loses its start: then the page begins again.
    if from > row.offset {
        (row.chunk, row.offset, row.reset) = (String::new(), 0, true);
    }
    Ok(Json(json!(row)))
}
