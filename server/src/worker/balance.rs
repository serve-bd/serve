//! Checks the copies of apps on their other servers, from inside the proxy of the app's own server: that is the way
//! that visitors take. A copy is taken out after two failed checks in a row and put back after two good ones, so one
//! lost packet moves nobody. One that was not checked yet counts as up.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use futures_util::{StreamExt, future::join_all};
use regex::Regex;
use serde_json::{Value, json};

use crate::{
    App, Shared,
    deploy::container::accepts,
    docker,
    instance::now_iso,
    machine::Machine,
    proxy::{self, Copy},
};

pub const EVERY: Duration = Duration::from_secs(5);
/// The proxy is written again this often though nothing seems to change: one write that was missed heals.
const AGAIN: Duration = Duration::from_secs(300);
/// A write that failed is tried again after this.
const AFTER_FAILURE: Duration = Duration::from_secs(60);
/// So many apps of a server are checked at once.
const AT_ONCE: usize = 8;

/// Failed and good checks in a row.
type Streak = (u32, u32);

#[derive(Default)]
struct Memory {
    /// By "<service>|<copy>", or "<service>|main".
    streaks: HashMap<String, Streak>,
    /// What each app's proxy was written with last, and when.
    written: HashMap<String, (String, Instant)>,
    wait: HashMap<String, Instant>,
}

static MEMORY: LazyLock<Mutex<Memory>> = LazyLock::new(Mutex::default);

fn memory<T>(f: impl FnOnce(&mut Memory) -> T) -> T {
    f(&mut MEMORY.lock().expect("nothing panics while it is held"))
}

/// Whether it is up now, from what was known and the checks in a row. None: nothing is known yet.
fn decide(known: Option<bool>, (fails, good): Streak) -> Option<bool> {
    match known {
        Some(false) => Some(good >= 2),
        _ if fails >= 2 => Some(false),
        None if good == 0 => None,
        _ => Some(true),
    }
}

/// Counts a check, and gives what is known after it.
fn after(key: &str, known: Option<bool>, ok: bool) -> Option<bool> {
    memory(|m| {
        let s = m.streaks.entry(key.to_owned()).or_default();
        *s = if ok { (0, s.1 + 1) } else { (s.0 + 1, 0) };
        decide(known, *s)
    })
}

/// One check. The path comes from the service's settings, so there is no shell. An error: the proxy itself does not run, which
/// says nothing about the copy.
async fn probe(m: &Machine, host: &str, port: i64, runtime: &Value) -> anyhow::Result<Result<(), String>> {
    static STATUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"HTTP/[\d.]+\s+(\d{3})").expect("the pattern is valid"));
    let path = runtime["healthcheckPath"].as_str().map(str::trim).filter(|p| !p.is_empty()).map(|p| format!("/{}", p.trim_start_matches('/')));
    let (number, url) = (port.to_string(), format!("http://{host}:{port}{}", path.as_deref().unwrap_or_default()));
    let command: Vec<&str> = if path.is_some() { vec!["wget", "-S", "-q", "-T", "3", "-O", "/dev/null", &url] } else { vec!["nc", "-z", "-w", "2", host, &number] };
    let name = m.proxy_container();
    let asked = tokio::time::timeout(Duration::from_millis(4500), docker::exec(&m.docker, &name, &command, &[])).await;
    let (code, said) = match asked {
        Ok(Ok(done)) => done,
        Ok(Err(e)) if e.downcast_ref().and_then(docker::status).is_some_and(|s| matches!(s, 404 | 409)) => return Err(e),
        _ => return Ok(Err(format!("No answer on port {port} within a few seconds."))),
    };
    let Some(path) = path else { return Ok(if code == 0 { Ok(()) } else { Err(format!("Nothing answers on port {port}.")) }) };
    let status: u16 = STATUS.captures_iter(&said).last().and_then(|c| c[1].parse().ok()).unwrap_or(0);
    let ok = accepts(runtime["healthcheckStatus"].as_str().unwrap_or_default(), status);
    Ok(match (ok, status) {
        (true, _) => Ok(()),
        (false, 0) => Err(format!("{path} did not answer on port {port}.")),
        (false, _) => Err(format!("{path} answered {status}.")),
    })
}

fn record(ok: bool, why: Option<&str>) -> Value {
    json!({ "ok": ok, "since": now_iso(), "error": why.filter(|_| !ok) })
}

/// What the proxy would get: it changes when a copy comes, goes, is deployed or goes up or down.
fn signature(copies: &[Copy], own: Option<usize>, state: &Value) -> String {
    let down = |v: &Value| if v["ok"] == false { "down" } else { "up" };
    let mut all: Vec<String> =
        copies.iter().map(|c| format!("{}={}/{}{}/{}", c.id, c.host.as_deref().unwrap_or("-"), u8::from(c.linked), u8::from(c.deployed), down(&state["copies"][&c.id]))).collect();
    all.sort();
    all.extend(own.map(|n| format!("main={}/{}", u8::from(n > 0), down(&state["main"]))));
    all.join(",")
}

/// Checks each copy of each balanced app, saves what changed, and writes the proxies whose targets did.
pub async fn check(app: &Shared) -> anyhow::Result<()> {
    // Only apps that visitors reach through a proxy of Serve: others have nothing to balance.
    let rows: Vec<(String, String, Option<i32>)> = sqlx::query_as(
        "select s.id, s.server_id, (select port from domain where service_id = s.id and port is not null order by created_at, id limit 1) from service s join server v on v.id = s.server_id
         where s.type = 'app' and s.current_deployment_id is not null and s.distribution->>'loadBalance' = 'true' and jsonb_array_length(coalesce(s.distribution->'extraServerIds', '[]')) > 0
           and (v.is_local or v.status = 'ready') and v.proxy_kind <> 'none' and exists (select 1 from domain where service_id = s.id)",
    )
    .fetch_all(&app.db)
    .await?;
    memory(|m| {
        let is_known = |id: &str| rows.iter().any(|r| r.0 == id);
        m.streaks.retain(|k, _| is_known(k.split('|').next().unwrap_or_default()));
        m.written.retain(|k, _| is_known(k));
        m.wait.retain(|k, _| is_known(k));
    });
    let mut servers: HashMap<&str, Vec<(&str, Option<i32>)>> = HashMap::new();
    for (id, server, port) in &rows {
        servers.entry(server).or_default().push((id, *port));
    }
    join_all(servers.into_iter().map(async |(server, services)| {
        let Ok(m) = app.machine(server).await else { return };
        let (app, m) = (app.as_ref(), &*m);
        futures_util::stream::iter(services)
            .for_each_concurrent(AT_ONCE, async |(id, port)| {
                // While a proxy is switched or made again it does not run: it is checked the next time.
                let gone = |e: &anyhow::Error| e.downcast_ref().and_then(docker::status).is_some_and(|s| matches!(s, 404 | 409));
                if let Err(e) = one(app, m, id, port).await
                    && !gone(&e)
                {
                    tracing::warn!("load balancing: {id}: {e:#}");
                }
            })
            .await;
    }))
    .await;
    Ok(())
}

async fn one(app: &App, m: &Machine, id: &str, domain_port: Option<i32>) -> anyhow::Result<()> {
    let Some(b) = proxy::balanced(app, m, id).await? else { return Ok(()) };
    let (mut state, mut changed) = (b.state.clone(), false);
    if !state.is_object() {
        state = json!({ "copies": {} });
    }
    let named = |key: &str| b.runtime[key].as_i64().filter(|p| *p != 0);
    let port = named("healthcheckPort").or(domain_port.map(i64::from)).or_else(|| named("port"));
    if let Some(port) = port.filter(|_| !b.is_stopped) {
        let usable: Vec<(&Copy, &String)> = b.copies.iter().filter(|c| c.linked && c.deployed).filter_map(|c| Some((c, c.host.as_ref()?))).collect();
        memory(|m| {
            for c in b.copies.iter().filter(|c| !usable.iter().any(|u| u.0.id == c.id)) {
                m.streaks.remove(&format!("{id}|{}", c.id));
            }
        });
        // All at once: one that does not answer must not hold up the others' checks.
        let said = join_all(usable.iter().map(|(_, host)| probe(m, host, port, &b.runtime))).await;
        for ((c, _), ok) in usable.iter().zip(said) {
            let ok = ok?;
            let known = state["copies"][&c.id]["ok"].as_bool();
            let Some(up) = after(&format!("{id}|{}", c.id), known, ok.is_ok()) else { continue };
            // Saved only when it goes up or down: one that stays down keeps its first error.
            if known != Some(up) {
                let why = ok.err();
                tracing::info!("load balancing: {} replica {} is {}", b.name, c.id, if up { "up".to_owned() } else { format!("down ({})", why.as_deref().unwrap_or_default()) });
                state["copies"][&c.id] = record(up, why.as_deref());
                changed = true;
            }
        }
        // Main server first: its own are checked too, for the others get visitors only when none of these answers.
        if let Some(own) = &b.own {
            let said = join_all(own.iter().map(|host| probe(m, host, port, &b.runtime))).await.into_iter().collect::<anyhow::Result<Vec<_>>>()?;
            let known = state["main"]["ok"].as_bool();
            if let Some(up) = after(&format!("{id}|main"), known, said.iter().any(Result::is_ok))
                // No record means up.
                && known.unwrap_or(true) != up
            {
                let why = said.into_iter().find_map(Result::err).unwrap_or_else(|| "No replica is running.".into());
                tracing::info!("load balancing: {} on its main server is {}", b.name, if up { "up" } else { "down" });
                state["main"] = record(up, Some(&why));
                changed = true;
            }
        }
    }
    // Replicas that are no more, with fewer of them or a server that was removed.
    if let Some(all) = state["copies"].as_object_mut() {
        let before = all.len();
        all.retain(|k, _| b.copies.iter().any(|c| c.id == *k));
        changed |= all.len() != before;
    }
    if changed {
        sqlx::query("update service set balance = $2 where id = $1").bind(id).bind(&state).execute(&app.db).await?;
    }
    let new = signature(&b.copies, b.own.as_ref().map(Vec::len), &state);
    let due = memory(|m| {
        let is_same = m.written.get(id).is_some_and(|(s, at)| *s == new && at.elapsed() < AGAIN);
        !is_same && m.wait.get(id).is_none_or(|t| *t <= Instant::now())
    });
    if due {
        match proxy::sync_service(app, id, Some(&m.row.id)).await {
            Ok(()) => memory(|m| {
                m.written.insert(id.to_owned(), (new, Instant::now()));
                m.wait.remove(id);
            }),
            Err(e) => {
                memory(|m| m.wait.insert(id.to_owned(), Instant::now() + AFTER_FAILURE));
                return Err(e);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_in_a_row() {
        assert_eq!((decide(None, (1, 0)), decide(None, (0, 1)), decide(None, (2, 0))), (None, Some(true), Some(false)));
        assert_eq!(
            (decide(Some(true), (1, 0)), decide(Some(true), (2, 0)), decide(Some(false), (0, 1)), decide(Some(false), (0, 2))),
            (Some(true), Some(false), Some(false), Some(true))
        );
        let steps: Vec<Option<bool>> = [true, false, false, true, true]
            .into_iter()
            .scan(None, |known, ok| {
                *known = after("t|a", *known, ok);
                Some(*known)
            })
            .collect();
        assert_eq!(steps, [Some(true), Some(true), Some(false), Some(false), Some(true)]);
    }

    #[test]
    fn what_changes_the_proxy() {
        let c = |id: &str| Copy { id: id.into(), host: Some("h".into()), deployed: true, linked: true };
        let up = signature(&[c("b:1"), c("a:1")], None, &Value::Null);
        assert_eq!(up, "a:1=h/11/up,b:1=h/11/up");
        assert_ne!(up, signature(&[c("b:1"), c("a:1")], None, &json!({ "copies": { "a:1": { "ok": false } } })));
        assert_ne!(up, signature(&[c("b:1"), c("a:1")], Some(1), &Value::Null));
    }
}
