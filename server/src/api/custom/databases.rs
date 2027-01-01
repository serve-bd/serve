use regex::Regex;
use serde_json::{Map, Value, json};

use super::{or_ok, over};
use crate::{
    access::permissions::Permission,
    api::router::{Done, Req},
    common::error::Result,
    databases::{addons, names},
    variables::vars::{Login, Reach, database_url},
};

pub async fn connection(c: &Req) -> Done {
    let (s, app) = (c.database().await?, &c.app);
    let secrets = c.auth.can(Permission::VariablesViewSecrets);
    // The password, a token, and every address: they have it in them.
    let hidden = Regex::new("PASSWORD|TOKEN|_URL(_|$)").expect("the pattern is valid");
    let cfg = s.database();
    let text = |k: &str| cfg[k].as_str().unwrap_or_default();
    let outside = if secrets { names::outside(app, &s).await? } else { None };
    let public = outside.map(|o| {
        let password = app.cipher.decrypt(text("password")).unwrap_or_default();
        let login = Login { username: text("username"), password: &password, database: text("database") };
        database_url(cfg, login, &o.host, o.port, Reach { public: true, verified: o.verified, ..Reach::default() })
    });
    let vars: Map<String, Value> = s.values().provided(&[], &app.cipher).into_iter().filter(|(k, _)| secrets || !hidden.is_match(k)).map(|(k, v)| (k, v.into())).collect();
    Ok(json!({ "connection": { "engine": cfg["engine"], "variables": vars, "publicPort": cfg["publicPort"], "domain": cfg["domain"], "publicUrl": public } }).into())
}

pub async fn update(c: &Req) -> Done {
    c.database().await?;
    let id = c.param("serviceId");
    let mut next = c.body.as_object().cloned().unwrap_or_default();
    let apply = next.shift_remove("apply") == Some(json!(true));
    let done = c.act("databases/updateDatabaseSettings", vec![id.into(), next.into()]).await?;
    if apply {
        c.act("services/applyDatabaseChanges", vec![id.into()]).await?;
    }
    Ok(or_ok(done).into())
}

pub async fn replicas(c: &Req) -> Done {
    let s = c.database().await?;
    let status = c.act("databases/databaseAddonStatus", vec![json!(s.id)]).await?;
    let now = |id: &str| status["replicas"].as_array().into_iter().flatten().find(|r| r["id"] == id).cloned().unwrap_or_default();
    let all: Vec<Value> = addons::instances(&s)
        .into_iter()
        .map(|r| {
            let live = now(&r.id);
            json!({ "id": r.id, "serverId": r.server_id, "state": live["state"].as_str().unwrap_or("stopped"), "lagSeconds": live["lagSeconds"], "error": live["error"] })
        })
        .collect();
    Ok(json!({ "replicas": all }).into())
}

pub async fn pooler(c: &Req) -> Done {
    let s = c.database().await?;
    let now = &s.database()["pooler"];
    let pick = |k: &str, usual: Value| [&c.body[k], &now[k]].into_iter().find(|v| !v.is_null()).cloned().unwrap_or(usual);
    let next = json!({
        "enabled": c.body["enabled"], "mode": pick("mode", json!("transaction")), "poolSize": pick("poolSize", json!(20)), "maxClients": pick("maxClients", json!(1000)),
    });
    Ok(c.act("databases/setDatabasePooler", vec![json!(s.id), next]).await?.into())
}

pub async fn branches(c: &Req) -> Done {
    let id = c.database().await?.id;
    let sql = "select id, name, database, username, status, error, size_bytes as \"sizeBytes\", scrubbed as \"personalDataHidden\", source_branch_id as \"sourceBranchId\",
         all_databases as \"allDatabases\", extra_databases as \"extraDatabases\", copied_at as \"copiedAt\", preview_service_id as \"previewServiceId\", created_at as \"createdAt\"
       from database_branch where service_id = $1 order by name";
    Ok(json!({ "branches": c.rows(sql, &[&id]).await? }).into())
}

pub async fn delete_branch(c: &Req) -> Done {
    Ok(or_ok(c.act("database-branches/deleteDatabaseBranch", vec![c.param("branchId").into(), json!({ "withChildren": c.query["children"] == "true" })]).await?).into())
}

pub async fn query(c: &Req) -> Done {
    c.database().await?;
    if c.body["readOnly"] == false {
        c.need(Permission::ServicesManage)?;
    }
    Ok(c.act("database-explorer/explorerQuery", vec![c.param("serviceId").into(), c.body.clone()]).await?.into())
}

/* Tasks */

const TASK: &str = "select id, service_id as \"serviceId\", name, schedule, command, compose_service as \"composeService\", enabled, timeout_seconds as \"timeoutSeconds\",
    last_run_at as \"lastRunAt\", last_status as \"lastStatus\" from scheduled_task";

pub async fn tasks(c: &Req) -> Done {
    let id = c.service().await?.id;
    Ok(json!({ "tasks": c.rows(&format!("{TASK} where service_id = $1 order by name"), &[&id]).await? }).into())
}

async fn task(c: &Req) -> Result<Value> {
    c.task().await?;
    c.row(&format!("{TASK} where id = $1"), &[c.param("taskId")], "Task").await
}

pub async fn change_task(c: &Req) -> Done {
    let now = task(c).await?;
    let mut rest = c.body.as_object().cloned().unwrap_or_default();
    let enabled = rest.shift_remove("enabled");
    if !rest.is_empty() {
        let mut next = json!({});
        for k in ["name", "schedule", "command", "composeService", "timeoutSeconds"] {
            next[k] = now[k].clone();
        }
        c.act("tasks/saveTask", vec![now["serviceId"].clone(), now["id"].clone(), over(next, &rest.into())]).await?;
    }
    if let Some(on) = enabled {
        c.act("tasks/toggleTask", vec![now["id"].clone(), on]).await?;
    }
    Ok(json!({ "task": task(c).await? }).into())
}

pub async fn runs(c: &Req) -> Done {
    c.task().await?;
    let sql = "select id, trigger, status, exit_code as \"exitCode\", output, started_at as \"startedAt\", finished_at as \"finishedAt\" from task_run where task_id = $1 order by started_at desc limit 50";
    Ok(json!({ "runs": c.rows(sql, &[c.param("taskId")]).await? }).into())
}

pub async fn monitor(c: &Req) -> Done {
    let id = c.service().await?.id;
    let sql = "select json_build_object('enabled', enabled, 'kind', kind, 'url', url, 'path', path, 'expectedStatus', expected_status, 'keyword', keyword, 'intervalSeconds', interval_seconds,
         'timeoutMs', timeout_ms, 'failureThreshold', failure_threshold) as monitor, status, consecutive_failures as \"consecutiveFailures\", last_checked_at as \"lastCheckedAt\",
         last_latency_ms as \"lastLatencyMs\", last_error as \"lastError\" from monitor where service_id = $1";
    Ok(c.rows(sql, &[&id]).await?.pop().unwrap_or_else(|| json!({ "monitor": null })).into())
}
