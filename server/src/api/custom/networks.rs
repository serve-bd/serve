//! The API's routes of Tailscale, Cloudflare Tunnels and private networks.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::{or_ok, over};
use crate::{
    api::{
        org::by_name,
        router::{Done, Req, bad, status},
    },
    common::{
        error::{Error, Result},
        settings,
    },
    dashboard, tailscale,
};

const TAILNET: &str = "select id, name, tailnet, auth_type as \"authType\", client_id as \"clientId\", tag, dns_suffix as \"dnsSuffix\", error, checked_at as \"checkedAt\", created_at as \"createdAt\"
    from tailscale_tailnet";

/// As they are now: each is asked at most every ten seconds.
pub async fn tailnets(c: &Req) -> Done {
    let db = &c.app.db;
    let old: bool =
        sqlx::query_scalar("select exists (select 1 from tailscale_tailnet where checked_at is null or checked_at < now() - interval '10 seconds')").fetch_one(db).await?;
    if old && let Err(e) = tailscale::sync(&c.app, None).await {
        tracing::warn!("The tailnets could not be checked: {e:#}");
    }
    let mut all = c.rows(&format!("{TAILNET} order by created_at"), &[]).await?;
    let servers: Vec<(String, String, bool, Value)> =
        sqlx::query_as("select id, name, is_local, tailscale from server where tailscale is not null and tailscale <> 'null' order by name").fetch_all(db).await?;
    for t in &mut all {
        let own = servers.iter().filter(|s| s.3["tailnetId"] == t["id"]);
        t["servers"] = own
            .map(|(id, name, is_local, ts)| json!({ "id": id, "name": name, "isLocal": is_local, "address": ts["address"], "online": ts["online"], "only": ts["only"] == true }))
            .collect();
    }
    Ok(json!({ "tailnets": all }).into())
}

pub async fn change_tailnet(c: &Req) -> Done {
    let id = c.param("tailnetId");
    let now = c.row(&format!("{TAILNET} where id = $1"), &[id], "Tailnet").await?;
    let mut next = json!({ "secret": "" });
    for k in ["name", "tailnet", "authType", "clientId", "tag"] {
        if !now[k].is_null() {
            next[k] = now[k].clone();
        }
    }
    c.act("tailscale/updateTailnet", vec![id.into(), over(next, &c.body)]).await?;
    Ok(json!({ "ok": true }).into())
}

pub async fn remove_tailnet(c: &Req) -> Done {
    let id = c.param("tailnetId");
    c.row(&format!("{TAILNET} where id = $1"), &[id], "Tailnet").await?;
    c.act("tailscale/removeTailnet", vec![id.into()]).await?;
    Ok(json!({ "deleted": true }).into())
}

/// Never the mark of the token to join with, nor the key.
pub async fn server_tailscale(c: &Req) -> Done {
    let id = c.param("serverId");
    let row: Option<(String, Option<Value>, Option<String>)> =
        sqlx::query_as("select name, tailscale, owner_organization_id from server where id = $1").bind(id).fetch_optional(&c.app.db).await?;
    let (name, ts, owner) = row.ok_or_else(|| Error::not_found("Server"))?;
    let tailnet: Option<String> = match ts.as_ref().and_then(|t| t["tailnetId"].as_str()) {
        Some(t) => sqlx::query_scalar("select name from tailscale_tailnet where id = $1").bind(t).fetch_optional(&c.app.db).await?,
        None => None,
    };
    let view = ts.filter(Value::is_object).map(|ts| {
        let filled = |k: &str| ts[k].as_str().is_some_and(|v| !v.is_empty());
        let (joined, until) = (filled("address"), &ts["tokenExpiresAt"]);
        let open = until.as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok()).is_some_and(|t| t > Utc::now());
        json!({
            "tailnetId": ts["tailnetId"], "tailnet": tailnet, "hostname": ts["hostname"].as_str().filter(|h| !h.is_empty()), "only": ts["only"], "joined": joined,
            "waitingForJoin": !joined && filled("tokenHash") && open, "joinCommandExpiresAt": if joined { &Value::Null } else { until }, "address": ts["address"], "dnsName": ts["dnsName"],
            "online": ts["online"], "lastSeen": ts["lastSeen"], "joinedAt": ts["joinedAt"], "checkedAt": ts["checkedAt"], "error": ts["error"],
        })
    });
    // An organization's servers are reached at their own address, and never through the instance's tailnet.
    Ok(json!({ "server": { "id": id, "name": name }, "canJoin": owner.is_none(), "tailscale": view }).into())
}

/// The one that is asked for, or the only one.
async fn tailnet(c: &Req) -> Result<Value> {
    if let Some(id) = c.body["tailnetId"].as_str().filter(|t| !t.is_empty()) {
        return Ok(id.into());
    }
    let mut all: Vec<String> = sqlx::query_scalar("select id from tailscale_tailnet").fetch_all(&c.app.db).await?;
    match all.len() {
        0 => Err(status(409, "No tailnet is connected. Connect one in Integrations, Tailscale.")),
        1 => Ok(all.remove(0).into()),
        _ => Err(bad("Several tailnets are connected: pass tailnetId (see GET /tailscale/tailnets).")),
    }
}

pub async fn join_command(c: &Req) -> Done {
    let origin = match c.body["origin"].as_str() {
        Some(o) => o.to_owned(),
        None => c.base().await?,
    };
    Ok(c.act("tailscale/tailscaleJoinCommand", vec![c.param("serverId").into(), tailnet(c).await?, origin.into()]).await?.into())
}

pub async fn connect(c: &Req) -> Done {
    Ok(c.act("tailscale/connectThroughTailscale", vec![c.param("serverId").into(), tailnet(c).await?, json!(c.body["force"] == true)]).await?.into())
}

/* Cloudflare Tunnels */

async fn account(c: &Req) -> Result<()> {
    c.own("select exists (select 1 from cloudflare_account where id = $1 and organization_id = $2 and provider = 'cloudflare')", "accountId", "Cloudflare account").await
}

pub async fn tunnels(c: &Req) -> Done {
    account(c).await?;
    let sql = "select t.id, t.cloudflare_account_id as \"accountId\", t.server_id as \"serverId\", s.name as \"serverName\", t.name, t.cf_tunnel_id as \"cfTunnelId\", t.status,
         t.status_message as \"statusMessage\", null as dashboard, null as domains, 0 as \"otherDomains\", t.created_at as \"createdAt\", t.updated_at as \"updatedAt\"
       from cloudflare_tunnel t join server s on s.id = t.server_id where t.organization_id = $1 and t.cloudflare_account_id = $2 and t.service_id is null order by s.name";
    let mut all = c.rows(sql, &[&c.auth.organization_id, c.param("accountId")]).await?;
    let ids: Vec<&str> = all.iter().filter_map(|t| t["id"].as_str()).collect();
    let routed: Vec<(String, String, String, String, String)> =
        sqlx::query_as("select d.tunnel_id, d.hostname, s.id, s.name, s.project_id from domain d join service s on s.id = d.service_id where d.tunnel_id = any($1)")
            .bind(ids)
            .fetch_all(&c.app.db)
            .await?;
    let own = settings::many(&c.app.db, &["dashboardTunnelId", "dashboardDomain"].map(str::to_owned)).await?;
    for t in &mut all {
        let (mut shown, other): (Vec<_>, Vec<_>) = routed.iter().filter(|d| t["id"] == d.0).partition(|d| c.auth.can_access_project(&d.4));
        shown.sort_by(|a, b| by_name(&a.1, &b.1));
        t["domains"] = shown.into_iter().map(|d| json!({ "hostname": d.1, "serviceId": d.2, "serviceName": d.3 })).collect();
        // Of projects that this token does not see.
        t["otherDomains"] = other.len().into();
        if own.get("dashboardTunnelId") == Some(&t["id"]) {
            t["dashboard"] = own.get("dashboardDomain").cloned().unwrap_or_default();
        }
    }
    Ok(json!({ "tunnels": all }).into())
}

pub async fn delete_tunnel(c: &Req) -> Done {
    account(c).await?;
    let sql = "select id from cloudflare_tunnel where id = $1 and cloudflare_account_id = $2 and organization_id = $3";
    let t = c.row(sql, &[c.param("tunnelId"), c.param("accountId"), &c.auth.organization_id], "Tunnel").await?;
    Ok(or_ok(c.act("integrations/disableTunnel", vec![t["id"].clone()]).await?).into())
}

/* Private networks */

async fn visible(c: &Req) -> Result<Value> {
    dashboard::mesh_view(&c.app, &c.me).await
}

fn find<'a>(all: &'a Value, id: &str) -> Option<&'a Value> {
    all.as_array()?.iter().find(|x| x["id"] == id)
}

/// Another organization's is not found, as if there were none.
async fn network(c: &Req) -> Result<Value> {
    let v = visible(c).await?;
    if find(&v["networks"], c.param("networkId")).is_some() { Ok(v) } else { Err(Error::not_found("Private network")) }
}

fn joined(v: &Value, id: &str) -> Result<()> {
    let s = find(&v["servers"], id).ok_or_else(|| Error::not_found("Server"))?;
    if s["joined"] == true {
        return Ok(());
    }
    Err(status(409, format!("{} has not joined the private network yet. Join it from the server's Private network page first.", s["name"].as_str().unwrap_or_default())))
}

pub async fn list(c: &Req) -> Done {
    let mut v = visible(c).await?;
    for s in v["servers"].as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
        s.shift_remove("nat");
        // Only what takes part has an address.
        if s["joined"] != true {
            s.insert("address".into(), Value::Null);
        }
    }
    Ok(json!({ "networks": v["networks"], "servers": v["servers"] }).into())
}

pub async fn create(c: &Req) -> Done {
    let ids = c.body["serverIds"].as_array().cloned().unwrap_or_default();
    if !ids.is_empty() {
        let v = visible(c).await?;
        ids.iter().filter_map(Value::as_str).try_for_each(|id| joined(&v, id))?;
    }
    Ok(c.act("mesh/createNetwork", vec![c.body["name"].clone(), ids.into()]).await?.into())
}

pub async fn rename(c: &Req) -> Done {
    network(c).await?;
    Ok(or_ok(c.act("mesh/renameNetwork", vec![c.param("networkId").into(), c.body["name"].clone()]).await?).into())
}

pub async fn delete(c: &Req) -> Done {
    network(c).await?;
    Ok(or_ok(c.act("mesh/deleteNetwork", vec![c.param("networkId").into()]).await?).into())
}

pub async fn set_member(c: &Req) -> Done {
    let v = network(c).await?;
    // One that is no longer seen can still be taken out: the action has its own checks.
    if c.body["member"] == true {
        joined(&v, c.body["serverId"].as_str().unwrap_or_default())?;
    }
    Ok(or_ok(c.act("mesh/setNetworkMember", vec![c.param("networkId").into(), c.body["serverId"].clone(), c.body["member"].clone()]).await?).into())
}
