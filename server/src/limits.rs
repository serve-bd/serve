//! Limits of organizations. Root's admins set them; every path that creates something or deploys asks here. Root has
//! none unless they are set for it.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::{
    App,
    actions::{Failure, told},
    dashboard::organization::{effective_limits, organization_usage, reservation},
    notify::{Event, To, notify},
};

type Result<T> = std::result::Result<T, Failure>;

/// The limits that are counted: (key, label, unit, whether parts of one count).
pub const LIMITS: [(&str, &str, &str, bool); 13] = [
    ("projects", "Projects", "", false),
    ("services", "Services", "", false),
    ("apps", "Apps", "", false),
    ("compose", "Docker Compose stacks", "", false),
    ("databases", "Databases", "", false),
    ("domains", "Domains", "", false),
    ("cpu", "CPU", " cores", true),
    ("memory", "Memory", " MB", false),
    ("disk", "Volume storage", " GB", true),
    ("backupStorage", "Backup storage", " GB", true),
    ("concurrentBuilds", "Builds at once", "", false),
    ("servers", "Servers", "", false),
    ("ownServers", "Servers it adds", "", false),
];

/// A number of a limit as people read it.
pub fn shown(key: &str, value: f64) -> String {
    let unit = LIMITS.iter().find(|l| l.0 == key).map_or("", |l| l.2);
    let text = if value.fract() == 0.0 { format!("{value}") } else { format!("{value:.*}", if value < 10.0 { 2 } else { 1 }) };
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    format!("{text}{unit}")
}

/// Why this many more does not fit, or None.
fn over(limits: &Value, usage: &Value, key: &str, add: f64) -> Option<String> {
    let (_, label, ..) = LIMITS.iter().find(|(k, ..)| *k == key)?;
    let (limit, used) = (limits[key].as_f64()?, usage[key].as_f64().unwrap_or_default());
    let fits = if add > 0.0 { used + add <= limit + 1e-9 } else { used <= limit + 1e-9 };
    if fits {
        return None;
    }
    let what = if *label == label.to_uppercase() { (*label).to_owned() } else { label.to_lowercase() };
    Some(format!("This organization has reached its {what} limit ({} of {} used). Ask an administrator to raise it.", shown(key, used), shown(key, limit)))
}

fn first_over(limits: &Value, usage: &Value, adds: &Value) -> Option<String> {
    let n = |v: &Value, key: &str| v[key].as_f64().unwrap_or_default();
    if let Some(why) = LIMITS.iter().map(|(key, ..)| (*key, n(adds, key))).filter(|(_, add)| *add != 0.0).find_map(|(key, add)| over(limits, usage, key, add)) {
        return Some(why);
    }
    let full = limits["disk"].as_f64().is_some_and(|limit| n(usage, "disk") >= limit);
    (n(adds, "services") > 0.0 && full).then(|| over(limits, usage, "disk", 1.0).unwrap_or_else(|| "Volume storage is full.".into()))
}

async fn of(app: &App, organization_id: &str) -> Result<Option<Value>> {
    let (limits, _) = effective_limits(&app.db, organization_id).await?;
    Ok(Some(limits).filter(|l| l.as_object().is_some_and(|l| !l.is_empty())))
}

/// Refuses what does not fit. `adds`: how many more of each.
pub async fn require_room(app: &App, organization_id: &str, adds: &Value) -> Result<()> {
    let Some(limits) = of(app, organization_id).await? else { return Ok(()) };
    let usage = organization_usage(&app.db, organization_id, &limits).await?;
    first_over(&limits, &usage, adds).map_or(Ok(()), |why| Err(told(why)))
}

/// The CPU and memory a new service gets when it has none of its own: null where no limit applies.
#[derive(Debug, Default, PartialEq)]
pub struct Reserved {
    cpu: Option<f64>,
    memory: Option<f64>,
}

impl Reserved {
    /// Fills in what the runtime does not say.
    pub fn fill(&self, runtime: &mut Value) {
        for (key, value) in [("cpuLimit", self.cpu), ("memoryLimit", self.memory)] {
            if runtime[key].is_null() {
                runtime[key] = value.map_or(Value::Null, crate::dashboard::organization::number);
            }
        }
    }
}

/// The count a kind of service has.
fn counted(kind: &str) -> &'static str {
    match kind {
        "app" => "apps",
        "compose" => "compose",
        _ => "databases",
    }
}

/// Room for one new service on a server.
pub async fn require_service(app: &App, organization_id: &str, kind: &str, server_id: &str) -> Result<Reserved> {
    let Some(limits) = of(app, organization_id).await? else { return Ok(Reserved::default()) };
    let of = |limit: &str, default: &str, fallback: f64| limits[limit].as_f64().map(|_| limits[default].as_f64().unwrap_or(fallback));
    let reserved = Reserved { cpu: of("cpu", "defaultCpu", 0.5), memory: of("memory", "defaultMemory", 512.0) };
    let adds = json!({ "services": 1, counted(kind): 1, "cpu": reserved.cpu.unwrap_or(0.0), "memory": reserved.memory.unwrap_or(0.0) });
    let usage = organization_usage(&app.db, organization_id, &limits).await?;
    if let Some(why) = first_over(&limits, &usage, &adds) {
        return Err(told(why));
    }
    require_servers(app, organization_id, &[server_id.to_owned()]).await?;
    Ok(reserved)
}

/// A service there is one of, to be counted again: its kind, runtime and distribution.
pub type Copied = (String, Value, Option<Value>);

/// Room for copies of services, with the CPU and memory they have.
pub async fn require_copies(app: &App, organization_id: &str, copies: &[Copied]) -> Result<()> {
    let Some(limits) = of(app, organization_id).await?.filter(|_| !copies.is_empty()) else { return Ok(()) };
    let mut adds = Map::new();
    let mut add = |key: &str, n: f64| {
        let now = adds.get(key).and_then(Value::as_f64).unwrap_or_default();
        adds.insert(key.into(), json!(now + n));
    };
    for (kind, runtime, distribution) in copies {
        let (cpu, memory) = reservation(kind, runtime, distribution.as_ref(), &limits);
        for (key, n) in [("services", 1.0), (counted(kind), 1.0), ("cpu", cpu), ("memory", memory)] {
            add(key, n);
        }
    }
    require_room(app, organization_id, &Value::Object(adds)).await
}

/// Refuses servers the organization may not use, or too many of them. Its own are free.
pub async fn require_servers(app: &App, organization_id: &str, ids: &[String]) -> Result<()> {
    let Some(limits) = of(app, organization_id).await? else { return Ok(()) };
    let (allowed, most) = (limits["allowedServers"].as_array(), limits["servers"].as_u64());
    if allowed.is_none() && most.is_none() {
        return Ok(());
    }
    let own: HashSet<String> = sqlx::query_scalar("select id from server where id = any($1) and owner_organization_id = $2")
        .bind(ids)
        .bind(organization_id)
        .fetch_all(&app.db)
        .await?
        .into_iter()
        .collect();
    let mut used: HashSet<String> = sqlx::query_scalar(
        "select distinct s.server_id from service s join project p on p.id = s.project_id join server v on v.id = s.server_id
         where p.organization_id = $1 and v.owner_organization_id is distinct from $1",
    )
    .bind(organization_id)
    .fetch_all(&app.db)
    .await?
    .into_iter()
    .collect();
    for id in ids.iter().filter(|id| !own.contains(*id)) {
        if allowed.is_some_and(|a| !a.iter().any(|s| s == id.as_str())) {
            return Err(told("This organization may not use that server. Ask an administrator to allow it."));
        }
        if let Some(most) = most.filter(|m| !used.contains(id) && used.len() as u64 + 1 > *m) {
            return Err(told(format!(
                "This organization has reached its servers limit ({} of {most} used). Deploy to a server it already uses, or ask an administrator to raise it.",
                used.len()
            )));
        }
        used.insert(id.clone());
    }
    Ok(())
}

/// A service gets other CPU and memory limits, or runs in more places: the new totals have to fit.
pub async fn require_change(app: &App, organization_id: &str, kind: &str, before: (&Value, Option<&Value>), after: (&Value, Option<&Value>)) -> Result<()> {
    let Some(limits) = of(app, organization_id).await?.filter(|l| !l["cpu"].is_null() || !l["memory"].is_null()) else { return Ok(()) };
    for (limit, key, name) in [("cpu", "cpuLimit", "CPU"), ("memory", "memoryLimit", "memory")] {
        if !limits[limit].is_null() && after.0[key].is_null() {
            return Err(told(format!("This organization has a {name} limit, so every service needs a {name} limit.")));
        }
    }
    let (old, new) = (reservation(kind, before.0, before.1, &limits), reservation(kind, after.0, after.1, &limits));
    let usage = organization_usage(&app.db, organization_id, &limits).await?;
    for (key, more) in [("cpu", new.0 - old.0), ("memory", new.1 - old.1)] {
        if let Some(why) = Some(more).filter(|m| *m > 0.0).and_then(|m| over(&limits, &usage, key, m)) {
            return Err(told(why));
        }
    }
    Ok(())
}

/// Refuses when a limit is full already, like the backup storage before another backup.
pub async fn require_not_full(app: &App, organization_id: &str, key: &str) -> Result<()> {
    let Some(limits) = of(app, organization_id).await?.filter(|l| !l[key].is_null()) else { return Ok(()) };
    let usage = organization_usage(&app.db, organization_id, &limits).await?;
    let full = usage[key].as_f64().unwrap_or_default() >= limits[key].as_f64().unwrap_or_default();
    if full { Err(told(over(&limits, &usage, key, 1.0).unwrap_or_else(|| "Limit reached.".into()))) } else { Ok(()) }
}

/// The same for work that nobody waits for: it is left out, and the organization is told.
pub async fn has_room(app: &App, organization_id: &str, key: &str) -> anyhow::Result<bool> {
    match require_not_full(app, organization_id, key).await {
        Ok(()) => Ok(true),
        Err(Failure::Told(_)) => {
            let (limits, _) = effective_limits(&app.db, organization_id).await?;
            let usage = organization_usage(&app.db, organization_id, &limits).await?;
            note_reached(app, organization_id, key, usage[key].as_f64().unwrap_or(0.0), limits[key].as_f64().unwrap_or(0.0)).await;
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

/// Tells an organization that it is at a limit, once until there is room again.
pub async fn note_reached(app: &App, organization_id: &str, key: &str, used: f64, limit: f64) {
    // In one statement: a refusal and the worker's round may both come here.
    let mine = sqlx::query(
        "insert into organization_limit as l (organization_id, notified) values ($1, array[$2])
         on conflict (organization_id) do update set notified = array_append(l.notified, $2) where not ($2 = any(l.notified))",
    )
    .bind(organization_id)
    .bind(key)
    .execute(&app.db)
    .await;
    if !mine.is_ok_and(|m| m.rows_affected() > 0) {
        return;
    }
    let label = LIMITS.iter().find(|l| l.0 == key).map_or(key, |l| l.1);
    let (used_text, limit_text) = (shown(key, used), shown(key, limit));
    let e = Event {
        severity: Some("warning"),
        status: Some("limit reached".into()),
        title: format!("{label} limit reached"),
        body: format!(
            "This organization uses {used_text} of {limit_text}. New {} are refused until an administrator raises the limit or something is removed.",
            label.to_lowercase()
        ),
        url: Some("/organization/usage".into()),
        data: json!({ "limit": key, "used": used, "max": limit }),
        ..Event::default()
    };
    notify(app, organization_id, "org.limit", e, To::Followers).await;
}

/// Refuses another server of its own beyond the limit. None: the instance's, which has none.
pub async fn require_own_server(app: &App, organization_id: Option<&str>) -> Result<()> {
    let Some(id) = organization_id else { return Ok(()) };
    let Some(most) = of(app, id).await?.and_then(|l| l["ownServers"].as_i64()) else { return Ok(()) };
    let used: i64 = sqlx::query_scalar("select count(*) from server where owner_organization_id = $1").bind(id).fetch_one(&app.db).await?;
    if used >= most {
        return Err(told(format!("This organization has reached its limit of servers it adds ({used} of {most}). Remove one, or ask an administrator to raise it.")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_fits() {
        assert_eq!((shown("cpu", 1.5), shown("memory", 512.0), shown("disk", 12.34)), ("1.5 cores".into(), "512 MB".into(), "12.3 GB".into()));
        let over = |used: i64| first_over(&json!({ "projects": 2 }), &json!({ "projects": used }), &json!({ "projects": 1 }));
        assert!(over(1).is_none() && over(2).is_some());
        let full = first_over(&json!({ "disk": 5 }), &json!({ "disk": 5 }), &json!({ "services": 1 })).unwrap();
        assert_eq!(full, "This organization has reached its volume storage limit (5 GB of 5 GB used). Ask an administrator to raise it.");
        let mut runtime = json!({ "cpuLimit": null, "memoryLimit": 64 });
        Reserved { cpu: Some(0.5), memory: Some(512.0) }.fill(&mut runtime);
        assert_eq!(runtime, json!({ "cpuLimit": 0.5, "memoryLimit": 64 }));
    }
}
