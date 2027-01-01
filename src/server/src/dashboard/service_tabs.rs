//! The tabs of a service that need more than its frame: variables, security, branches, backups, users and data.

use std::{collections::HashMap, sync::LazyLock};

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use indexmap::IndexSet;
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::FromRow;

use super::{
    service::{Service, run_on},
    service_overview::domains_of,
};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    api::{iso, iso_opt},
    common::{
        error::{Answer, Error},
        settings,
    },
    compose,
    databases::{branches::copy_name, engines::engine},
    mesh::Mesh,
    variables::{refs::reference_name, vars},
};

type Of = Path<(String, String)>;

/// Databases whose data, users and branches Serve can show. InfluxDB has its own web page for its data.
fn has_data_tools(s: &Service) -> bool {
    s.is_database() && s.database.as_ref().is_some_and(|d| d["engine"] != "influxdb")
}

/// What the scans of a service's images found.
pub async fn scan(db: &sqlx::PgPool, s: &Service) -> crate::common::error::Result<Value> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Scan {
        compose_service: Option<String>,
        image: String,
        #[serde(serialize_with = "iso_opt")]
        scanned_at: Option<DateTime<Utc>>,
        error: Option<String>,
        counts: Option<Value>,
        findings: Option<Value>,
    }
    let (images, state, enabled) = tokio::try_join!(
        sqlx::query_as::<_, Scan>(
            "select nullif(compose_service, '') as compose_service, ref as image, scanned_at, error, counts, findings from image_scan where service_id = $1 order by image_scan.compose_service",
        )
        .bind(&s.id)
        .fetch_all(db),
        sqlx::query_scalar::<_, String>("select status from job where type = 'image.scan' and status in ('pending', 'running') and payload->>'serviceId' = $1 order by status desc limit 1")
            .bind(&s.id)
            .fetch_optional(db),
        sqlx::query_scalar::<_, bool>("select image_scan from server where id = $1").bind(&s.server_id).fetch_one(db),
    )?;
    Ok(json!({ "enabled": enabled, "state": state, "images": images }))
}

pub async fn security(State(app): State<Shared>, me: Member, Path((project_id, id)): Of) -> Answer {
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    let mut initial = scan(&app.db, &s).await?;
    let on = initial.as_object_mut().and_then(|o| o.shift_remove("enabled")) == Some(json!(true));
    if !on || s.parent_service_id.is_some() {
        return Err(Error::go(s.href()));
    }
    Ok(Json(json!({
        "serviceId": s.id,
        "running": s.status == "running",
        "initial": initial,
        "source": { "type": s.r#type, "fromImage": s.source()["type"] == "image", "check": s.image_check },
    })))
}

pub async fn branches(State(app): State<Shared>, me: Member, Path((project_id, id)): Of) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Branch {
        id: String,
        name: String,
        database: String,
        status: String,
        error: Option<String>,
        size_bytes: Option<i64>,
        #[serde(serialize_with = "iso_opt")]
        copied_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        #[serde(skip)]
        preview_id: Option<String>,
        #[serde(skip)]
        preview_pr: Option<i32>,
        #[sqlx(skip)]
        preview: Option<Value>,
        scrubbed: bool,
        source_branch_id: Option<String>,
        all_databases: bool,
        extra_databases: Value,
        #[sqlx(skip)]
        consumers: Vec<Consumer>,
    }
    /// A service that uses a branch, by the references in its variables (previews included).
    #[derive(Serialize, Clone)]
    #[serde(rename_all = "camelCase")]
    struct Consumer {
        id: String,
        name: String,
        status: String,
        preview_pr: Option<i32>,
        keys: Vec<String>,
    }
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    if !has_data_tools(&s) || s.parent_service_id.is_some() {
        return Err(Error::not_found("Page"));
    }
    // References use the slug: always unique, unlike a name.
    let name = if s.slug.is_empty() { reference_name(&s.name) } else { s.slug.clone() };
    let (mut rows, values) = tokio::try_join!(
        sqlx::query_as::<_, Branch>(
            "select b.id, b.name, b.database, b.status, b.error, b.size_bytes, b.copied_at, b.created_at, p.id as preview_id, p.preview_pr, b.scrubbed, b.source_branch_id, b.all_databases,
               b.extra_databases
             from database_branch b left join service p on p.id = b.preview_service_id where b.service_id = $1 order by b.created_at",
        )
        .bind(&s.id)
        .fetch_all(&app.db),
        sqlx::query_as::<_, (String, String, String, Option<i32>, String, String)>(
            "select s.id, s.name, s.status, s.preview_pr, v.key, v.value from env_var v join service s on s.id = v.service_id where s.environment_id = $1 order by s.created_at, s.id, v.key",
        )
        .bind(&s.environment_id)
        .fetch_all(&app.db),
    )?;
    let uses = Regex::new(&format!(r"\$\{{\{{\s*{}\.branches\.([a-z0-9-]+)\.[A-Z_]+\s*\}}\}}", regex::escape(&name))).expect("a valid pattern");
    let mut consumers: HashMap<String, Vec<Consumer>> = HashMap::new();
    for (id, name, status, preview_pr, key, value) in values {
        let value = app.cipher.decrypt(&value).unwrap_or_default();
        for found in uses.captures_iter(&value) {
            let list = consumers.entry(found[1].to_owned()).or_default();
            match list.iter_mut().find(|c| c.id == id) {
                Some(c) if c.keys.contains(&key) => {}
                Some(c) => c.keys.push(key.clone()),
                None => list.push(Consumer { id: id.clone(), name: name.clone(), status: status.clone(), preview_pr, keys: vec![key.clone()] }),
            }
        }
    }
    for b in &mut rows {
        b.preview = b.preview_id.as_ref().map(|id| json!({ "id": id, "pr": b.preview_pr }));
        b.consumers = consumers.get(&b.name).cloned().unwrap_or_default();
    }
    let kind = s.database()["engine"].as_str().unwrap_or("postgres");
    Ok(Json(json!({
        "serviceId": s.id,
        "serviceName": s.name,
        "projectId": s.project_id,
        "engine": kind,
        "refName": name,
        "status": s.status,
        "cleanupSql": s.database()["branchCleanupSql"].as_str().unwrap_or_default(),
        // Clean-up SQL after the copy.
        "scrubSupported": matches!(kind, "postgres" | "mysql" | "mariadb" | "clickhouse"),
        "allSupported": matches!(kind, "postgres" | "mysql" | "mariadb" | "mongodb" | "clickhouse"),
        "mainDatabase": s.database()["database"].as_str().unwrap_or_default(),
        "running": s.status == "running",
        "canManage": me.can(Permission::ServicesManage),
        "branches": rows,
    })))
}

/// A value made only of references is not secret; anything with literal text (a password next to a
/// reference) stays here for roles without secret access. replica.pick lists hold literal values
/// (tokens, often), so they count as secret too.
pub fn is_reference(value: &str) -> bool {
    static ONLY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\$\{\{[^}]+\}\})+$").expect("a valid pattern"));
    ONLY.is_match(value.trim()) && !value.to_lowercase().contains("replica.pick(")
}

pub async fn variables(State(app): State<Shared>, me: Member, Path((project_id, id)): Of) -> Answer {
    #[derive(FromRow)]
    struct Var {
        service_id: String,
        key: String,
        value: String,
        build_time: bool,
        runtime: bool,
        literal: bool,
        multiline: bool,
    }
    #[derive(FromRow)]
    struct Sibling {
        id: String,
        name: String,
        slug: String,
        hostname: Option<String>,
        r#type: String,
        server_id: String,
        server_name: String,
        is_preview: bool,
        runtime: Value,
        database: Option<Value>,
        compose: Option<Value>,
        distribution: Option<Value>,
    }
    let db = &app.db;
    let s = Service::open(db, &me, &project_id, &id).await?;
    let show = me.can(Permission::VariablesViewSecrets);
    let (values, shared, server_keys, siblings, mesh) = tokio::try_join!(
        async {
            Ok(sqlx::query_as::<_, Var>(
                "select v.service_id, v.key, v.value, v.build_time, v.runtime, v.literal, v.multiline from env_var v join service s on s.id = v.service_id where s.environment_id = $1 order by v.key",
            )
            .bind(&s.environment_id)
            .fetch_all(db)
            .await?)
        },
        async {
            Ok(sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
                "select key, environment_id, project_id from shared_var where environment_id = $1 or project_id = $2 or organization_id = $3 order by key",
            )
            .bind(&s.environment_id)
            .bind(&s.project_id)
            .bind(&me.org.id)
            .fetch_all(db)
            .await?)
        },
        async {
            Ok(sqlx::query_scalar::<_, String>("select key from server_var where server_id = $1 and organization_id = $2 order by key")
                .bind(&s.server_id)
                .bind(&me.org.id)
                .fetch_all(db)
                .await?)
        },
        async {
            Ok(sqlx::query_as::<_, Sibling>(
                "select s.id, s.name, s.slug, s.hostname, s.type, s.server_id, v.name as server_name, s.parent_service_id is not null as is_preview, s.runtime, s.database, s.compose, s.distribution
                 from service s join server v on v.id = s.server_id where s.environment_id = $1 order by s.created_at, s.id",
            )
            .bind(&s.environment_id)
            .fetch_all(db)
            .await?)
        },
        Mesh::load(db),
    )?;
    let ids: Vec<&str> = siblings.iter().map(|x| x.id.as_str()).collect();
    let domains = domains_of(db, &ids).await?;
    let of = |id: &str| domains.iter().filter(|d| d.service_id == id).collect::<Vec<_>>();
    let mut references = Vec::new();
    // Its own values. PORT is set anyway, and a variable named like a value would hide it.
    let own: Vec<String> = s.values().provided(&of(&s.id), &app.cipher).into_keys().filter(|k| k.starts_with("SERVE_") && k != "SERVE_SERVICE_NAME").collect();
    let has_domain = own.iter().any(|k| k.starts_with("SERVE_PUBLIC"));
    references.push(json!({
        "name": "@self",
        "label": "This service",
        "note": if has_domain { "Its own domain and private name" } else { "Its private name (add a domain for its public URL)" },
        "addAs": own.iter().map(|k| (k.clone(), json!(k.strip_prefix("SERVE_")))).collect::<Map<_, _>>(),
        "keys": own,
        "own": true,
    }));
    let group = |name: &str, label: &str, keys: Vec<&str>| {
        let keys: IndexSet<&str> = keys.into_iter().collect();
        (!keys.is_empty()).then(|| json!({ "name": name, "label": label, "keys": keys }))
    };
    let mut of_environment: Vec<&str> = shared.iter().filter(|(_, env, _)| env.as_ref() == Some(&s.environment_id)).map(|(k, ..)| k.as_str()).collect();
    of_environment.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    references.extend(group("environment", "Environment variables", of_environment));
    let servers = s.servers();
    // Previews come and go with their pull request: nothing should reference them.
    for x in siblings.iter().filter(|x| x.id != s.id && !x.is_preview) {
        // Names two services share do not resolve; the unique slug does.
        let same_name = siblings.iter().filter(|y| reference_name(&y.name) == reference_name(&x.name)).count() > 1;
        let reachable = mesh.reaches(&servers, &x.server_id, &run_on(&x.server_id, x.distribution.as_ref().filter(|_| x.r#type == "app")));
        // On another server, or reachable from this service's main server but not from one of its extra ones.
        let elsewhere = x.server_id != s.server_id || !reachable;
        let provided = vars::Source {
            name: &x.name,
            slug: &x.slug,
            hostname: x.hostname.as_deref(),
            kind: &x.r#type,
            runtime: &x.runtime,
            database: x.database.as_ref(),
            compose: x.compose.as_ref(),
        }
        .provided(&of(&x.id), &app.cipher);
        // A value made of references is filled in where its own service deploys, so it is not offered.
        let saved = values.iter().filter(|v| v.service_id == x.id && (v.literal || !app.cipher.decrypt(&v.value).unwrap_or_default().contains("${{"))).map(|v| v.key.as_str());
        let keys: IndexSet<&str> = provided.keys().map(String::as_str).filter(|k| !k.starts_with("SERVE_SERVICE")).chain(saved).collect();
        let mut entry = json!({ "name": if same_name { &x.slug } else { &x.name }, "keys": keys, "warn": elsewhere && !reachable });
        if same_name {
            entry["label"] = format!("{} ({})", x.name, x.slug).into();
        }
        if elsewhere {
            entry["note"] = if reachable {
                format!("On {}, over the private network", x.server_name)
            } else {
                format!("On {}: private names need both servers in the same private network", x.server_name)
            }
            .into();
        }
        references.push(entry);
    }
    let scoped = |of_project: bool| shared.iter().filter(|(_, env, project)| env.is_none() && project.is_some() == of_project).map(|(k, ..)| k.as_str()).collect::<Vec<_>>();
    references.extend(group("project", "Project variables", scoped(true)));
    references.extend(group("org", "Organization variables", scoped(false)));
    references.extend(group("server", "Server variables", server_keys.iter().map(String::as_str).collect()));
    let is_app = s.r#type == "app";
    if is_app {
        // Different in each replica: shard a bot or split work, e.g. SHARD_ID=${{replica.index}}.
        references.push(json!({
            "name": "replica",
            "label": "This replica",
            "note": "Different in each replica, like SHARD_ID",
            "keys": ["index", "number", "count"],
            "addAs": { "index": "REPLICA_INDEX", "number": "REPLICA_NUMBER", "count": "REPLICA_COUNT" },
        }));
    }
    let initial: Vec<Value> = values
        .iter()
        .filter(|v| v.service_id == s.id)
        .map(|v| {
            let value = app.cipher.decrypt(&v.value).unwrap_or_default();
            if show || is_reference(&value) {
                let multiline = v.multiline || value.contains('\n');
                json!({ "key": v.key, "value": value, "buildTime": v.build_time, "runtime": v.runtime, "literal": v.literal, "multiline": multiline })
            } else {
                json!({ "key": v.key, "value": "", "buildTime": v.build_time, "runtime": v.runtime, "literal": v.literal, "multiline": v.multiline, "hidden": true, "from": v.key })
            }
        })
        .collect();
    let sealed = |vars: &Value| -> Vec<Value> {
        let one = |(key, value): (&String, &Value)| {
            let value = value.as_str().and_then(|v| app.cipher.decrypt(v)).unwrap_or_default();
            if show || is_reference(&value) { json!({ "key": key, "value": value }) } else { json!({ "key": key, "value": "", "hidden": true }) }
        };
        vars.as_object().into_iter().flatten().map(one).collect()
    };
    let replicas = s.runtime["replicas"].as_i64().filter(|n| *n != 0).unwrap_or(1).clamp(1, 20)
        * (1 + s.distribution.as_ref().and_then(|d| d["extraServerIds"].as_array()).map_or(0, |a| a.len() as i64));
    let of_previews = s.preview_vars.as_ref().filter(|v| !v.is_null());
    let file = s.config_file.as_ref().filter(|f| !f.is_null());
    let mut from_file = file.map(|f| json!({ "path": f["path"], "values": f["variables"] }));
    for key in ["generated", "required"] {
        if let (Some(out), Some(value)) = (&mut from_file, file.and_then(|f| f.get(key))) {
            out[key] = value.clone();
        }
    }
    let of_file = s.compose.as_ref().and_then(|c| c["content"].as_str()).map(compose::variables).unwrap_or_default();
    Ok(Json(json!({
        "serviceId": s.id,
        "type": s.r#type,
        "status": s.status,
        "initial": initial,
        "replicas": if is_app { replicas } else { 0 },
        "replicaVars": s.replica_vars.as_ref().and_then(Value::as_object).into_iter().flatten().map(|(n, vars)| (n.clone(), sealed(vars).into())).collect::<Map<_, _>>(),
        "previewVars": (s.can_have_previews() && (s.previews_enabled || of_previews.is_some())).then(|| of_previews.map(&sealed).unwrap_or_default()),
        "previewDatabaseVariable": s.preview_database.as_ref().map(|p| &p["variable"]),
        "fromFile": from_file,
        "canEdit": me.can(Permission::VariablesEdit),
        "canSeeSecrets": show,
        "references": references,
        "composeVars": of_file.iter().filter(|v| !v.has_default).map(|v| &v.name).collect::<Vec<_>>(),
        "composeRequired": of_file.iter().filter(|v| v.required).collect::<Vec<_>>(),
    })))
}

/// The backups pages. What only the running containers know (storage, databases) the page asks for itself.
pub async fn backups(State(app): State<Shared>, me: Member, Path((project_id, id)): Of) -> Answer {
    #[derive(FromRow, Serialize)]
    struct Destination {
        id: String,
        name: String,
        bucket: String,
    }
    let db = &app.db;
    let s = Service::open(db, &me, &project_id, &id).await?;
    // Backups hold the database's data: only roles that may manage them see the page.
    me.need(Permission::DatabasesBackups)?;
    let destinations: Vec<Destination> =
        sqlx::query_as("select id, name, bucket from s3_destination where organization_id = $1 order by created_at, id").bind(&me.org.id).fetch_all(db).await?;
    let timezone = settings::get(db, "timezone").await?.unwrap_or_else(|| json!("UTC"));
    let Some(cfg) = &s.database else {
        let databases = s.compose.as_ref().and_then(|c| c["content"].as_str()).map(compose::databases).unwrap_or_default();
        // The browser gets whether a backup is encrypted, never the (encrypted) passphrase itself.
        let mut configs = s.compose_backups.as_ref().and_then(Value::as_object).cloned().unwrap_or_default();
        for config in configs.values_mut().filter_map(Value::as_object_mut) {
            let encrypted = config.remove("passphrase").is_some_and(|p| p.as_str().is_some_and(|p| !p.is_empty()));
            config.insert("encrypted".into(), encrypted.into());
        }
        let mut orphaned: Vec<String> =
            sqlx::query_scalar("select distinct target from backup where service_id = $1 and target is not null order by 1").bind(&s.id).fetch_all(db).await?;
        orphaned.retain(|t| !configs.contains_key(t));
        return Ok(Json(json!({
            "stack": {
                "serviceId": s.id,
                "slug": s.slug,
                "stack": s.r#type == "compose",
                "isAdmin": me.is_admin,
                "running": s.status == "running",
                "configs": configs,
                "orphaned": orphaned,
                "databases": databases.iter().map(|(name, _, image)| json!({ "key": format!("db:{name}"), "kind": "db", "name": name, "detail": image, "containers": [name] })).collect::<Vec<_>>(),
                "destinations": destinations,
                "timezone": timezone,
            },
        })));
    };
    // Uploads go through the dashboard's proxy on the server Serve runs on, with its limit.
    let max_upload = match settings::get(db, "dashboardDomain").await?.filter(|d| d.as_str().is_some_and(|d| !d.is_empty())) {
        None => None,
        Some(_) => {
            let limit: Option<String> = sqlx::query_scalar("select proxy_config->'nginx'->>'maxBodySize' from server where id = 'local'").fetch_optional(db).await?.flatten();
            Some(limit.filter(|l| !l.is_empty()).unwrap_or_else(|| "100m".into()))
        }
    };
    let kind = cfg["engine"].as_str().unwrap_or_default();
    // Plain SQL dumps carry users too (a whole-server dump).
    let is_sql = matches!(kind, "postgres" | "mysql" | "mariadb");
    let extensions: &[&str] = match kind {
        "postgres" => &[".dump", ".dmp", ".backup", ".sql", ".sql.gz", ".dump.gz", ".dmp.gz"],
        "mongodb" => &[".archive.gz", ".gz"],
        "redis" | "valkey" => &[".rdb"],
        "influxdb" => &[".tar", ".tar.gz", ".tgz"],
        _ => &[".sql", ".sql.gz"],
    };
    let filled = |key: &str| cfg[key].as_str().is_some_and(|v| !v.is_empty());
    let is_on = |key: &str| cfg[key] == true;
    let mut data = json!({
        "serviceId": s.id,
        "isAdmin": me.is_admin,
        "running": s.status == "running",
        "engineLabel": engine(kind).map(|e| &e.label),
        "restoresUsers": is_sql || kind == "mongodb",
        "extensions": extensions,
        "maxUpload": max_upload,
        "schedule": cfg["backupSchedule"],
        "retentionS3": cfg["backupRetentionS3"],
        "keepLocal": cfg["backupLocal"] != false,
        "timeoutMinutes": cfg["backupTimeoutMinutes"],
        "lowPriority": is_on("backupLowPriority"),
        "encrypted": filled("backupPassphrase"),
        "verify": is_on("backupVerify"),
        "copyDestinationIds": if cfg["backupCopyDestinationIds"].is_array() { cfg["backupCopyDestinationIds"].clone() } else { json!([]) },
        "s3DestinationId": cfg["s3DestinationId"],
        "destinations": destinations,
        "timezone": timezone,
    });
    if let Some(retention) = cfg.get("backupRetention") {
        data["retention"] = retention.clone();
    }
    if is_sql {
        data["users"] = is_on("backupUsers").into();
    }
    Ok(Json(json!({ "database": data, "engine": kind })))
}

/// The users page. The logins live inside the database: the page reads them from it on every visit.
pub async fn users(State(app): State<Shared>, me: Member, Path((project_id, id)): Of) -> Answer {
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    let kind = s.database()["engine"].as_str().unwrap_or_default();
    if !s.is_database() || !USER_ENGINES.contains(&kind) || s.parent_service_id.is_some() {
        return Err(Error::not_found("Page"));
    }
    Ok(Json(json!({
        "serviceId": s.id,
        "serviceName": s.name,
        "engine": kind,
        "running": s.status == "running",
        "mainDatabase": s.database()["database"],
        "canManage": me.can(Permission::ServicesManage),
        "canSecrets": me.can(Permission::VariablesViewSecrets),
    })))
}

/// The data page. The tables live inside the database: the page reads them from it on every visit.
pub async fn data(State(app): State<Shared>, me: Member, Path((project_id, id)): Of) -> Answer {
    // Reading the data is like opening a shell on the database.
    me.need(Permission::ConsoleAccess)?;
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    if !has_data_tools(&s) {
        return Err(Error::not_found("Page"));
    }
    // Branches with their data in place: each is a database (a number on Redis) of this server.
    let branches: Vec<(String, String, Value)> =
        sqlx::query_as("select name, database, extra_databases from database_branch where service_id = $1 and status in ('ready', 'resetting') order by name")
            .bind(&s.id)
            .fetch_all(&app.db)
            .await?;
    let branches: Vec<Value> = branches
        .into_iter()
        .map(|(name, database, extra)| {
            let copies: Vec<Value> = extra.as_array().into_iter().flatten().filter_map(Value::as_str).map(|d| json!({ "original": d, "database": copy_name(d, &name) })).collect();
            json!({ "name": name, "database": database, "copies": copies })
        })
        .collect();
    Ok(Json(json!({
        "serviceId": s.id,
        "serviceName": s.name,
        "engine": s.database()["engine"],
        "running": s.status == "running",
        "mainDatabase": s.database()["database"],
        // Changing the data also needs the permission to manage services.
        "canWrite": me.can(Permission::ServicesManage),
        "branches": branches,
    })))
}

/// Engines whose logins the users page manages.
const USER_ENGINES: [&str; 5] = ["postgres", "mysql", "mariadb", "mongodb", "clickhouse"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_references_are_shown_to_everyone() {
        for (value, shown) in [
            ("${{db.URL}}", true),
            (" ${{ db.URL }}${{A}} ", true),
            ("${{db.URL}}x", false),
            ("${{replica.pick(a,b)}}", false),
            ("${{ Replica.PICK(a) }}", false),
            ("", false),
            ("${{a}}\n", true),
        ] {
            assert_eq!(is_reference(value), shown, "{value:?}");
        }
    }
}
