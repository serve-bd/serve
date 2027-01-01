//! serve.json: its values put back over changes made here, and one made of what is set here.

use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    Call, Done, Result,
    services::rules::{default_build, default_runtime},
    told,
};
use crate::{
    access::{permissions::Permission, session::Member},
    dashboard::Service,
    deploy::{
        Run,
        config_file::{self, File, How},
    },
};

async fn service(call: &Call) -> Result<(Member, Service)> {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = Service::find(call.db(), &me, &call.text(0)?).await?;
    Ok((me, s))
}

/// Applies the last file again: all of it, or the value of one setting.
async fn put_back(call: &Call, only: Option<&str>) -> Result<()> {
    let (me, mut s) = service(call).await?;
    let saved = s.config_file.clone().filter(Value::is_object).ok_or_else(|| told("This service has no serve.json applied."))?;
    let path = saved["path"].as_str().unwrap_or("serve.json").to_owned();
    if let Some(field) = only
        && !saved["settings"].as_array().into_iter().flatten().any(|x| x["field"] == field)
    {
        return Err(told(format!("{path} does not set {field}.")));
    }
    let file = File { path: path.clone(), text: saved["text"].as_str().unwrap_or_default().into() };
    let how = How { deployment_id: saved["deploymentId"].as_str(), commit: saved["commitSha"].as_str(), now: true, force: only.is_none(), only, ..How::default() };
    config_file::apply(&Run::quiet(&call.app), &mut s, &file, how).await.map_err(|e| told(format!("{e:#}")))?;
    let what = only.map_or_else(|| "values".into(), |f| format!("value of {}", f.split_once('.').map_or(f, |(_, name)| name)));
    call.log_on(&me, &s, "service.config_reset", format!("Put the {path} {what} back on {}", s.name)).await;
    Ok(())
}

pub async fn reset(call: &Call) -> Done {
    put_back(call, None).await.map(|()| json!({ "ok": true }))
}

pub async fn restore(call: &Call) -> Done {
    put_back(call, Some(&call.text(1)?)).await.map(|()| Value::Null)
}

/// What is set here as a file, to start one from.
pub async fn export(call: &Call) -> Done {
    #[derive(FromRow)]
    struct Task {
        name: String,
        schedule: String,
        command: String,
        timeout_seconds: i32,
        enabled: bool,
        compose_service: Option<String>,
    }
    #[derive(FromRow)]
    struct Monitor {
        enabled: bool,
        kind: String,
        path: String,
        expected_status: String,
        keyword: Option<String>,
        interval_seconds: i32,
        timeout_ms: i32,
        failure_threshold: i32,
    }
    // Files that are mounted can hold private settings, so this is for those who can change them.
    let (_, s) = service(call).await?;
    if !matches!(s.r#type.as_str(), "app" | "compose") {
        return Err(told("serve.json is for apps and stacks."));
    }
    let tasks: Vec<Task> =
        sqlx::query_as("select name, schedule, command, timeout_seconds, enabled, compose_service from scheduled_task where service_id = $1 order by created_at, id")
            .bind(&s.id)
            .fetch_all(call.db())
            .await?;
    let monitor: Option<Monitor> =
        sqlx::query_as("select enabled, kind, path, expected_status, keyword, interval_seconds, timeout_ms, failure_threshold from monitor where service_id = $1 limit 1")
            .bind(&s.id)
            .fetch_optional(call.db())
            .await?;
    let is_stack = s.r#type == "compose";
    let default = (default_build(), default_runtime(None));
    let build = s.build.clone().filter(Value::is_object).unwrap_or_else(default_build);
    let mut out = json!({ "$schema": "https://serve.bd/schema/serve.json" });
    let mut add = |key: &str, v: Option<Value>| {
        if let Some(v) = v {
            out[key] = v;
        }
    };
    if !is_stack {
        app_parts(&build, &s.runtime, &default, &mut add);
    }
    add(
        "tasks",
        Some(
            tasks
                .iter()
                .map(|t| {
                    let mut out = json!({ "name": t.name, "schedule": t.schedule, "command": t.command });
                    if t.timeout_seconds != 3600 {
                        out["timeout"] = t.timeout_seconds.into();
                    }
                    if !t.enabled {
                        out["enabled"] = false.into();
                    }
                    if let Some(name) = t.compose_service.as_ref().filter(|n| is_stack && !n.is_empty()) {
                        out["service"] = json!(name);
                    }
                    out
                })
                .collect::<Vec<_>>()
                .into(),
        )
        .filter(|v: &Value| v.as_array().is_some_and(|a| !a.is_empty())),
    );
    if let Some(p) = s.proxy.as_ref().filter(|p| p.is_object()) {
        let headers = pairs(&p["headers"], "name");
        let v = |key: &str| p[key].clone();
        let none = Value::Null;
        add(
            "http",
            picked(vec![
                ("maxBodySize", v("maxBodySize"), none.clone()),
                ("connectTimeout", v("connectTimeout"), none.clone()),
                ("readTimeout", v("readTimeout"), none.clone()),
                ("websockets", v("websockets"), json!(true)),
                ("buffering", v("buffering"), json!(true)),
                ("headers", headers, none.clone()),
                ("securityHeaders", v("securityHeaders"), json!(false)),
                ("cors", v("corsOrigins"), json!([])),
                ("wwwRedirect", v("wwwRedirect"), json!("none")),
                ("gzip", v("gzip"), json!(true)),
                ("cacheStatic", v("cacheStatic"), json!(false)),
                ("redirects", v("redirects"), json!([])),
            ]),
        );
    }
    if let Some(m) = monitor {
        let all = vec![
            ("enabled", json!(m.enabled), json!(true)),
            ("kind", json!(m.kind), json!("http")),
            ("path", json!(m.path), json!("/")),
            ("expectedStatus", json!(m.expected_status), json!("200-399")),
            ("keyword", json!(m.keyword), Value::Null),
            ("interval", json!(m.interval_seconds), json!(60)),
            ("timeout", json!(m.timeout_ms), json!(10_000)),
            ("failures", json!(m.failure_threshold), json!(3)),
        ];
        add("monitor", picked(all).or_else(|| Some(json!({ "enabled": true }))));
    }
    let text = serde_json::to_string_pretty(&out).map_err(anyhow::Error::from)? + "\n";
    Ok(json!({ "text": text }))
}

/// What differs from the default, and is not empty.
fn picked(all: Vec<(&str, Value, Value)>) -> Option<Value> {
    let mut out = json!({});
    for (key, value, default) in all {
        let empty = value.is_null() || value == "" || value.as_array().is_some_and(Vec::is_empty) || value.as_object().is_some_and(serde_json::Map::is_empty);
        if !empty && value != default {
            out[key] = value;
        }
    }
    out.as_object().is_some_and(|o| !o.is_empty()).then_some(out)
}

/// `[{ key, value }]` as an object.
fn pairs(list: &Value, key: &str) -> Value {
    let all = list.as_array().into_iter().flatten().filter_map(|p| Some((p[key].as_str().filter(|k| !k.is_empty())?.to_owned(), p["value"].clone())));
    Value::Object(all.collect())
}

/// The parts that a stack has in its compose file instead.
fn app_parts(b: &Value, r: &Value, (db, dr): &(Value, Value), add: &mut dyn FnMut(&str, Option<Value>)) {
    let none = || Value::Null;
    let of = |v: &Value, keys: &[(&'static str, &str)]| keys.iter().map(|(name, key)| (*name, v[*key].clone(), none())).collect::<Vec<_>>();
    let mut build = vec![("builder", b["builder"].clone(), db["builder"].clone()), ("dockerfile", b["dockerfile"].clone(), db["dockerfile"].clone())];
    let texts = ["target", "buildpacksBuilder", "installCommand", "buildCommand", "startCommand", "publishDir"];
    build.extend(texts.map(|k| (k, b[k].clone(), none())));
    build.extend([
        ("args", pairs(&b["buildArgs"], "key"), none()),
        ("noCache", b["noCache"].clone(), json!(false)),
        ("timeoutMinutes", b["buildTimeoutMinutes"].clone(), none()),
        ("submodules", b["submodules"].clone(), json!(true)),
        ("watchPaths", b["watchPaths"].clone(), json!([])),
    ]);
    add("build", picked(build));
    let mut deploy = of(r, &[("startCommand", "command"), ("entrypoint", "entrypoint"), ("workingDir", "workingDir"), ("user", "user"), ("port", "port")]);
    deploy.extend([("replicas", r["replicas"].clone(), dr["replicas"].clone()), ("strategy", r["deployStrategy"].clone(), json!("rolling"))]);
    deploy.extend(of(r, &[("drainSeconds", "drainSeconds"), ("preDeployCommand", "preDeployCommand"), ("postDeployCommand", "postDeployCommand")]));
    deploy.push(("restartPolicy", r["restartPolicy"].clone(), dr["restartPolicy"].clone()));
    deploy.extend(of(r, &[("stopSignal", "stopSignal"), ("stopTimeout", "stopTimeout")]));
    deploy.extend([("init", r["init"].clone(), json!(false)), ("restartSchedule", r["restartSchedule"].clone(), none())]);
    add("deploy", picked(deploy));
    let health = [
        ("path", "healthcheckPath"),
        ("port", "healthcheckPort"),
        ("timeout", "healthcheckTimeout"),
        ("interval", "healthcheckInterval"),
        ("startPeriod", "healthcheckStartPeriod"),
        ("status", "healthcheckStatus"),
        ("successes", "healthcheckSuccesses"),
    ];
    add("healthcheck", picked(of(r, &health)));
    let resources = [
        ("cpu", "cpuLimit"),
        ("memory", "memoryLimit"),
        ("memoryReservation", "memoryReservation"),
        ("shm", "shmSize"),
        ("logMaxSizeMb", "logMaxSizeMb"),
        ("logMaxFiles", "logMaxFiles"),
    ];
    add("resources", picked(of(r, &resources)));
    let mounts = |kind: &str| r["volumes"].as_array().into_iter().flatten().filter(|v| v["kind"] == *kind).collect::<Vec<_>>();
    let volumes: Vec<Value> = mounts("volume")
        .into_iter()
        .filter(|v| v["external"] != true)
        .map(|v| {
            let mut out = json!({ "name": v["source"], "path": v["mountPath"] });
            if v["readOnly"] == true {
                out["readOnly"] = true.into();
            }
            out
        })
        .collect();
    let files: Vec<Value> = mounts("file").into_iter().map(|v| json!({ "path": v["mountPath"], "content": v["content"].as_str().unwrap_or_default() })).collect();
    add("volumes", (!volumes.is_empty()).then(|| volumes.into()));
    add("files", (!files.is_empty()).then(|| files.into()));
}
