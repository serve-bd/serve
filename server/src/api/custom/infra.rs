use axum::{
    http::{HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use serde_json::{Value, json};

use super::{or_ok, over};
use crate::{
    access::permissions::Permission,
    api::router::{Done, Req, status},
    common::{
        error::{Error, Result},
        settings,
    },
    dashboard,
    domains::dns,
    instance,
    machine::Row,
    monitoring::metrics_export::{self, Scope},
    notify::Channel,
    proxy, servers,
};

/// The organization's own, by name.
async fn owned(c: &Req, key: &str, sql: &str) -> Done {
    Ok(json!({ key: c.rows(sql, &[&c.auth.organization_id]).await? }).into())
}

/* Servers */

pub async fn delete_server(c: &Req) -> Done {
    let mut how = json!({});
    if let Some(s) = c.query.get("services") {
        how["services"] = s.clone();
    }
    for k in ["removeData", "removeProxy", "removeTunnels", "removeTailnetDevice"] {
        if let Some(v) = c.query.get(k) {
            how[k] = json!(v == "true");
        }
    }
    Ok(or_ok(c.act("servers/deleteServer", vec![c.param("serverId").into(), how]).await?).into())
}

/// One that this token's owner manages. Files of its proxy can name other organizations' servers.
async fn managed(c: &Req) -> Result<Row> {
    Ok(servers::managed(&c.app, &c.headers, c.param("serverId")).await?.1)
}

pub async fn os_updates(c: &Req) -> Done {
    let id = managed(c).await?.id;
    let found: Option<Value> = sqlx::query_scalar("select os_updates from server where id = $1").bind(id).fetch_one(&c.app.db).await?;
    Ok(json!({ "osUpdates": found }).into())
}

pub async fn proxy_config(c: &Req) -> Done {
    let text = settings::get(&c.app.db, "proxyCustomConfig").await?;
    Ok(json!({ "config": text.unwrap_or_else(|| json!("")) }).into())
}

/// The kind of its proxy, and its own files.
async fn own_files(c: &Req, id: &str) -> Result<(String, Value)> {
    let (kind, config): (String, Value) = sqlx::query_as("select proxy_kind, proxy_config from server where id = $1").bind(id).fetch_one(&c.app.db).await?;
    let files = config[&kind]["files"].as_array().cloned().unwrap_or_default();
    Ok((kind, files.into()))
}

pub async fn proxy_files(c: &Req) -> Done {
    let (kind, files) = own_files(c, &managed(c).await?.id).await?;
    Ok(json!({ "kind": kind, "files": files }).into())
}

fn has_proxy(kind: &str) -> Result<()> {
    if kind == "none" { Err(status(409, "This server has no Serve proxy.")) } else { Ok(()) }
}

pub async fn save_proxy_file(c: &Req) -> Done {
    c.server().await?;
    let (id, name) = (managed(c).await?.id, c.param("name"));
    let (kind, files) = own_files(c, &id).await?;
    has_proxy(&kind)?;
    let is_there = files.as_array().into_iter().flatten().any(|f| f["name"] == name);
    let file = json!({ "originalName": is_there.then_some(name), "name": name, "content": c.body["content"] });
    Ok(or_ok(c.act("proxy-kind/saveProxyFile", vec![json!(id), json!(kind), file]).await?).into())
}

pub async fn delete_proxy_file(c: &Req) -> Done {
    let id = managed(c).await?.id;
    let (kind, _) = own_files(c, &id).await?;
    has_proxy(&kind)?;
    Ok(or_ok(c.act("proxy-kind/deleteProxyFile", vec![json!(id), json!(kind), c.param("name").into()]).await?).into())
}

pub async fn proxy_history(c: &Req) -> Done {
    Ok(json!({ "changes": proxy::switch::changes(&c.app.db, &managed(c).await?.id).await? }).into())
}

/* Keys and accounts */

pub async fn ssh_keys(c: &Req) -> Done {
    let sql = "select k.id, k.name, k.description, k.public_key as \"publicKey\", k.fingerprint, k.created_at as \"createdAt\", k.rotation,
         exists (select 1 from job j where j.type = 'ssh-key.rotate' and j.status in ('pending', 'running') and j.payload->>'keyId' = k.id) as running
       from private_key k where k.organization_id = $1 or (k.organization_id is null and $2 = 'yes') order by k.name";
    let mut keys = c.rows(sql, &[&c.auth.organization_id, if c.me.is_root { "yes" } else { "" }]).await?;
    for k in keys.iter_mut().filter_map(Value::as_object_mut) {
        let running = k.shift_remove("running");
        let r = k["rotation"].take();
        if r.is_object() {
            k["rotation"] = json!({ "running": running, "replaces": r["fromId"], "error": r["error"], "failed": r["failed"] });
        }
    }
    Ok(json!({ "keys": keys }).into())
}

pub async fn certificates(c: &Req) -> Done {
    let sql =
        "select id, name, domains, server_id as \"serverId\", provider, status, issuer, expires_at as \"expiresAt\", auto_renew as \"autoRenew\", last_error as \"lastError\",
         created_at as \"createdAt\" from certificate where organization_id = $1 order by name";
    owned(c, "certificates", sql).await
}

pub async fn registries(c: &Req) -> Done {
    owned(c, "registries", "select id, name, kind, host, username, namespace, created_at as \"createdAt\" from container_registry where organization_id = $1 order by name").await
}

pub async fn storages(c: &Req) -> Done {
    let sql =
        "select id, name, kind, endpoint, region, bucket, path_prefix as \"pathPrefix\", created_at as \"createdAt\" from s3_destination where organization_id = $1 order by name";
    owned(c, "destinations", sql).await
}

pub async fn secret_providers(c: &Req) -> Done {
    owned(c, "providers", "select id, name, kind, config, access, created_at as \"createdAt\" from secret_provider where organization_id = $1 order by name").await
}

pub async fn git_credentials(c: &Req) -> Done {
    let sql = "select id, name, provider, base_url as \"baseUrl\", public_info as info, created_at as \"createdAt\" from git_credential where organization_id = $1 order by name";
    owned(c, "credentials", sql).await
}

pub async fn dns_accounts(c: &Req) -> Done {
    let sql = "select id, name, provider, email, cf_account_id as \"cfAccountId\", created_at as \"createdAt\" from cloudflare_account where organization_id = $1 order by name";
    owned(c, "accounts", sql).await
}

/* Zones */

async fn account(c: &Req) -> Result<dns::Client> {
    c.own("select exists (select 1 from cloudflare_account where id = $1 and organization_id = $2)", "accountId", "Cloudflare account").await?;
    dns::Client::of_account(&c.app, c.param("accountId")).await.map_err(refused)
}

fn refused(e: anyhow::Error) -> Error {
    status(502, format!("Cloudflare refused: {e:#}"))
}

pub async fn zones(c: &Req) -> Done {
    Ok(json!({ "zones": account(c).await?.shown_zones().await.map_err(refused)? }).into())
}

pub async fn records(c: &Req) -> Done {
    let client = account(c).await?;
    let zone = client.zone(c.param("zoneId")).await.ok().flatten().ok_or_else(|| status(404, "Zone not found in this Cloudflare account"))?;
    let kind = c.query["type"].as_str().filter(|t| !t.is_empty()).map(str::to_uppercase);
    let records = client.shown_records(&zone, c.query["name"].as_str().filter(|n| !n.is_empty()), kind.as_deref()).await.map_err(refused)?;
    Ok(json!({ "zone": { "id": zone.id, "name": zone.name }, "records": records }).into())
}

pub async fn save_record(c: &Req) -> Done {
    let mut record = c.body.as_object().cloned().unwrap_or_default();
    let id = record.shift_remove("recordId").unwrap_or_default();
    Ok(or_ok(c.act("integrations/upsertDnsRecord", vec![c.param("accountId").into(), c.param("zoneId").into(), id, record.into()]).await?).into())
}

pub async fn zone_settings(c: &Req) -> Done {
    account(c).await?;
    for (k, action) in [("ssl", "integrations/setZoneSsl"), ("alwaysHttps", "integrations/setZoneAlwaysHttps")] {
        if let Some(v) = c.body.get(k) {
            c.act(action, vec![c.param("accountId").into(), c.param("zoneId").into(), v.clone()]).await?;
        }
    }
    Ok(json!({ "ok": true }).into())
}

/* Notifications */

fn types() -> Value {
    serde_json::from_str(include_str!("../../../data/api/notification-types.json")).expect("the file is JSON")
}

pub async fn channel_types(_: &Req) -> Done {
    Ok(types().into())
}

pub async fn channels(c: &Req) -> Done {
    let sql =
        "select id, name, kind, events, enabled, scope, min_severity as \"minSeverity\", last_delivery_at as \"lastDeliveryAt\", last_delivery_status as \"lastDeliveryStatus\",
         last_delivery_error as \"lastDeliveryError\" from notification_channel where organization_id = $1 order by name";
    owned(c, "channels", sql).await
}

pub async fn create_channel(c: &Req) -> Done {
    // What happens to the instance and to servers is for channels of the Root organization.
    let fits = |e: &&Value| c.me.is_root || !e.as_str().is_some_and(|e| e.starts_with("instance.") || e.starts_with("server."));
    let events: Vec<Value> = types()["defaultEvents"].as_array().into_iter().flatten().filter(fits).cloned().collect();
    let usual = json!({ "events": events, "scope": null, "quietHours": null, "throttleMinutes": 0, "template": null });
    Ok(or_ok(c.act("notifications/saveNotificationChannel", vec![Value::Null, over(usual, &c.body)]).await?).into())
}

pub async fn update_channel(c: &Req) -> Done {
    let id = c.param("channelId");
    let now = Channel::find(&c.app.db, &c.auth.organization_id, id).await?.ok_or_else(|| Error::not_found("Notification channel"))?;
    let config = now.settings(&c.app)?;
    let saved = json!({
        "name": now.name, "kind": now.kind, "config": config, "events": now.events, "scope": now.scope, "quietHours": now.quiet_hours, "throttleMinutes": now.throttle_minutes,
        "template": now.template,
    });
    Ok(or_ok(c.act("notifications/saveNotificationChannel", vec![id.into(), over(saved, &c.body)]).await?).into())
}

/* Templates */

const CUSTOM: &str = "custom:";

pub async fn templates(c: &Req) -> Done {
    let sql = "select 'custom:' || id as id, name, description, category, null as website, vars, true as custom, updated_at as \"updatedAt\" from custom_template where organization_id = $1 order by name";
    let mut all = c.rows(sql, &[&c.auth.organization_id]).await?;
    let known = c.app.templates.all().await;
    all.extend(
        known.iter().map(|t| json!({ "id": t.id, "name": t.name, "description": t.description, "category": t.category, "website": t.website, "vars": t.vars, "custom": false })),
    );
    Ok(json!({ "templates": all }).into())
}

pub async fn template(c: &Req) -> Done {
    let id = c.param("templateId");
    if let Some(own) = id.strip_prefix(CUSTOM) {
        let sql =
            "select 'custom:' || id as id, name, description, category, icon_url as \"iconUrl\", compose, vars, expose_service as \"exposeService\", expose_port as \"exposePort\",
             true as custom from custom_template where id = $1 and organization_id = $2";
        return Ok(json!({ "template": c.row(sql, &[own, &c.auth.organization_id], "Template").await? }).into());
    }
    let t = c.app.templates.get(id).await.ok_or_else(|| Error::not_found("Template"))?;
    Ok(json!({ "template": over(json!(t), &json!({ "custom": false })) }).into())
}

pub async fn delete_template(c: &Req) -> Done {
    let id = c.param("templateId");
    Ok(or_ok(c.act("templates/deleteCustomTemplate", vec![id.strip_prefix(CUSTOM).unwrap_or(id).into()]).await?).into())
}

/* The instance */

pub async fn updates(c: &Req) -> Done {
    let mut all = settings::many(&c.app.db, &["updateChannel", "updateCheck", "updateRun"].map(str::to_owned)).await?;
    let mut run = all.remove("updateRun").unwrap_or_default();
    if let Some(log) = run["log"].as_str() {
        let start = log.char_indices().rev().nth(3999).map_or(0, |(i, _)| i);
        run["log"] = log[start..].into();
    }
    let channel = all.remove("updateChannel").unwrap_or_else(|| json!("stable"));
    Ok(json!({ "version": instance::version(), "channel": channel, "check": all.remove("updateCheck"), "run": run }).into())
}

pub async fn instance_backups(c: &Req) -> Done {
    let mut all = settings::get(&c.app.db, "instanceBackups").await?.and_then(|v| v.as_array().cloned()).unwrap_or_default();
    all.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
    Ok(json!({ "backups": all }).into())
}

/* Log drains */

/// Without the secrets: the list says which are set.
async fn all_drains(c: &Req) -> Result<Value> {
    Ok(dashboard::log_drains(&c.app.db, &c.app.cipher, &c.auth.organization_id, true).await?["drains"].take())
}

pub async fn drains(c: &Req) -> Done {
    // They send what every project logs, and their addresses can have keys in them.
    if c.auth.project_ids.is_some() {
        return Err(status(403, "Log drains cover every project: this token is limited to some projects."));
    }
    Ok(json!({ "drains": all_drains(c).await? }).into())
}

fn empty_drain() -> Value {
    json!({
        "headerName": "", "headerValue": "", "username": "", "password": "", "projectIds": [], "serviceIds": [], "index": "", "sourcetype": "", "insecure": false,
    })
}

pub async fn create_drain(c: &Req) -> Done {
    Ok(c.act("log-drains/addLogDrain", vec![over(empty_drain(), &c.body)]).await?.into())
}

pub async fn update_drain(c: &Req) -> Done {
    let id = c.param("drainId");
    let find = |all: Value| all.as_array().into_iter().flatten().find(|d| d["id"] == id).cloned();
    let now = find(all_drains(c).await?).ok_or_else(|| Error::not_found("Log drain"))?;
    let mut rest = c.body.as_object().cloned().unwrap_or_default();
    let enabled = rest.shift_remove("enabled");
    if !rest.is_empty() {
        let mut saved = empty_drain();
        // What it has now. The secrets stay empty, which keeps them.
        for k in ["name", "kind", "url", "headerName", "username", "projectIds", "serviceIds", "index", "sourcetype", "insecure"] {
            if !now[k].is_null() {
                saved[k] = now[k].clone();
            }
        }
        c.act("log-drains/updateLogDrain", vec![id.into(), over(saved, &rest.into())]).await?;
    }
    if let Some(on) = enabled.filter(|on| *on != now["enabled"]) {
        c.act("log-drains/setLogDrainEnabled", vec![id.into(), on]).await?;
    }
    Ok(json!({ "drain": find(all_drains(c).await?) }).into())
}

/* Prometheus */

pub async fn metrics(c: &Req) -> Done {
    let most = metrics_export::MOST;
    let rate = c.app.limits.take(&format!("metrics:{}", c.auth.token_id), most);
    if !rate.allowed {
        let why = format!("Too many scrapes: this token may scrape {most} times a minute. Scrape less often, or give each Prometheus its own token.\n");
        return Ok((StatusCode::TOO_MANY_REQUESTS, rate.headers, why).into_response().into());
    }
    let projects = c.auth.project_ids.as_deref();
    let scope = Scope {
        organization_id: &c.auth.organization_id,
        project_ids: projects,
        requests: c.auth.can(Permission::LogsView),
        hosts: projects.is_none() && c.me.is_root && crate::access::auth::is_instance_admin(&c.app.db, &c.auth.user_id).await?,
    };
    let text = metrics_export::text(&c.app, &scope).await?;
    let headers = [(header::CONTENT_TYPE, HeaderValue::from_static(metrics_export::CONTENT_TYPE)), (header::CACHE_CONTROL, HeaderValue::from_static("no-store"))];
    Ok((headers, text).into_response().into())
}
