//! serve.json, settings kept beside the code. A new deploy applies it. An item someone changed in the dashboard since
//! keeps the dashboard's value.

use std::{collections::HashMap, path::Path};

use anyhow::bail;
use chrono::Utc;
use serde_json::{Map, Value, json};
use sqlx::FromRow;

use super::{
    Run,
    files::{inside, outside},
    volumes::list,
};
use crate::{
    App,
    access::limits,
    actions::services::generated,
    common::{ids::new_id, schema::SERVE_JSON},
    dashboard::Service,
    monitoring::incidents,
    proxy,
    variables::env::Env,
};

pub const NAME: &str = "serve.json";
const MOST: u64 = 256_000;
/// What a stack sets in its compose file instead.
const APP_ONLY: [&str; 6] = ["build", "deploy", "healthcheck", "resources", "volumes", "files"];

pub struct File {
    /// Its place in the repository.
    pub path: String,
    pub text: String,
}

/// The file of a checkout: the one beside the app's Dockerfile, then the root folder's, then the repository's.
/// Beside the Dockerfile lets two apps built from one folder each keep their own.
pub async fn read(work: &Path, root: &str, dockerfile: Option<&str>) -> anyhow::Result<Option<File>> {
    let join = |a: &str, b: &str| format!("{}/{}", a.trim_matches('/'), b.trim_matches('/')).trim_matches('/').to_owned();
    let beside = dockerfile.map(|d| join(root, d.rsplit_once('/').map_or("", |(dir, _)| dir)));
    let mut seen: Vec<String> = Vec::new();
    for dir in beside.into_iter().chain([join(root, ""), String::new()]) {
        if seen.contains(&dir) {
            continue;
        }
        let place = join(&dir, NAME);
        seen.push(dir);
        let full = inside(work, &place, NAME)?;
        let Ok(stat) = tokio::fs::metadata(&full).await else { continue };
        if !stat.is_file() {
            bail!("{place} is not a file.");
        }
        if !outside(work, std::slice::from_ref(&full)).await?.is_empty() {
            bail!("{place} leads outside the repository.");
        }
        if stat.len() > MOST {
            bail!("{place} is larger than {} KB.", MOST / 1000);
        }
        return Ok(Some(File { path: place, text: tokio::fs::read_to_string(&full).await? }));
    }
    Ok(None)
}

fn problems(file: &str, errors: &[String]) -> anyhow::Error {
    let what = if errors.len() == 1 { "a problem" } else { "problems" };
    anyhow::anyhow!("{file} has {what}. Fix it and deploy again:\n{}", errors.iter().map(|e| format!("  {e}")).collect::<Vec<_>>().join("\n"))
}

fn trimmed(path: &str) -> &str {
    let t = path.trim_end_matches('/');
    if t.is_empty() { path } else { t }
}

/// What a schema cannot say: names and paths that are there twice.
pub fn more_problems(s: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for (i, t) in list(s, "tasks").iter().enumerate() {
        let name = t["name"].as_str().unwrap_or_default();
        if names.contains(&name) {
            out.push(format!("tasks[{i}].name: Two tasks are named \"{name}\". Give each task its own name."));
        }
        names.push(name);
    }
    let mut mounted: Vec<&str> = Vec::new();
    for kind in ["volumes", "files"] {
        for (i, m) in list(s, kind).iter().enumerate() {
            let path = trimmed(m["path"].as_str().unwrap_or_default());
            if path == "/" {
                out.push(format!("{kind}[{i}].path: Mount a path inside the container, like /data, not / itself."));
            } else if mounted.contains(&path) {
                out.push(format!("{kind}[{i}].path: {path} is mounted twice."));
            }
            mounted.push(path);
        }
    }
    let r = &s["resources"];
    if r["memoryReservation"].as_i64().zip(r["memory"].as_i64()).is_some_and(|(kept, most)| kept > most) {
        out.push("resources.memoryReservation: The reservation must not be above the memory limit.".into());
    }
    for key in s["variables"]["generate"].as_object().into_iter().flat_map(Map::keys) {
        if s["variables"]["values"].get(key).is_some() {
            out.push(format!("variables.generate.{key}: {key} has a value and is generated: keep one."));
        }
    }
    out
}

/// Objects merge key by key; anything else is replaced.
fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, v) in over {
                merge(base.entry(key.clone()).or_insert(Value::Null), v);
            }
        }
        (base, over) => *base = over.clone(),
    }
}

/// The file's settings in one environment, and the blocks that were merged in.
fn settings(file: &File, environment: &str, preview: bool) -> anyhow::Result<(Value, Vec<String>)> {
    checked(&file.text, environment, preview).map_err(|wrong| problems(&file.path, &wrong))
}

/// The same of a text. Err: all that is wrong with it.
pub fn checked(text: &str, environment: &str, preview: bool) -> Result<(Value, Vec<String>), Vec<String>> {
    if text.len() as u64 > MOST {
        return Err(vec![format!("{NAME} is larger than {} KB.", MOST / 1000)]);
    }
    let mut doc: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| vec![format!("{NAME} is not valid JSON: {e}")])?;
    if !doc.is_object() {
        return Err(vec![format!("{NAME} must hold one JSON object, like {{ \"deploy\": {{ … }} }}.")]);
    }
    SERVE_JSON.trim(&mut doc);
    let mut wrong = SERVE_JSON.problems(&doc);
    if wrong.is_empty() {
        wrong = more_problems(&doc);
    }
    if !wrong.is_empty() {
        return Err(wrong);
    }
    let mut out = doc.clone();
    if let Some(o) = out.as_object_mut() {
        for key in ["$schema", "environments", "previews"] {
            o.remove(key);
        }
    }
    let mut blocks = Vec::new();
    if let Some(block) = doc["environments"].get(environment) {
        merge(&mut out, block);
        blocks.push(format!("environments.{environment}"));
    }
    if let Some(block) = doc.get("previews").filter(|_| preview) {
        merge(&mut out, block);
        blocks.push("previews".into());
    }
    // A block may give two tasks one name.
    let wrong: Vec<String> = more_problems(&out).into_iter().map(|p| format!("{p} (with {})", blocks.join(" and "))).collect();
    if wrong.is_empty() { Ok((out, blocks)) } else { Err(wrong) }
}

/// The settings for a service, checked against what its kind can take.
fn settings_for(s: &Service, file: &File, environment: &str, compose_services: &[String]) -> anyhow::Result<(Value, Vec<String>)> {
    let (out, blocks) = settings(file, environment, s.parent_service_id.is_some())?;
    let mut wrong = Vec::new();
    let tasks = list(&out, "tasks").iter().map(|t| t["service"].as_str()).enumerate();
    if s.r#type == "compose" {
        wrong.extend(APP_ONLY.iter().filter(|k| !out[**k].is_null()).map(|k| format!("{k}: for apps. A stack sets it in its compose file.")));
        let names = compose_services.join(", ");
        for (i, service) in tasks {
            match service {
                Some(n) if !compose_services.is_empty() && !compose_services.iter().any(|c| c == n) => {
                    wrong.push(format!("tasks[{i}].service: the compose file has no service \"{n}\" (it has {names})."));
                }
                None if compose_services.len() > 1 => wrong.push(format!("tasks[{i}].service: name the compose service that runs it ({names}).")),
                _ => {}
            }
        }
    } else {
        wrong.extend(tasks.filter(|(_, s)| s.is_some()).map(|(i, _)| format!("tasks[{i}].service: for stacks. An app runs tasks in its own container.")));
    }
    if wrong.is_empty() { Ok((out, blocks)) } else { Err(problems(&file.path, &wrong)) }
}

#[derive(Debug, Clone, PartialEq, FromRow)]
struct Task {
    name: String,
    schedule: String,
    command: String,
    timeout_seconds: i32,
    enabled: bool,
    compose_service: Option<String>,
}

impl Task {
    fn recorded(&self) -> Value {
        json!({ "schedule": self.schedule, "command": self.command, "timeoutSeconds": self.timeout_seconds, "enabled": self.enabled, "composeService": self.compose_service })
    }
}

struct Variable {
    key: String,
    value: String,
    build: bool,
    runtime: bool,
}

/// What a file changes on a service.
struct Plan {
    build: Value,
    runtime: Value,
    /// Each setting it set ("runtime.replicas") with its value.
    settings: Vec<(String, Value)>,
    tasks: Vec<Task>,
    required: Vec<String>,
    values: Vec<Variable>,
    /// Secrets made once, by kind.
    generate: Vec<(String, String)>,
    http: Option<Map<String, Value>>,
    monitor: Option<Map<String, Value>>,
    backup_before: Option<Vec<String>>,
}

/// The file's name of each setting and the service's.
const BUILD: [(&str, &str); 12] = [
    ("builder", "builder"),
    ("dockerfile", "dockerfile"),
    ("target", "target"),
    ("buildpacksBuilder", "buildpacksBuilder"),
    ("installCommand", "installCommand"),
    ("buildCommand", "buildCommand"),
    ("startCommand", "startCommand"),
    ("publishDir", "publishDir"),
    ("noCache", "noCache"),
    ("timeoutMinutes", "buildTimeoutMinutes"),
    ("submodules", "submodules"),
    ("watchPaths", "watchPaths"),
];
const RUNTIME: [(&str, &str, &str); 29] = [
    ("deploy", "startCommand", "command"),
    ("deploy", "entrypoint", "entrypoint"),
    ("deploy", "workingDir", "workingDir"),
    ("deploy", "user", "user"),
    ("deploy", "port", "port"),
    ("deploy", "replicas", "replicas"),
    ("deploy", "strategy", "deployStrategy"),
    ("deploy", "drainSeconds", "drainSeconds"),
    ("deploy", "preDeployCommand", "preDeployCommand"),
    ("deploy", "postDeployCommand", "postDeployCommand"),
    ("deploy", "restartPolicy", "restartPolicy"),
    ("deploy", "crashLimit", "crashLimit"),
    ("deploy", "stopSignal", "stopSignal"),
    ("deploy", "stopTimeout", "stopTimeout"),
    ("deploy", "init", "init"),
    ("deploy", "restartSchedule", "restartSchedule"),
    ("healthcheck", "path", "healthcheckPath"),
    ("healthcheck", "port", "healthcheckPort"),
    ("healthcheck", "timeout", "healthcheckTimeout"),
    ("healthcheck", "interval", "healthcheckInterval"),
    ("healthcheck", "startPeriod", "healthcheckStartPeriod"),
    ("healthcheck", "status", "healthcheckStatus"),
    ("healthcheck", "successes", "healthcheckSuccesses"),
    ("resources", "cpu", "cpuLimit"),
    ("resources", "memory", "memoryLimit"),
    ("resources", "memoryReservation", "memoryReservation"),
    ("resources", "shm", "shmSize"),
    ("resources", "logMaxSizeMb", "logMaxSizeMb"),
    ("resources", "logMaxFiles", "logMaxFiles"),
];
const HTTP: [(&str, &str); 12] = [
    ("maxBodySize", "maxBodySize"),
    ("connectTimeout", "connectTimeout"),
    ("readTimeout", "readTimeout"),
    ("websockets", "websockets"),
    ("buffering", "buffering"),
    ("headers", "headers"),
    ("securityHeaders", "securityHeaders"),
    ("cors", "corsOrigins"),
    ("wwwRedirect", "wwwRedirect"),
    ("gzip", "gzip"),
    ("cacheStatic", "cacheStatic"),
    ("redirects", "redirects"),
];
const MONITOR: [(&str, &str); 8] = [
    ("enabled", "enabled"),
    ("kind", "kind"),
    ("path", "path"),
    ("expectedStatus", "expectedStatus"),
    ("keyword", "keyword"),
    ("interval", "intervalSeconds"),
    ("timeout", "timeoutMs"),
    ("failures", "failureThreshold"),
];

fn pairs(v: &Value, name: &str) -> Value {
    v.as_object().into_iter().flatten().map(|(k, v)| json!({ name: k, "value": v })).collect()
}

/// A mounted file's name, from its path in the container: /app/config/app.yml is app-config-app.yml.
fn source_of(path: &str) -> String {
    let mut out = String::new();
    for c in path.trim_start_matches('/').chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_start_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    let start = out.len().saturating_sub(120);
    if out.is_empty() { "file".into() } else { out[start..].into() }
}

/// `mounts`: the paths the last applied file mounted; they go when this one no longer lists them.
fn plan(c: &Value, build: &Value, runtime: &Value, mounts: &[Value]) -> Plan {
    let mut p = Plan {
        build: if build.is_object() { build.clone() } else { json!({}) },
        runtime: runtime.clone(),
        settings: Vec::new(),
        tasks: Vec::new(),
        required: list(&c["variables"], "required").iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        values: Vec::new(),
        generate: c["variables"]["generate"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned())).collect(),
        http: None,
        monitor: None,
        backup_before: c["deploy"]["backupBefore"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()),
    };
    for (from, to) in BUILD {
        if let Some(v) = c["build"].get(from) {
            p.build[to] = v.clone();
            p.settings.push((format!("build.{to}"), v.clone()));
        }
    }
    if let Some(args) = c["build"].get("args") {
        let args = pairs(args, "key");
        p.build["buildArgs"] = args.clone();
        p.settings.push(("build.buildArgs".into(), args));
    }
    for (group, from, to) in RUNTIME {
        if let Some(v) = c[group].get(from) {
            p.runtime[to] = v.clone();
            p.settings.push((format!("runtime.{to}"), v.clone()));
        }
    }
    if c["deploy"].get("port").is_some() {
        p.runtime["detectPort"] = json!(false);
        p.settings.push(("runtime.detectPort".into(), json!(false)));
    }
    if !c["volumes"].is_null() || !c["files"].is_null() || !mounts.is_empty() {
        let path = |v: &Value, key: &str| trimmed(v[key].as_str().unwrap_or_default()).to_owned();
        let ours: Vec<String> = ["volumes", "files"].iter().flat_map(|k| list(c, k)).map(|v| path(v, "path")).collect();
        let dropped: Vec<&str> = mounts.iter().filter_map(Value::as_str).map(trimmed).collect();
        let mut all: Vec<Value> = list(runtime, "volumes")
            .iter()
            .filter(|m| {
                let at = path(m, "mountPath");
                !ours.contains(&at) && !dropped.contains(&at.as_str())
            })
            .cloned()
            .collect();
        for v in list(c, "volumes") {
            let mut m = json!({ "kind": "volume", "source": v["name"], "mountPath": v["path"] });
            if v["readOnly"] == true {
                m["readOnly"] = json!(true);
            }
            all.push(m);
        }
        for f in list(c, "files") {
            let base = source_of(f["path"].as_str().unwrap_or_default());
            let taken = |n: &str| all.iter().any(|m| m["kind"] == "file" && m["source"] == n);
            let name = std::iter::once(base.clone()).chain((2..).map(|n| format!("{}-{n}", base.chars().take(115).collect::<String>()))).find(|n| !taken(n));
            all.push(json!({ "kind": "file", "source": name, "mountPath": f["path"], "content": f["content"], "readOnly": true }));
        }
        p.runtime["volumes"] = json!(all);
        let set: Vec<&Value> = ["volumes", "files"].iter().flat_map(|k| list(c, k)).map(|v| &v["path"]).collect();
        if !set.is_empty() {
            p.settings.push(("runtime.volumes".into(), json!(set)));
        }
    }
    for t in list(c, "tasks") {
        let text = |key: &str| t[key].as_str().unwrap_or_default().to_owned();
        p.tasks.push(Task {
            name: text("name"),
            schedule: text("schedule"),
            command: text("command"),
            timeout_seconds: t["timeout"].as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(3600),
            enabled: t["enabled"].as_bool().unwrap_or(true),
            compose_service: t["service"].as_str().map(str::to_owned),
        });
    }
    for (key, v) in c["variables"]["values"].as_object().into_iter().flatten() {
        let value = v.as_str().or_else(|| v["value"].as_str()).unwrap_or_default().to_owned();
        p.values.push(Variable { key: key.clone(), value, build: v["build"] == true, runtime: v["runtime"].as_bool().unwrap_or(true) });
    }
    let mut group = |name: &str, keys: &[(&str, &str)]| {
        c.get(name).filter(|v| v.is_object()).map(|given| {
            let mut out = Map::new();
            for (from, to) in keys {
                let Some(v) = given.get(*from) else { continue };
                let v = if *to == "headers" { pairs(v, "name") } else { v.clone() };
                p.settings.push((format!("{name}.{to}"), v.clone()));
                out.insert((*to).into(), v);
            }
            out
        })
    };
    let (http, monitor) = (group("http", &HTTP), group("monitor", &MONITOR));
    (p.http, p.monitor) = (http, monitor);
    p
}

/// Database services of the environment, by name.
async fn database_ids(app: &App, s: &Service, names: &[String], file: &str) -> anyhow::Result<Vec<String>> {
    let rows: HashMap<String, String> = sqlx::query_as("select name, id from service where environment_id = $1 and type = 'database' and name = any($2)")
        .bind(&s.environment_id)
        .bind(names)
        .fetch_all(&app.db)
        .await?
        .into_iter()
        .collect();
    let missing: Vec<&str> = names.iter().filter(|n| !rows.contains_key(*n)).map(String::as_str).collect();
    if !missing.is_empty() {
        let is = if missing.len() == 1 { "is not a database" } else { "are not databases" };
        bail!("{file}: deploy.backupBefore names {}, which {is} in this environment.", missing.join(", "));
    }
    Ok(names.iter().filter_map(|n| rows.get(n).cloned()).collect())
}

/// Whether the dashboard changed a setting since the file set it. Mounts: one of the file's was removed.
fn changed_here(field: &str, now: &Value, last: &Value) -> bool {
    if field == "runtime.volumes" {
        let has = |p: &Value| now.as_array().is_some_and(|a| a.iter().any(|v| v["mountPath"] == *p));
        return !last.as_array().is_none_or(|l| l.iter().all(has));
    }
    now != last
}

fn shown(v: &Value) -> String {
    let text = match v {
        Value::Null => return "(none)".into(),
        Value::String(s) if s.is_empty() => return "(none)".into(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    if text.chars().count() > 80 { format!("{}...", text.chars().take(77).collect::<String>()) } else { text }
}

fn many(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

#[derive(Default)]
pub struct How<'a> {
    pub deployment_id: Option<&'a str>,
    pub commit: Option<&'a str>,
    pub compose_services: Vec<String>,
    /// At once, from the dashboard: what only matters for a running version does not wait for it.
    pub now: bool,
    /// Every value of the file, also where the dashboard changed it.
    pub force: bool,
    /// The file's value for this one setting; other changes stay.
    pub only: Option<&'a str>,
}

/// Applies the file to a service before it is built, and saves it. True when variables changed.
pub async fn apply(run: &Run, s: &mut Service, file: &File, how: How<'_>) -> anyhow::Result<bool> {
    let (app, log) = (&run.app, &run.log);
    log.step(format!("Applying {}", file.path));
    if s.has_host_access() {
        bail!(
            "This service has host-level access (host paths, host ports or extra privileges), so {} cannot change it. Remove the file, or remove that access in the dashboard.",
            file.path
        );
    }
    let (settings, blocks) = settings_for(s, file, &s.environment_name, &how.compose_services)?;
    let nothing = Value::Null;
    let (was_build, was_runtime) = (s.build.clone().unwrap_or_default(), s.runtime.clone());
    let before = |field: &str| match field.split_once('.') {
        Some(("build", key)) => Some(was_build[key].clone()),
        Some(("runtime", key)) => Some(was_runtime[key].clone()),
        _ => None,
    };
    let previous = s.config_file.clone().filter(Value::is_object);
    let last = previous.as_ref().unwrap_or(&nothing);
    let mut p = plan(&settings, &was_build, &was_runtime, list(last, "mounts"));
    if let Some(names) = &p.backup_before {
        let ids = json!(database_ids(app, s, names, &file.path).await?);
        p.runtime["backupBeforeDeploy"] = ids.clone();
        p.settings.push(("runtime.backupBeforeDeploy".into(), ids));
    }
    let mut kept: Vec<String> = Vec::new();
    for (field, _) in p.settings.iter().filter(|_| !how.force) {
        let (Some(now), Some(set)) = (before(field), list(last, "settings").iter().find(|l| l["field"] == field.as_str())) else { continue };
        if how.only == Some(field) || !changed_here(field, &now, &set["value"]) {
            continue;
        }
        if let Some((group, key)) = field.split_once('.') {
            (if group == "build" { &mut p.build } else { &mut p.runtime })[key] = now;
        }
        kept.push(field.clone());
    }
    if ["cpuLimit", "memoryLimit", "replicas"].iter().any(|k| p.runtime[*k] != was_runtime[*k]) {
        let spread = s.distribution.as_ref();
        let allowed = limits::require_change(app, &s.organization_id, &s.r#type, (&was_runtime, spread), (&p.runtime, spread)).await;
        allowed?;
    }
    let changed: Vec<&(String, Value)> = p
        .settings
        .iter()
        .filter(|(field, value)| {
            !kept.contains(field) && if field == "runtime.volumes" { p.runtime["volumes"] != was_runtime["volumes"] } else { before(field).is_some_and(|was| was != *value) }
        })
        .collect();
    let of_file: Vec<&Value> = p.settings.iter().filter(|(f, _)| f == "runtime.volumes").flat_map(|(_, v)| v.as_array().into_iter().flatten()).collect();
    let mounts: Vec<&Value> = list(&p.runtime, "volumes").iter().map(|m| &m["mountPath"]).filter(|m| of_file.contains(m)).collect();
    let http_keys: Vec<&String> = p.http.iter().flat_map(Map::keys).collect();
    let mut dropped: Vec<&Value> = Vec::new();
    for key in list(last, "httpKeys").iter().chain(list(last, "httpDropped")) {
        if !http_keys.iter().any(|k| key == k.as_str()) && !dropped.contains(&key) {
            dropped.push(key);
        }
    }
    let mut record = json!({
        "path": file.path,
        "text": file.text,
        "appliedAt": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "deploymentId": how.deployment_id,
        "commitSha": how.commit,
        "settings": p.settings.iter().map(|(field, value)| json!({ "field": field, "value": value })).collect::<Vec<_>>(),
        "mounts": mounts,
        "tasks": p.tasks.iter().map(|t| &t.name).collect::<Vec<_>>(),
        "required": p.required,
        "environment": s.environment_name,
        "blocks": blocks,
        "variables": p.values.iter().map(|v| &v.key).collect::<Vec<_>>(),
        "generated": p.generate.iter().map(|(k, _)| k).collect::<Vec<_>>(),
        "httpKeys": http_keys,
        "httpDropped": dropped,
        "variableValues": p.values.iter().map(|v| (v.key.clone(), json!({ "value": v.value, "build": v.build, "runtime": v.runtime }))).collect::<Map<_, _>>(),
    });
    for key in ["taskValues", "httpValues", "monitorValues"] {
        if !last[key].is_null() {
            record[key] = last[key].clone();
        }
    }
    let said = sync_variables(app, &s.id, &p, last, how.force).await?;
    sqlx::query("update service set build = $2, runtime = $3, config_file = $4 where id = $1").bind(&s.id).bind(&p.build).bind(&p.runtime).bind(&record).execute(&app.db).await?;
    let mut parts = vec![many(p.settings.len(), "setting")];
    if !p.tasks.is_empty() {
        parts.push(many(p.tasks.len(), "task"));
    }
    if !p.values.is_empty() || !p.generate.is_empty() {
        parts.push(format!("{} variables", p.values.len() + p.generate.len()));
    }
    let with = if blocks.is_empty() { String::new() } else { format!(" with {}", blocks.join(" and ")) };
    let news = if changed.is_empty() { "nothing changed".to_owned() } else { format!("{} changed", changed.len()) };
    log.line(format!("{}{with}: {}, {news}", file.path, parts.join(", ")));
    for (field, value) in changed.iter().take(15) {
        log.line(format!("  {field}: {} → {}", shown(&before(field).unwrap_or_default()), shown(value)));
    }
    if changed.len() > 15 {
        log.line(format!("  and {} more", changed.len() - 15));
    }
    if !kept.is_empty() {
        log.line(format!("  Kept as changed in the dashboard: {}", kept.iter().filter_map(|k| Some(k.split_once('.')?.1)).collect::<Vec<_>>().join(", ")));
    }
    for line in &said {
        log.line(format!("  {line}"));
    }
    (s.build, s.runtime, s.config_file) = (Some(p.build.clone()), p.runtime.clone(), Some(record));
    if how.now {
        for line in finish_plan(run, s, &p, how.force).await? {
            log.line(format!("  {line}"));
        }
    } else if !p.tasks.is_empty() || p.http.is_some() || p.monitor.is_some() {
        log.line("  Scheduled tasks, HTTP options and the uptime check are updated once the new version is live.");
    }
    Ok(!said.is_empty())
}

/// The build settings a second build uses, for a server of another CPU type.
pub fn build_settings(s: &Service, build: &Value, file: &File) -> anyhow::Result<Value> {
    let (settings, _) = settings_for(s, file, &s.environment_name, &[])?;
    Ok(plan(&settings, build, &s.runtime, &[]).build)
}

/// After a deploy went live: the tasks, HTTP options and uptime check of the file it applied.
pub async fn finish(run: &Run, service_id: &str, deployment_id: &str) -> anyhow::Result<()> {
    let Some(mut s) = Service::load(&run.app.db, service_id).await? else { return Ok(()) };
    let Some(record) = s.config_file.clone().filter(|f| f["deploymentId"] == deployment_id) else { return Ok(()) };
    let text = |key: &str| record[key].as_str().unwrap_or_default().to_owned();
    let file = File { path: text("path"), text: text("text") };
    // It was checked before the build.
    let Ok((settings, _)) = settings_for(&s, &file, &text("environment"), &[]) else { return Ok(()) };
    let p = plan(&settings, &s.build.clone().unwrap_or_default(), &s.runtime, list(&record, "mounts"));
    for line in finish_plan(run, &mut s, &p, false).await? {
        run.log.line(line);
    }
    Ok(())
}

async fn finish_plan(run: &Run, s: &mut Service, p: &Plan, force: bool) -> anyhow::Result<Vec<String>> {
    let app = &run.app;
    let mut record = s.config_file.clone().unwrap_or_default();
    let nothing = Value::Null;
    let last = |key: &str| if force { &nothing } else { &record[key] };
    let mut out = Vec::new();
    // Previews are copies: they never get the schedules.
    if s.parent_service_id.is_none() {
        out.extend(sync_tasks(app, &s.id, &p.tasks, last("taskValues")).await?);
    } else if !p.tasks.is_empty() {
        out.push(format!("Scheduled tasks in {} are left out of pull request previews.", record["path"].as_str().unwrap_or(NAME)));
    }
    out.extend(apply_http(app, s, p.http.as_ref(), &record, last("httpValues")).await?);
    if let Some(m) = &p.monitor {
        out.extend(apply_monitor(app, s, m, last("monitorValues")).await?);
    }
    record["taskValues"] = p.tasks.iter().map(|t| (t.name.clone(), t.recorded())).collect::<Map<_, _>>().into();
    record["httpValues"] = p.http.clone().unwrap_or_default().into();
    record["monitorValues"] = p.monitor.clone().unwrap_or_default().into();
    sqlx::query("update service set config_file = $2 where id = $1").bind(&s.id).bind(&record).execute(&app.db).await?;
    s.config_file = Some(record);
    Ok(out)
}

/// The file's options over the saved ones. One an earlier file set and this one dropped takes its default again.
async fn apply_http(app: &crate::Shared, s: &Service, http: Option<&Map<String, Value>>, record: &Value, last: &Value) -> anyhow::Result<Vec<String>> {
    let gone = list(record, "httpDropped");
    if http.is_none() && gone.is_empty() {
        return Ok(Vec::new());
    }
    let before = s.proxy.clone().filter(Value::is_object);
    let mut next = before.as_ref().and_then(Value::as_object).cloned().unwrap_or_default();
    let changed = |key: &str| last.get(key).is_some_and(|l| before.as_ref().map_or(&Value::Null, |b| &b[key]) != l);
    for key in gone.iter().filter_map(Value::as_str).filter(|k| !changed(k)) {
        next.shift_remove(key);
    }
    for (key, v) in http.into_iter().flatten().filter(|(k, _)| !changed(k)) {
        next.insert(key.clone(), v.clone());
    }
    let next = Value::Object(next);
    if before.as_ref().map_or_else(|| next == json!({}), |b| *b == next) {
        return Ok(Vec::new());
    }
    let write = "update service set proxy = $2 where id = $1";
    sqlx::query(write).bind(&s.id).bind(&next).execute(&app.db).await?;
    match proxy::sync_service(app, &s.id, None).await {
        Ok(_) => Ok(vec!["HTTP options updated".into()]),
        Err(e) => {
            sqlx::query(write).bind(&s.id).bind(&before).execute(&app.db).await?;
            let why = format!("{e:#}");
            let path = record["path"].as_str().unwrap_or(NAME);
            Ok(vec![format!("Warning: the proxy refused the HTTP options in {path}, so the previous ones stay: {}", why.lines().next().unwrap_or_default())])
        }
    }
}

/// The uptime check: made, or changed where the file differs. One deleted in the dashboard stays deleted.
async fn apply_monitor(app: &App, s: &Service, file: &Map<String, Value>, last: &Value) -> anyhow::Result<Vec<String>> {
    let row: Option<(String, String, Value)> = sqlx::query_as(
        "select id, status, jsonb_build_object('enabled', enabled, 'kind', kind, 'path', path, 'expectedStatus', expected_status, 'keyword', keyword,
           'intervalSeconds', interval_seconds, 'timeoutMs', timeout_ms, 'failureThreshold', failure_threshold) from monitor where service_id = $1",
    )
    .bind(&s.id)
    .fetch_optional(&app.db)
    .await?;
    let write = |values: Value| {
        sqlx::query(
            "insert into monitor (id, service_id, enabled, kind, path, expected_status, keyword, interval_seconds, timeout_ms, failure_threshold, status)
             values ($1, $2, coalesce(($3->>'enabled')::boolean, true), coalesce($3->>'kind', 'http'), coalesce($3->>'path', '/'), coalesce($3->>'expectedStatus', '200-399'),
               $3->>'keyword', coalesce(($3->>'intervalSeconds')::int, 60), coalesce(($3->>'timeoutMs')::int, 10000), coalesce(($3->>'failureThreshold')::int, 3), $4)
             on conflict (service_id) do update set enabled = excluded.enabled, kind = excluded.kind, path = excluded.path, expected_status = excluded.expected_status,
               keyword = excluded.keyword, interval_seconds = excluded.interval_seconds, timeout_ms = excluded.timeout_ms, failure_threshold = excluded.failure_threshold,
               status = excluded.status, consecutive_failures = 0, last_checked_at = null",
        )
        .bind(new_id())
        .bind(&s.id)
        .bind(values)
    };
    let Some((_, status, now)) = row else {
        if last.as_object().is_some_and(|l| !l.is_empty()) {
            return Ok(vec!["Uptime check: deleted in the dashboard, so it stays deleted".into()]);
        }
        let on = file.get("enabled") != Some(&json!(false));
        write(Value::Object(file.clone())).bind(if on { "pending" } else { "paused" }).execute(&app.db).await?;
        return Ok(vec!["Uptime check added".into()]);
    };
    let mut next = now.clone();
    for (key, v) in file.iter().filter(|(k, _)| last.get(k.as_str()).is_none_or(|l| now[k.as_str()] == *l)) {
        next[key] = v.clone();
    }
    if next == now {
        return Ok(Vec::new());
    }
    let on = next["enabled"] == true;
    write(next)
        .bind(if !on {
            "paused"
        } else if status == "down" {
            "down"
        } else {
            "pending"
        })
        .execute(&app.db)
        .await?;
    if !on && now["enabled"] == true {
        incidents::resolve(app, &format!("down:{}", s.id), None).await?;
    }
    Ok(vec!["Uptime check updated".into()])
}

/// The file's values are set, and removed once it stops listing them. Generated ones are made while they have no
/// value and never removed: the app may have encrypted data with them.
async fn sync_variables(app: &App, service_id: &str, p: &Plan, last: &Value, force: bool) -> anyhow::Result<Vec<String>> {
    #[derive(FromRow)]
    struct Row {
        id: String,
        key: String,
        value: String,
        build_time: bool,
        runtime: bool,
        literal: bool,
    }
    let before: Vec<&str> = list(last, "variables").iter().filter_map(Value::as_str).collect();
    if p.values.is_empty() && p.generate.is_empty() && before.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Row> = sqlx::query_as("select id, key, value, build_time, runtime, literal from env_var where service_id = $1").bind(service_id).fetch_all(&app.db).await?;
    let row = |key: &str| rows.iter().find(|r| r.key == key);
    let open = |r: &Row| app.cipher.decrypt(&r.value);
    let changed = |key: &str| {
        let Some(was) = last["variableValues"].get(key).filter(|_| !force) else { return false };
        row(key).is_none_or(|r| open(r).as_deref() != was["value"].as_str() || was["build"] != r.build_time || was["runtime"] != r.runtime)
    };
    let mut out = Vec::new();
    let mut tx = app.db.begin().await?;
    let write = "insert into env_var (id, service_id, key, value, build_time, runtime, literal) values ($1, $2, $3, $4, $5, $6, true)
                 on conflict (service_id, key) do update set value = excluded.value, build_time = excluded.build_time, runtime = excluded.runtime, literal = true";
    for v in &p.values {
        let now = row(&v.key);
        if changed(&v.key) {
            out.push(format!("{} kept as {} in the dashboard", v.key, if now.is_some() { "changed" } else { "deleted" }));
            continue;
        }
        if now.is_some_and(|r| open(r).as_ref() == Some(&v.value) && r.build_time == v.build && r.runtime == v.runtime && r.literal) {
            continue;
        }
        sqlx::query(write).bind(new_id()).bind(service_id).bind(&v.key).bind(app.cipher.encrypt(&v.value)).bind(v.build).bind(v.runtime).execute(&mut *tx).await?;
        out.push(format!("{} {}", v.key, if now.is_some() { "updated" } else { "set" }));
    }
    for (key, kind) in &p.generate {
        let now = row(key);
        if now.and_then(open).is_some_and(|v| !v.is_empty()) {
            continue;
        }
        let (build, runtime) = now.map_or((false, true), |r| (r.build_time, r.runtime));
        sqlx::query(write).bind(new_id()).bind(service_id).bind(key).bind(app.cipher.encrypt(&generated(kind))).bind(build).bind(runtime).execute(&mut *tx).await?;
        out.push(format!("{key} generated"));
    }
    let listed = |k: &str| p.values.iter().any(|v| v.key == k) || p.generate.iter().any(|(g, _)| g == k);
    for key in before.into_iter().filter(|k| !listed(k) && !changed(k)) {
        if let Some(r) = row(key) {
            sqlx::query("delete from env_var where id = $1").bind(&r.id).execute(&mut *tx).await?;
        }
        out.push(format!("{key} removed"));
    }
    tx.commit().await?;
    Ok(out)
}

/// Tasks by name. One changed, turned off or deleted in the dashboard since the file set it stays that way.
async fn sync_tasks(app: &App, service_id: &str, tasks: &[Task], last: &Value) -> anyhow::Result<Vec<String>> {
    #[derive(FromRow)]
    struct Row {
        id: String,
        from_file: bool,
        #[sqlx(flatten)]
        task: Task,
    }
    let rows: Vec<Row> = sqlx::query_as("select id, from_file, name, schedule, command, timeout_seconds, enabled, compose_service from scheduled_task where service_id = $1")
        .bind(service_id)
        .fetch_all(&app.db)
        .await?;
    let row = |name: &str| rows.iter().find(|r| r.task.name == name);
    let changed = |name: &str| last.get(name).is_some_and(|was| row(name).is_none_or(|r| r.task.recorded() != *was));
    let mut out = Vec::new();
    let mut tx = app.db.begin().await?;
    for t in tasks {
        let now = row(&t.name);
        if changed(&t.name) {
            out.push(format!("Task \"{}\" kept as {} in the dashboard", t.name, if now.is_some() { "changed" } else { "deleted" }));
            continue;
        }
        if now.is_some_and(|r| r.from_file && r.task == *t) {
            continue;
        }
        let sql = if now.is_some() {
            "update scheduled_task set name = $3, schedule = $4, command = $5, timeout_seconds = $6, enabled = $7, compose_service = $8, from_file = true where id = $1 and service_id = $2"
        } else {
            "insert into scheduled_task (id, service_id, name, schedule, command, timeout_seconds, enabled, compose_service, from_file) values ($1, $2, $3, $4, $5, $6, $7, $8, true)"
        };
        sqlx::query(sql)
            .bind(now.map_or_else(new_id, |r| r.id.clone()))
            .bind(service_id)
            .bind(&t.name)
            .bind(&t.schedule)
            .bind(&t.command)
            .bind(t.timeout_seconds)
            .bind(t.enabled)
            .bind(&t.compose_service)
            .execute(&mut *tx)
            .await?;
        out.push(match now {
            None => format!("Task \"{}\" added ({})", t.name, t.schedule),
            Some(r) if r.from_file => format!("Task \"{}\" updated", t.name),
            Some(_) => format!("Task \"{}\" is now defined in {NAME}", t.name),
        });
    }
    for r in rows.iter().filter(|r| r.from_file && !tasks.iter().any(|t| t.name == r.task.name)) {
        if changed(&r.task.name) {
            sqlx::query("update scheduled_task set from_file = false where id = $1").bind(&r.id).execute(&mut *tx).await?;
            out.push(format!("Task \"{}\" left {NAME}, but was changed in the dashboard: it stays", r.task.name));
        } else {
            sqlx::query("delete from scheduled_task where id = $1").bind(&r.id).execute(&mut *tx).await?;
            out.push(format!("Task \"{}\" removed", r.task.name));
        }
    }
    tx.commit().await?;
    Ok(out)
}

/// The file is gone: the dashboard owns its settings again, as they are.
pub async fn forget(run: &Run, s: &mut Service) -> anyhow::Result<()> {
    let Some(record) = s.config_file.take().filter(Value::is_object) else { return Ok(()) };
    run.log.line(format!("{} is gone: its settings, variables and tasks stay as they are and can be changed in the dashboard.", record["path"].as_str().unwrap_or(NAME)));
    sqlx::query("update scheduled_task set from_file = false where service_id = $1 and from_file").bind(&s.id).execute(&run.app.db).await?;
    sqlx::query("update service set config_file = null where id = $1").bind(&s.id).execute(&run.app.db).await?;
    Ok(())
}

/// Variables the file requires that have no value stop a deploy before it builds.
pub fn require_variables(s: &Service, env: &Env) -> anyhow::Result<()> {
    let Some(record) = &s.config_file else { return Ok(()) };
    let missing: Vec<&str> = list(record, "required").iter().filter_map(Value::as_str).filter(|k| !env.has(k)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let (has, it) = if missing.len() == 1 { ("has", "it") } else { ("have", "them") };
    bail!("{} requires {}, which {has} no value. Add {it} in Variables and deploy again.", record["path"].as_str().unwrap_or(NAME), missing.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(v: Value) -> File {
        File { path: NAME.into(), text: v.to_string() }
    }

    #[test]
    fn blocks_are_merged() {
        let f = file(json!({
            "deploy": { "replicas": 1, "port": 80 }, "tasks": [{ "name": "a", "schedule": "* * * * *", "command": "x" }],
            "environments": { "staging": { "deploy": { "replicas": 2 } } }, "previews": { "tasks": [] },
        }));
        let (got, blocks) = settings(&f, "staging", true).unwrap();
        assert_eq!((got, blocks), (json!({ "deploy": { "replicas": 2, "port": 80 }, "tasks": [] }), vec!["environments.staging".to_owned(), "previews".into()]));
        let twice = file(json!({ "volumes": [{ "name": "a", "path": "/a" }], "files": [{ "path": "/a/", "content": "" }] }));
        assert!(settings(&twice, "x", false).unwrap_err().to_string().ends_with("files[0].path: /a is mounted twice."));
    }

    #[test]
    fn plans() {
        let c = json!({
            "build": { "args": { "A": "1" }, "timeoutMinutes": 5 }, "deploy": { "port": 80, "startCommand": "x" }, "healthcheck": { "path": "/up" }, "resources": { "cpu": 0.5 },
            "volumes": [{ "name": "data", "path": "/data", "readOnly": true }], "files": [{ "path": "/etc/app/a b.yml", "content": "x" }],
            "http": { "headers": { "X-A": "b" }, "cors": ["*"] }, "monitor": { "interval": 60 }, "variables": { "values": { "A": "1", "B": { "value": "2", "build": true } }, "required": ["C"] },
        });
        let runtime =
            json!({ "volumes": [{ "kind": "volume", "source": "old", "mountPath": "/old/" }, { "kind": "volume", "source": "mine", "mountPath": "/mine" }], "replicas": 2 });
        let p = plan(&c, &Value::Null, &runtime, &[json!("/old")]);
        assert_eq!(p.build, json!({ "buildTimeoutMinutes": 5, "buildArgs": [{ "key": "A", "value": "1" }] }));
        assert_eq!(
            p.runtime["volumes"],
            json!([
                { "kind": "volume", "source": "mine", "mountPath": "/mine" },
                { "kind": "volume", "source": "data", "mountPath": "/data", "readOnly": true },
                { "kind": "file", "source": "etc-app-a-b.yml", "mountPath": "/etc/app/a b.yml", "content": "x", "readOnly": true },
            ])
        );
        assert_eq!((&p.runtime["command"], &p.runtime["detectPort"], &p.runtime["replicas"]), (&json!("x"), &json!(false), &json!(2)));
        assert_eq!(p.http.unwrap()["headers"], json!([{ "name": "X-A", "value": "b" }]));
        assert_eq!(p.monitor.unwrap()["intervalSeconds"], 60);
        assert!(p.values[1].build && p.values[1].runtime && !p.values[0].build);
    }
}
