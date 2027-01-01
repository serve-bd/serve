//! The API's routes of services, without backups, deploys and consoles.

use serde_json::{Map, Value, json};

use super::{or_ok, over};
use crate::{
    access::permissions::Permission,
    api::router::{Done, Req, bad, status},
    common::error::Result,
    compose::mounts as storage,
    dashboard::{self, prefer_https, request_log_config},
    deploy::config_file,
    monitoring::request_log::{self as log, Filter},
};

async fn view(c: &Req) -> Result<Value> {
    let mut v = c.read(&format!("/services/{}", c.param("serviceId"))).await?["service"].take();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| k != "domains" && k != "variables");
    }
    Ok(v)
}

pub async fn create(c: &Req) -> Done {
    let action = match c.body["type"].as_str() {
        Some("app") => "services/createAppService",
        Some("database") => "services/createDatabaseService",
        _ => "services/createComposeService",
    };
    let mut input = c.body.clone();
    input.as_object_mut().map(|o| o.shift_remove("type"));
    Ok(c.act(action, vec![input]).await?.into())
}

pub async fn update(c: &Req) -> Done {
    c.service().await?;
    c.act("services/updateService", vec![c.param("serviceId").into(), c.body.clone()]).await?;
    Ok(json!({ "service": view(c).await? }).into())
}

pub async fn validate(c: &Req) -> Done {
    let b = &c.body;
    let wrong = |errors: Vec<String>| json!({ "valid": false, "errors": errors });
    let text = b["text"].as_str().unwrap_or_default();
    let environment = b["environment"].as_str().filter(|e| !e.is_empty());
    Ok(match config_file::checked(text, environment.unwrap_or_default(), b["preview"] == true && environment.is_some()) {
        Err(errors) => wrong(errors),
        Ok(_) if environment.is_none() => json!({ "valid": true, "errors": [] }),
        Ok((settings, blocks)) => json!({ "valid": true, "errors": [], "blocks": blocks, "settings": settings }),
    }
    .into())
}

/* HTTP options */

pub async fn proxy(c: &Req) -> Done {
    Ok(json!({ "options": dashboard::proxy_form(c.service().await?.proxy.as_ref()) }).into())
}

/// The saved options as the form sends them, so that a change can leave fields out.
fn as_sent(saved: Option<&Value>) -> Value {
    let Some(mut o) = saved.and_then(Value::as_object).cloned() else { return json!({}) };
    let (login, guests) = (o.shift_remove("basicAuth").unwrap_or_default(), o.shift_remove("guests").unwrap_or_default());
    let sticky = o.shift_remove("sticky") == Some(json!(true));
    for raw in ["customDirectives", "caddyDirectives", "traefikMiddlewares"] {
        o.shift_remove(raw);
    }
    if o.get("balancing").is_none_or(Value::is_null) {
        o.insert("balancing".into(), if sticky { json!("sticky") } else { json!("round-robin") });
    }
    o.insert("basicAuth".into(), if login.is_object() { json!({ "enabled": true, "username": login["username"] }) } else { json!({ "enabled": false }) });
    o.insert("guests".into(), guests.as_array().into_iter().flatten().map(|g| json!({ "id": g["id"], "email": g["email"] })).collect());
    o.into()
}

pub async fn save_proxy(c: &Req) -> Done {
    let mut saved = as_sent(c.service().await?.proxy.as_ref());
    // The old switch alone: it says how to balance, as it did before there was a choice.
    if c.body.get("sticky").is_some() && c.body.get("balancing").is_none() {
        saved.as_object_mut().map(|o| o.shift_remove("balancing"));
    }
    c.act("service-proxy/updateServiceProxy", vec![c.param("serviceId").into(), over(saved, &c.body)]).await?;
    proxy(c).await
}

/* Previews, approval, moves */

pub async fn preview_database(c: &Req) -> Done {
    c.service().await?;
    c.service_of(c.body["sourceServiceId"].as_str().unwrap_or_default()).await?;
    Ok(or_ok(c.act("environments/savePreviewDatabase", vec![c.param("serviceId").into(), c.body.clone()]).await?).into())
}

pub async fn approval(c: &Req) -> Done {
    let id = c.service().await?.id;
    let mode: Option<String> = sqlx::query_scalar("select deploy_approval from service where id = $1").bind(id).fetch_one(&c.app.db).await?;
    Ok(json!({ "mode": mode }).into())
}

pub async fn set_approval(c: &Req) -> Done {
    c.service().await?;
    c.act("deploy-rules/setServiceApproval", vec![c.param("serviceId").into(), c.body["mode"].clone()]).await?;
    Ok(json!({ "mode": c.body["mode"] }).into())
}

pub async fn redeploy(c: &Req) -> Done {
    let mut ids: Vec<&str> = Vec::new();
    for id in c.body["serviceIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !ids.contains(&id) {
            c.service_of(id).await?;
            ids.push(id);
        }
    }
    Ok(c.act("databases/redeployServices", vec![json!(ids)]).await?.into())
}

pub async fn move_to(c: &Req) -> Done {
    c.service().await?;
    let how = c.body.get("force").map_or_else(|| json!({}), |f| json!({ "force": f }));
    Ok(or_ok(c.act("services/moveService", vec![c.param("serviceId").into(), c.body["serverId"].clone(), how]).await?).into())
}

pub async fn webhook_secret(c: &Req) -> Done {
    let id = c.service().await?.id;
    c.act("services/regenerateWebhookSecret", vec![json!(id)]).await?;
    let secret: Option<String> = sqlx::query_scalar("select webhook_secret from service where id = $1").bind(&id).fetch_one(&c.app.db).await?;
    let secret = secret.filter(|_| c.auth.can(Permission::VariablesViewSecrets));
    let base = prefer_https(c.base().await?).await;
    Ok(json!({
        "ok": true,
        "webhookSecret": secret,
        "deployHookUrl": format!("{base}/api/deploy-hooks/{id}?token={}", secret.as_deref().unwrap_or("********")),
        "webhookUrl": format!("{base}/api/webhooks/git/{id}"),
    })
    .into())
}

pub async fn remove_preview(c: &Req) -> Done {
    let id = c.param("previewId");
    c.service_of(id).await?;
    c.act("services/removePreviewService", vec![id.into()]).await?;
    Ok(json!({ "ok": true }).into())
}

/* A stack's storage */

async fn stack_file(c: &Req) -> Result<String> {
    let s = c.service().await?;
    let file = s.compose.as_ref().filter(|_| s.r#type == "compose").ok_or_else(|| bad("Not a compose service."))?;
    Ok(file["content"].as_str().unwrap_or_default().to_owned())
}

pub async fn mounts(c: &Req) -> Done {
    Ok(json!({ "services": storage::read(&stack_file(c).await?).map_err(|e| bad(format!("{e:#}")))? }).into())
}

pub async fn save_mounts(c: &Req) -> Done {
    stack_file(c).await?;
    Ok(or_ok(c.act("compose-storage/saveComposeMounts", vec![c.param("serviceId").into(), c.param("name").into(), c.body["mounts"].clone()]).await?).into())
}

/* Variables */

pub async fn save_variables(c: &Req) -> Done {
    c.service().await?;
    c.need_deploy()?;
    Ok(c.act("services/saveEnvVars", vec![c.param("serviceId").into(), c.body["variables"].clone(), c.body["redeploy"].clone()]).await?.into())
}

/// Changes some, and keeps the others: null removes one.
pub async fn change_variables(c: &Req) -> Done {
    let id = c.service().await?.id;
    c.need_deploy()?;
    let changes = c.body["variables"].as_object().cloned().unwrap_or_default();
    let is_name = |k: &str| k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && k.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    if let Some(k) = changes.keys().find(|k| !is_name(k)) {
        return Err(bad(format!("body.variables.{k}: Invalid variable name")));
    }
    let stored = c.rows("select key, build_time as \"buildTime\", runtime, literal, multiline from env_var where service_id = $1", &[&id]).await?;
    let mut next: Vec<Value> =
        stored.iter().filter(|v| !changes.contains_key(v["key"].as_str().unwrap_or_default())).map(|v| over(json!({ "value": "", "keep": v["key"] }), v)).collect();
    next.extend(changes.iter().filter_map(|(k, v)| Some((k, v.as_str()?))).map(|(key, value)| {
        let plain = json!({ "key": key, "buildTime": true, "runtime": true, "literal": false, "multiline": value.contains('\n') });
        over(stored.iter().find(|v| v["key"] == **key).cloned().unwrap_or(plain), &json!({ "value": value }))
    }));
    let done = c.act("services/saveEnvVars", vec![json!(id), json!(next), c.body["redeploy"].clone()]).await?;
    Ok(json!({ "ok": true, "deploymentId": done["deploymentId"] }).into())
}

pub async fn save_replica_variables(c: &Req) -> Done {
    c.service().await?;
    c.need_deploy()?;
    let replica = c.param("replica").parse::<i64>().map_or(Value::Null, Value::from);
    Ok(or_ok(c.act("services/saveReplicaVars", vec![c.param("serviceId").into(), replica, c.body["variables"].clone(), c.body["redeploy"].clone()]).await?).into())
}

/// Names with values. The route needs the right to see them.
pub async fn env(c: &Req) -> Done {
    let id = c.service().await?.id;
    let rows: Vec<(String, String)> = sqlx::query_as("select key, value from env_var where service_id = $1 order by key").bind(id).fetch_all(&c.app.db).await?;
    let all: Map<String, Value> = rows.into_iter().map(|(k, v)| (k, c.app.cipher.decrypt(&v).unwrap_or_default().into())).collect();
    Ok(json!({ "variables": all }).into())
}

/* Domains */

pub async fn change_domain(c: &Req) -> Done {
    let id = c.param("domainId");
    let sql = "select d.service_id as service, d.tunnel_id as tunnel from domain d join service s on s.id = d.service_id join project p on p.id = s.project_id where d.id = $1 and p.organization_id = $2";
    let was = c.row(sql, &[id, &c.auth.organization_id], "Domain").await?;
    let service = was["service"].as_str().unwrap_or_default().to_owned();
    c.service_of(&service).await.map_err(|_| crate::common::error::Error::not_found("Domain"))?;
    let mut rest = c.body.as_object().cloned().unwrap_or_default();
    let (primary, tunnel) = (rest.shift_remove("primary"), rest.shift_remove("tunnelId"));
    if !rest.is_empty() {
        c.act("services/updateDomain", vec![id.into(), rest.into()]).await?;
    }
    if primary == Some(json!(true)) {
        c.act("services/setPrimaryDomain", vec![id.into()]).await?;
    }
    if let Some(t) = tunnel.filter(|t| *t != was["tunnel"]) {
        c.act("services/setDomainRoute", vec![id.into(), t]).await?;
    }
    let all = c.read(&format!("/services/{service}/domains")).await?;
    let now = all["domains"].as_array().into_iter().flatten().find(|d| d["id"] == id).cloned();
    Ok(json!({ "domain": now.ok_or_else(|| status(404, "Domain not found"))? }).into())
}

/* Requests and scans */

pub async fn request_log(c: &Req) -> Done {
    let s = c.service().await?;
    let limit = c.query["limit"].as_i64().map(|l| l.to_string());
    let f = Filter::read(|k| if k == "limit" { limit.as_deref() } else { c.query[k].as_str() });
    Ok(log::page(&c.app, &s.id, &f).await?.into())
}

pub async fn request_log_settings(c: &Req) -> Done {
    let s = c.service().await?;
    Ok(json!({ "settings": request_log_config(s.request_log.as_ref().unwrap_or(&Value::Null)) }).into())
}

pub async fn save_request_log(c: &Req) -> Done {
    let s = c.service().await?;
    let next = over(request_log_config(s.request_log.as_ref().unwrap_or(&Value::Null)), &c.body);
    c.act("monitoring/saveRequestLog", vec![json!(s.id), next]).await?;
    request_log_settings(c).await
}

pub async fn scan(c: &Req) -> Done {
    let s = c.service().await?;
    Ok(dashboard::scan(&c.app.db, &s).await?.into())
}
