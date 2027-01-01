//! What the containers of services do: crashed, back up, or starting again and again.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use bollard::{
    Docker,
    models::{ContainerUpdateBody, RestartPolicy, RestartPolicyNameEnum},
    query_parameters::{ListContainersOptionsBuilder, StopContainerOptionsBuilder},
};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use sqlx::FromRow;
use tokio::{sync::OnceCell, time::timeout};

use super::reachable;
use crate::{
    App, Shared,
    common::activity::{self, Entry},
    dashboard::Service,
    deploy::run::set_status,
    docker::label,
    monitoring::incidents::{self, Recovered},
    notify::{Event, notify_later},
};

/// What an agent said longer ago does not count.
const FRESH: TimeDelta = TimeDelta::seconds(60);
/// One that does not answer by then is left out of this round.
const WAIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub name: String,
    pub restarts: i64,
    pub running: bool,
    pub started_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub out_of_memory: bool,
    pub exit_code: i64,
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub id: String,
    pub state: String,
    pub service: String,
    pub deployment: Option<String>,
    /// From an agent; else the container has to be asked.
    pub facts: Option<Facts>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn reported(c: &Value) -> Seen {
    let time = |v: &Value| v.as_str().and_then(|t| t.parse().ok()).unwrap_or(DateTime::UNIX_EPOCH);
    Seen {
        id: text(&c["id"]),
        state: text(&c["state"]),
        service: text(&c["service"]),
        deployment: c["deployment"].as_str().filter(|d| !d.is_empty()).map(str::to_owned),
        facts: Some(Facts {
            name: text(&c["name"]),
            restarts: c["restartCount"].as_i64().unwrap_or(0),
            running: c["state"] == "running",
            started_at: time(&c["startedAt"]),
            created_at: DateTime::from_timestamp(c["created"].as_i64().unwrap_or(0), 0).unwrap_or_default(),
            out_of_memory: c["oomKilled"] == true,
            exit_code: c["exitCode"].as_i64().unwrap_or(0),
        }),
    }
}

/// An agent's report, when it is new enough.
fn fresh(agent: &Value) -> Option<Vec<Seen>> {
    let at: DateTime<Utc> = agent["containersAt"].as_str()?.parse().ok()?;
    let fine = agent["error"].as_str().is_none_or(str::is_empty) && Utc::now() - at < FRESH;
    fine.then(|| agent["containers"].as_array().map(|all| all.iter().map(reported).collect())).flatten()
}

async fn listed(d: &Docker, filter: String) -> anyhow::Result<Vec<Seen>> {
    let filters = HashMap::from([("label", vec![filter])]);
    let all = timeout(WAIT, d.list_containers(Some(ListContainersOptionsBuilder::default().all(true).filters(&filters).build()))).await??;
    let one = |c: bollard::models::ContainerSummary| {
        let labels = c.labels.unwrap_or_default();
        Some(Seen {
            id: c.id?,
            state: c.state.map(|s| s.to_string()).unwrap_or_default(),
            service: labels.get(label::SERVICE)?.clone(),
            deployment: labels.get(label::DEPLOYMENT).cloned(),
            facts: None,
        })
    };
    Ok(all.into_iter().filter_map(one).collect())
}

/// The service containers of each server, asked for once in a round. A server's agent tells of them every few seconds;
/// else one question to its Docker does, in the place of one for each service.
pub struct Lists<'a> {
    app: &'a App,
    agents: HashMap<String, Value>,
    known: Mutex<HashMap<String, Arc<OnceCell<Option<Vec<Seen>>>>>>,
}

impl<'a> Lists<'a> {
    pub async fn new(app: &'a App) -> sqlx::Result<Self> {
        let rows: Vec<(String, Option<Value>)> = sqlx::query_as("select id, agent from server").fetch_all(&app.db).await?;
        Ok(Self { app, agents: rows.into_iter().filter_map(|(id, a)| Some((id, a?))).collect(), known: Mutex::default() })
    }

    /// None: it did not answer.
    async fn of(&self, server_id: &str) -> Option<Vec<Seen>> {
        let cell = self.known.lock().expect("nothing panics while it is held").entry(server_id.to_owned()).or_default().clone();
        let ask = async {
            if let Some(all) = self.agents.get(server_id).and_then(fresh) {
                return Some(all);
            }
            let asked = async { listed(&timeout(WAIT, self.app.machine(server_id)).await??.docker, label::SERVICE.into()).await };
            asked.await.ok()
        };
        cell.get_or_init(async || ask.await).await.clone()
    }
}

/* Crashed, or back */

/// running, restarting or crashed; None without a container.
fn status_of(s: &Service, all: &[Seen]) -> Option<&'static str> {
    let own: Vec<&Seen> = all.iter().filter(|c| s.r#type != "app" || c.deployment == s.current_deployment_id).collect();
    let up = own.iter().filter(|c| c.state == "running").count();
    let again = own.iter().any(|c| c.state == "restarting");
    match own.len() {
        0 => None,
        n if up == n => Some("running"),
        _ if again => Some("restarting"),
        _ if up > 0 => Some("running"),
        _ => Some("crashed"),
    }
}

/// Finds services that crashed or came back. Servers are looked at side by side: a slow one holds up only itself. One
/// that cannot be reached says nothing of its services, which keep their status.
pub async fn watch(app: &Shared, lists: &Lists<'_>) -> anyhow::Result<()> {
    let ids: Vec<(String, String)> = sqlx::query_as("select id, server_id from service where status in ('running', 'crashed', 'restarting')").fetch_all(&app.db).await?;
    let servers = reachable(app).await?;
    let each = servers.iter().map(async |server| {
        let own: Vec<&String> = ids.iter().filter(|(_, s)| s == server).map(|(id, _)| id).collect();
        if own.is_empty() {
            return;
        }
        let Some(all) = lists.of(server).await else { return };
        for id in own {
            let here: Vec<Seen> = all.iter().filter(|c| c.service == *id).cloned().collect();
            if let Err(e) = look(app, id, &here).await {
                tracing::error!("The status of {id}: {e:#}");
            }
        }
    });
    futures_util::future::join_all(each).await;
    Ok(())
}

async fn look(app: &Shared, id: &str, reported: &[Seen]) -> anyhow::Result<()> {
    let Some(s) = Service::load(&app.db, id).await? else { return Ok(()) };
    let mut now = status_of(&s, reported);
    if now == Some(s.status.as_str()) {
        return Ok(());
    }
    // Bad news is asked for again: a report can be seconds behind a deploy.
    if now != Some("running") {
        let m = app.machine(&s.server_id).await?;
        let Ok(live) = listed(&m.docker, format!("{}={}", label::SERVICE, s.id)).await else { return Ok(()) };
        now = status_of(&s, &live);
        if now == Some(s.status.as_str()) {
            return Ok(());
        }
    }
    if now.is_none() && s.status == "crashed" {
        return Ok(());
    }
    // Only when nothing changed since: a deploy may have begun, or have put other containers in place.
    let done = sqlx::query("update service set status = $2 where id = $1 and status = $3 and current_deployment_id is not distinct from $4")
        .bind(&s.id)
        .bind(now.unwrap_or("crashed"))
        .bind(&s.status)
        .bind(&s.current_deployment_id)
        .execute(&app.db)
        .await?;
    let (title, body) = match now {
        Some("crashed") => (format!("{} crashed", s.name), "All containers for this service have stopped."),
        None => (format!("{} has no containers", s.name), "Its containers were removed outside Serve. Deploy or restart it to recreate them."),
        _ => return Ok(()),
    };
    if done.rows_affected() > 0 {
        let e = Event { title, body: body.into(), url: Some(s.href()), status: Some("crashed".into()), service_id: Some(s.id.clone()), ..Event::default() };
        notify_later(app, s.organization_id.clone(), "service.crashed", e);
    }
    Ok(())
}

/* Too many crashes in a row */

/// One that runs this long has stopped crashing: its count starts again.
const STABLE: TimeDelta = TimeDelta::minutes(10);

/// How often a container crashed in a row, and its count of restarts when that began. Docker's count is set back by a
/// start by hand. Of a container from before Serve watched, the restarts so far are not known to be in a row.
fn in_a_row(base: Option<i64>, f: &Facts, now: DateTime<Utc>, watching_since: DateTime<Utc>) -> (i64, i64) {
    let mut base = base.unwrap_or(if f.created_at < watching_since { f.restarts } else { 0 });
    if f.restarts < base {
        base = 0;
    }
    if f.running && now - f.started_at >= STABLE {
        base = f.restarts;
    }
    (f.restarts - base, base)
}

/// None: no limit. Docker gives up by itself with "on-failure", and never starts one again with "no".
fn limit_of(runtime: &Value) -> Option<i64> {
    if !matches!(runtime["restartPolicy"].as_str(), Some("always" | "unless-stopped")) {
        return None;
    }
    runtime.get("crashLimit").map_or(Some(10), Value::as_i64).filter(|n| *n > 0)
}

async fn facts(d: &Docker, id: &str) -> Option<Facts> {
    let c = timeout(WAIT, d.inspect_container(id, None)).await.ok()?.ok()?;
    let state = c.state.unwrap_or_default();
    let time = |t: Option<String>| t.and_then(|t| t.parse().ok());
    Some(Facts {
        name: c.name.unwrap_or_default().trim_start_matches('/').to_owned(),
        restarts: c.restart_count.unwrap_or(0),
        running: state.running == Some(true) && state.restarting != Some(true),
        started_at: time(state.started_at).unwrap_or_else(Utc::now),
        created_at: c.created.and_then(|t| t.to_string().parse().ok()).unwrap_or(DateTime::UNIX_EPOCH),
        out_of_memory: state.oom_killed == Some(true),
        exit_code: state.exit_code.unwrap_or(0),
    })
}

fn reason(f: &Facts) -> String {
    if f.out_of_memory { "It ran out of memory (OOM killed).".into() } else { format!("Last exit code {}.", f.exit_code) }
}

/// Stops replicas of apps that crashed too often in a row, so a broken release does not start for ever. They stay
/// stopped until the next deploy or start, and the others go on.
pub async fn limit_crashes(app: &Shared, lists: &Lists<'_>) -> anyhow::Result<()> {
    static SINCE: LazyLock<DateTime<Utc>> = LazyLock::new(Utc::now);
    static BASES: Mutex<Option<HashMap<String, i64>>> = Mutex::new(None);
    let base = |id: &str| BASES.lock().expect("nothing panics while it is held").get_or_insert_default().get(id).copied();
    let keep = |id: &str, n: i64| {
        BASES.lock().expect("nothing panics while it is held").get_or_insert_default().insert(id.to_owned(), n);
    };
    let since = *SINCE;
    let servers = reachable(app).await?;
    let apps: Vec<String> =
        sqlx::query_scalar("select id from service where type = 'app' and current_deployment_id is not null and status in ('running', 'restarting', 'crashed')")
            .fetch_all(&app.db)
            .await?;
    let mut seen: Vec<String> = Vec::new();
    for id in apps {
        let Some(s) = Service::load(&app.db, &id).await? else { continue };
        let Some(limit) = limit_of(&s.runtime) else { continue };
        for server in s.servers().iter().filter(|x| servers.contains(x)) {
            let own: Vec<Seen> = lists.of(server).await.unwrap_or_default().into_iter().filter(|c| c.service == s.id && c.deployment == s.current_deployment_id).collect();
            let mut stopped: Vec<&String> = Vec::new();
            for c in &own {
                seen.push(c.id.clone());
                let is_up = |c: &Seen| matches!(c.state.as_str(), "running" | "restarting");
                // One that was stopped, by hand or here, is left alone.
                if !is_up(c) {
                    continue;
                }
                let m = app.machine(server).await?;
                let (crashes, first) = match &c.facts {
                    Some(f) => in_a_row(base(&c.id), f, Utc::now(), since),
                    None => (limit, 0),
                };
                if crashes < limit {
                    keep(&c.id, first);
                    continue;
                }
                // Stopped on a look of this moment, not on a report of seconds ago.
                let Some(f) = facts(&m.docker, &c.id).await else { continue };
                let (crashes, first) = in_a_row(base(&c.id), &f, Utc::now(), since);
                keep(&c.id, first);
                if crashes < limit {
                    continue;
                }
                // The last one on the main server: the service is marked first, so that the other round does not tell
                // the same in fewer words.
                let others = own.iter().any(|o| o.id != c.id && !stopped.contains(&&o.id) && is_up(o));
                if *server == s.server_id && !others && s.status != "crashed" {
                    set_status(app, &s.id, "crashed").await?;
                }
                stopped.push(&c.id);
                // The policy first, or Docker starts it again with the machine. A start of the service puts it back.
                let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None };
                let _ = m.docker.update_container(&c.id, ContainerUpdateBody { restart_policy: Some(never), ..ContainerUpdateBody::default() }).await;
                let _ = m.docker.stop_container(&c.id, Some(StopContainerOptionsBuilder::default().t(5).build())).await;
                let message = format!("Stopped {} of {} after {crashes} crashes in a row", f.name, s.name);
                activity::log(&app.db, Entry { project_id: Some(&s.project_id), target: Some(("service", &s.id)), action: "service.crash-limit", message, ..Entry::default() })
                    .await;
                let e = Event {
                    title: format!("{} was stopped after {crashes} crashes", s.name),
                    body: format!(
                        "{} crashed {crashes} times in a row, so it is no longer restarted. {} Fix the error and deploy again, or start the service.",
                        f.name,
                        reason(&f)
                    ),
                    url: Some(s.href() + "/logs"),
                    status: Some("crashed".into()),
                    service_id: Some(s.id.clone()),
                    ..Event::default()
                };
                notify_later(app, s.organization_id.clone(), "service.crashed", e);
            }
        }
    }
    BASES.lock().expect("nothing panics while it is held").get_or_insert_default().retain(|id, _| seen.contains(id));
    Ok(())
}

/* Starting again and again */

const WINDOW: TimeDelta = TimeDelta::minutes(10);
const KEPT: TimeDelta = TimeDelta::minutes(15);

/// Docker started it again three times or more in ten minutes.
fn is_looping(samples: &[(DateTime<Utc>, i64)], now: DateTime<Utc>) -> bool {
    let mut recent = samples.iter().filter(|(at, _)| now - at <= WINDOW).map(|(_, n)| n);
    let first = recent.next();
    first.zip(recent.next_back()).is_some_and(|(a, b)| b - a >= 3)
}

/// Opens an incident for a service whose container starts again and again, and closes it when that is over.
pub async fn loops(app: &App) -> anyhow::Result<()> {
    type Samples = HashMap<String, Vec<(DateTime<Utc>, i64)>>;
    static SEEN: Mutex<Option<Samples>> = Mutex::new(None);
    #[derive(FromRow)]
    struct Row {
        id: String,
        name: String,
        status: String,
        project_id: String,
        organization_id: String,
    }
    let now = Utc::now();
    let (mut looping, mut services): (HashMap<String, (Facts, i64)>, Vec<String>) = (HashMap::new(), Vec::new());
    for server in reachable(app).await? {
        let Ok(m) = app.machine(&server).await else { continue };
        for c in listed(&m.docker, format!("{}=true", label::MANAGED)).await.unwrap_or_default() {
            services.push(c.service.clone());
            let Some(f) = facts(&m.docker, &c.id).await else { continue };
            let mut all = SEEN.lock().expect("nothing panics while it is held");
            let own = all.get_or_insert_default().entry(c.id).or_default();
            own.push((now, f.restarts));
            own.retain(|(at, _)| now - at <= KEPT);
            if is_looping(own, now) || c.state == "restarting" {
                let restarts = f.restarts - own.first().map_or(0, |(_, n)| *n);
                looping.insert(c.service, (f, restarts));
            }
        }
    }
    SEEN.lock().expect("nothing panics while it is held").get_or_insert_default().retain(|_, own| own.last().is_some_and(|(at, _)| now - at <= KEPT));
    let rows: Vec<Row> = sqlx::query_as("select s.id, s.name, s.status, s.project_id, p.organization_id from service s join project p on p.id = s.project_id where s.id = any($1)")
        .bind(services)
        .fetch_all(&app.db)
        .await?;
    for s in rows {
        let (key, url) = (format!("crashloop:{}", s.id), Some(format!("/projects/{}/services/{}/logs", s.project_id, s.id)));
        if let Some((f, restarts)) = looping.get(&s.id) {
            let new = incidents::New {
                organization_id: &s.organization_id,
                key: &key,
                kind: "crashloop",
                event: "container.crashloop",
                severity: "critical",
                title: format!("{} keeps restarting", s.name),
                detail: Some(format!("{} restarted {} times in the last minutes. {} Check its logs.", f.name, (*restarts).max(1), reason(f))),
                url,
                service_id: Some(&s.id),
                server_id: None,
            };
            incidents::open(app, new).await?;
        } else if s.status != "crashed" {
            // One that was stopped for its crashes is not well again: that stays open until it runs.
            let over = Recovered { event: "service.recovered", title: format!("{} stopped restarting", s.name), body: "Its containers have been stable for a while.", url };
            incidents::resolve(app, &key, Some(over)).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn crashes() {
        let now = Utc::now();
        let f = |restarts, running, started: i64, created: i64| Facts {
            name: "a".into(),
            restarts,
            running,
            started_at: now - TimeDelta::seconds(started),
            created_at: now - TimeDelta::seconds(created),
            out_of_memory: false,
            exit_code: 1,
        };
        let since = now - TimeDelta::seconds(100);
        assert_eq!(in_a_row(None, &f(4, false, 1, 50), now, since), (4, 0));
        // From before Serve watched.
        assert_eq!(in_a_row(None, &f(4, false, 1, 500), now, since), (0, 4));
        assert_eq!(in_a_row(Some(4), &f(9, false, 1, 500), now, since), (5, 4));
        // It ran long enough, or was started by hand.
        assert_eq!(in_a_row(Some(4), &f(9, true, 700, 800), now, since), (0, 9));
        assert_eq!(in_a_row(Some(4), &f(1, false, 1, 500), now, since), (1, 0));
        assert_eq!(
            (limit_of(&json!({ "restartPolicy": "always" })), limit_of(&json!({ "restartPolicy": "always", "crashLimit": null })), limit_of(&json!({ "restartPolicy": "no" }))),
            (Some(10), None, None)
        );
        let at = |minutes: i64, n: i64| (now - TimeDelta::minutes(minutes), n);
        assert!(is_looping(&[at(9, 1), at(5, 2), at(0, 4)], now) && !is_looping(&[at(12, 0), at(5, 2), at(0, 4)], now) && !is_looping(&[at(0, 9)], now));
    }

    #[test]
    fn reports() {
        let c = json!({ "id": "a", "name": "n", "state": "running", "service": "s", "deployment": "", "restartCount": 2, "startedAt": "2026-01-01T00:00:00Z", "created": 5, "exitCode": 0 });
        let agent = |at: DateTime<Utc>, error: Value| json!({ "containers": [c], "containersAt": at.to_rfc3339(), "error": error });
        let seen = fresh(&agent(Utc::now(), Value::Null)).unwrap();
        assert_eq!((seen[0].deployment.clone(), seen[0].facts.clone().unwrap().restarts), (None, 2));
        assert!(fresh(&agent(Utc::now() - TimeDelta::seconds(90), Value::Null)).is_none() && fresh(&agent(Utc::now(), json!("x"))).is_none() && fresh(&json!({})).is_none());
    }
}
