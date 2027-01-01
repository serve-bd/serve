//! Commands in a service's containers, for the dashboard and the API: who may run them, where, and how the output
//! comes back.

use std::{sync::Arc, time::Duration};

use anyhow::{anyhow, bail};
use axum::{body::Bytes, response::Response};
use futures_util::{StreamExt, future::join_all, stream};
use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{
    App,
    access::session::Member,
    common::sse,
    dashboard::Service,
    docker::{
        self,
        exec::{self, How},
        label,
    },
    machine::Machine,
};

pub const HOST_SHELL: &str = "This service has host-level access: only admins of the Root organization can run commands in it.";

/// With paths of the host or privileges, a shell there is close to one on the host.
pub fn is_refused(s: &Service, me: &Member) -> bool {
    s.has_host_access() && !me.is_instance_admin
}

/// A running container.
pub struct Target {
    pub id: String,
    pub name: String,
    pub compose_service: Option<String>,
    /// What picks it. Names come again on each server, so those of other servers have the server in front.
    pub key: String,
    /// Another server than the service's own: its name.
    pub server: Option<String>,
    pub machine: Arc<Machine>,
}

/// The number that a container's name ends with: web-1a2b3c-2 is the second replica.
pub fn replica_of(name: &str) -> Option<i64> {
    let (_, n) = name.rsplit_once('-')?;
    n.parse().ok().filter(|_| n.bytes().all(|b| b.is_ascii_digit()))
}

pub async fn targets(app: &App, s: &Service) -> anyhow::Result<Vec<Target>> {
    let is_app = s.r#type == "app";
    let found = async |server_id: &str, own: bool| -> anyhow::Result<Vec<Target>> {
        let m = app.machine(server_id).await?;
        let list = docker::of_service(&m.docker, &s.id, false).await.map_err(|e| anyhow!(docker::reason(&e)))?;
        let mut out = Vec::new();
        for c in list {
            let labels = c.labels.unwrap_or_default();
            let is_current = !is_app || s.current_deployment_id.is_none() || labels.get(label::DEPLOYMENT) == s.current_deployment_id.as_ref();
            if !is_current || (!own && labels.get(label::KIND).is_some_and(|k| k == "predeploy")) {
                continue;
            }
            let id = c.id.unwrap_or_default();
            let name = c.names.and_then(|n| n.first().map(|n| n.trim_start_matches('/').to_owned())).unwrap_or_else(|| id.chars().take(12).collect());
            let compose_service = labels.get("com.docker.compose.service").filter(|_| own).cloned();
            let key = if own { compose_service.clone().unwrap_or_else(|| name.clone()) } else { format!("{server_id}:{name}") };
            out.push(Target { id, name, compose_service, key, server: (!own).then(|| m.row.name.clone()), machine: m.clone() });
        }
        Ok(out)
    };
    let mut all = found(&s.server_id, true).await?;
    if is_app {
        let more: Vec<String> = s.servers().into_iter().skip(1).collect();
        // Another server that cannot be reached has nothing to offer.
        all.extend(join_all(more.iter().map(|id| found(id, false))).await.into_iter().flat_map(Result::unwrap_or_default));
    }
    Ok(all)
}

/// The container to run in: a key, a part of a stack, a name or the start of an id; else the first. `replica`: the one
/// with this number.
pub async fn pick(app: &App, s: &Service, target: Option<&str>, replica: Option<i64>) -> anyhow::Result<Target> {
    let mut all = targets(app, s).await?;
    if all.is_empty() {
        bail!("No running container. Deploy or start the service first.");
    }
    let target = target.filter(|t| !t.is_empty());
    let named = |t: &Target, w: &str| t.compose_service.as_deref() == Some(w) || t.name == w || t.id.starts_with(w);
    let none = |w: &str| anyhow!("No running container matches \"{w}\".");
    let Some(replica) = replica else {
        let at = match target {
            None => Some(0),
            Some(w) => all.iter().position(|t| t.key == w).or_else(|| all.iter().position(|t| t.server.is_none() && named(t, w))),
        };
        return at.map(|i| all.swap_remove(i)).ok_or_else(|| none(target.unwrap_or_default()));
    };
    if let Some(w) = target {
        all.retain(|t| named(t, w));
        if all.is_empty() {
            return Err(none(w));
        }
    }
    // One alone, like a database, is the first whatever its name.
    let at = all.iter().position(|t| replica_of(&t.name) == Some(replica)).or_else(|| (replica == 1 && all.len() == 1).then_some(0));
    if let Some(i) = at {
        return Ok(all.swap_remove(i));
    }
    let mut running: Vec<i64> = all.iter().filter_map(|t| replica_of(&t.name)).collect();
    running.sort_unstable();
    running.dedup();
    let list = running.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    bail!("There is no running replica {replica}.{}", if list.is_empty() { list } else { format!(" Running: {list}.") })
}

/// The most that an answer in one piece has: the end, where errors are.
const WHOLE: usize = 64 * 1024;

/// Runs a command to its end and gives all at once.
pub async fn run(t: &Target, command: &str, seconds: u64) -> anyhow::Result<Value> {
    let how = How { limit: Some(Duration::from_secs(seconds)), keep: 16 << 20, ..How::default() };
    let out = exec::run_with(&t.machine.docker, &t.id, command, how).await?;
    let start = out.text.len().saturating_sub(WHOLE);
    let start = (start..).find(|i| out.text.is_char_boundary(*i)).unwrap_or(0);
    Ok(json!({ "exitCode": out.code, "timedOut": out.timed_out, "truncated": start > 0, "output": &out.text[start..] }))
}

/// Runs a command and sends its output as it is written. The last line is a zero byte and the code. It is stopped when
/// nobody reads any more.
pub fn stream(t: Target, command: String, seconds: u64) -> Response {
    let (send, receive) = mpsc::channel::<Bytes>(64);
    let work = async move {
        let (raw, mut parts) = mpsc::channel::<Vec<u8>>(64);
        let how = How { limit: Some(Duration::from_secs(seconds)), parts: Some(raw), keep: 1, ..How::default() };
        let run = exec::run_with(&t.machine.docker, &t.id, &command, how);
        let hand_on = async {
            while let Some(part) = parts.recv().await {
                if send.send(part.into()).await.is_err() {
                    return;
                }
            }
        };
        let end = match tokio::join!(run, hand_on).0 {
            Ok(out) => format!("\n\0{}", out.code),
            Err(e) => format!("{e:#}\n\x001"),
        };
        let _ = send.send(end.into()).await;
    };
    // The work is a part of the answer: when that is dropped, so is the command.
    let work = stream::once(work).filter_map(async |()| None);
    sse::text(stream::select(work, sse::receiver(receive).map(Ok)))
}

/// A mark at the end of a name is a replica: for lists of containers.
pub fn listed(all: &[Target]) -> Vec<Value> {
    all.iter().map(|t| json!({ "id": t.id.chars().take(12).collect::<String>(), "name": t.name, "composeService": t.compose_service, "replica": replica_of(&t.name) })).collect()
}

/// Cut for a line of the activity log.
pub fn short(command: &str) -> String {
    static SPACE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| Regex::new(r"[\r\n]+").expect("the pattern is valid"));
    SPACE.replace_all(command, " ").chars().take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replicas() {
        assert_eq!((replica_of("web-1a2b3c-2"), replica_of("db"), replica_of("a-b"), replica_of("x-+1")), (Some(2), None, None, None));
        assert_eq!(short("a\nb"), "a b");
    }
}
