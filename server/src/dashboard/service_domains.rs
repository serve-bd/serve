//! The domains and ports of a service. What only the running server knows (its proxy, busy ports) the page asks for itself.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, FromRow};

use super::{
    distribution::{balance_warning, balances, entry_domains, entry_servers},
    network::covers,
    service::{Server, Service, published_ports},
    service_overview::wall,
};
use crate::{
    Shared,
    access::session::Member,
    api::iso_opt,
    common::{
        error::{Answer, Error},
        settings,
    },
    compose,
    variables::vars::{self, Domain},
};

#[derive(FromRow)]
struct Row {
    #[sqlx(flatten)]
    domain: Domain,
    force_https: bool,
    certificate_id: Option<String>,
    cloudflare_account_id: Option<String>,
    cloudflare_zone_id: Option<String>,
    cloudflare_record_id: Option<String>,
    wants_tunnel: bool,
    tunnel_error: Option<String>,
}

#[derive(FromRow)]
struct Certificate {
    id: String,
    name: String,
    domains: Vec<String>,
    status: String,
    provider: String,
    server_id: String,
    server_name: String,
    last_error: Option<String>,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Tunnel {
    id: String,
    account_id: String,
    account_name: String,
    status: String,
    status_message: Option<String>,
    shared: bool,
}

/// The saved options as their form gets them: never a password hash.
pub fn proxy_form(proxy: Option<&Value>) -> Value {
    let Some(mut form) = proxy.and_then(Value::as_object).cloned() else { return Value::Null };
    let password = form.remove("basicAuth").unwrap_or_default();
    let guests = form.remove("guests").unwrap_or_default();
    form.insert("basicAuthUser".into(), password["username"].clone());
    form.insert("basicAuthHasBcrypt".into(), password["bcryptHash"].as_str().is_some_and(|h| !h.is_empty()).into());
    form.insert("guests".into(), guests.as_array().into_iter().flatten().map(|g| json!({ "id": g["id"], "email": g["email"] })).collect::<Vec<_>>().into());
    form.into()
}

pub async fn domains(State(app): State<Shared>, me: Member, Path((project_id, id)): Path<(String, String)>) -> Answer {
    let db = &app.db;
    let s = Service::open(db, &me, &project_id, &id).await?;
    // A database's own domain is on its overview.
    if s.is_database() {
        return Err(Error::go(s.href()));
    }
    let server = Server::of(db, &s.server_id).await?;
    let (rows, certificates, accounts, tunnels) = tokio::try_join!(
        sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
            "select {}, d.force_https, d.certificate_id, d.cloudflare_account_id, d.cloudflare_zone_id, d.cloudflare_record_id, d.wants_tunnel, d.tunnel_error
             from domain d where d.service_id = $1 order by d.created_at",
            Domain::COLUMNS
        )))
        .bind(&s.id)
        .fetch_all(db),
        sqlx::query_as::<_, Certificate>(
            "select c.id, c.name, c.domains, c.status, c.provider, c.server_id, v.name as server_name, c.last_error, c.expires_at
             from certificate c join server v on v.id = c.server_id where c.organization_id = $1 order by c.created_at, c.id",
        )
        .bind(&me.org.id)
        .fetch_all(db),
        sqlx::query_as::<_, (String, String)>("select id, provider from cloudflare_account where organization_id = $1").bind(&me.org.id).fetch_all(db),
        // The server's own tunnels, and this app's shared one (never another app's). Its shared tunnel only
        // while it carries a domain: turned off, it winds down for a few minutes. That one first: a new
        // domain of its account goes to the closest server too.
        sqlx::query_as::<_, Tunnel>(
            "select t.id, t.cloudflare_account_id as account_id, a.name as account_name, t.status, t.status_message, t.service_id is not null as shared
             from cloudflare_tunnel t join cloudflare_account a on a.id = t.cloudflare_account_id
             where t.organization_id = $1 and t.server_id = $2 and (t.service_id is null or (t.service_id = $3 and exists (select from domain d where d.tunnel_id = t.id)))
             order by t.service_id is null, t.created_at",
        )
        .bind(&me.org.id)
        .bind(&s.server_id)
        .bind(&s.id)
        .fetch_all(db),
    )?;
    let saved = settings::many(db, &["acmeEmail", "dashboardDomain"].map(str::to_owned)).await?;
    let is_set = |key: &str| saved.get(key).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
    let content = s.compose.as_ref().and_then(|c| c["content"].as_str()).unwrap_or_default();
    let names = compose::service_names(content);
    let mut ports: Map<String, Value> = compose::service_ports(content);
    // The main one first: what a template exposes, else what a domain already routes to, else the file's first.
    let template = match s.compose.as_ref().and_then(|c| c["template"].as_str()).filter(|t| !t.is_empty()) {
        Some(id) => app.templates.get(id).await,
        None => None,
    };
    let exposed = template.as_ref().map(|t| &t.expose).filter(|e| names.contains(&e.service));
    let routed = rows.iter().filter_map(|r| r.domain.compose_service.as_ref()).find(|name| names.contains(name));
    let main = exposed.map(|e| &e.service).or(routed).or(names.first()).cloned();
    let mut services = names.clone();
    services.sort_by_key(|name| Some(name) != main.as_ref());
    let has_ports = |ports: &Map<String, Value>, name: &str| ports.get(name).and_then(Value::as_array).is_some_and(|p| !p.is_empty());
    if let Some(e) = exposed.filter(|e| !has_ports(&ports, &e.service)) {
        ports.insert(e.service.clone(), json!([e.port]));
    }
    // Ports the domains already route to are known to work.
    for d in rows.iter().map(|r| &r.domain) {
        if let (Some(name), Some(port)) = (d.compose_service.as_ref().filter(|n| !n.is_empty()), d.port.filter(|p| *p != 0)) {
            let list = ports.entry(name.clone()).or_insert_with(|| json!([]));
            if let Some(list) = list.as_array_mut().filter(|l| !l.contains(&json!(port))) {
                list.insert(0, port.into());
            }
        }
    }
    let is_app = s.r#type == "app";
    let runtime_ports = || if s.runtime["ports"].is_array() { s.runtime["ports"].clone() } else { json!([]) };
    let initial_ports = if is_app { runtime_ports() } else { s.compose.as_ref().map(|c| &c["ports"]).filter(|p| p.is_array()).cloned().unwrap_or_else(|| json!([])) };
    let first_port = |name: &str| ports.get(name).map_or(Value::Null, |p| p[0].clone());
    let of_list = primary_first(&rows);
    let providers: HashMap<&str, &str> = accounts.iter().map(|(id, provider)| (id.as_str(), provider.as_str())).collect();
    let here = |c: &&Certificate| c.server_id == s.server_id;
    let certificate = |r: &Row| {
        let own = certificates.iter().filter(here).find(|c| Some(&c.id) == r.certificate_id.as_ref());
        own.or_else(|| certificates.iter().filter(here).find(|c| covers(&c.domains, &r.domain.hostname))).filter(|_| r.domain.https)
    };
    #[derive(Serialize)]
    struct At(#[serde(serialize_with = "iso_opt")] Option<DateTime<Utc>>);
    let filled = |v: &Option<String>| v.as_ref().is_some_and(|v| !v.is_empty());
    let servers = s.servers();
    let across = is_app && balances(&s);
    let mut manager = json!({
        "serviceId": s.id,
        "proxyKind": server.proxy_kind,
        "serverId": s.server_id,
        "acmeChallenge": server.proxy_config.as_ref().and_then(|c| c["traefik"]["acmeChallenge"].as_str()).unwrap_or("http"),
        "type": s.r#type,
        "composeServices": names,
        "composePorts": ports,
        "hasCloudflare": !accounts.is_empty(),
        "hasAcme": is_set("acmeEmail"),
        "undeployed": s.current_deployment_id.is_none(),
        "wall": s.proxy.as_ref().and_then(wall),
        "serverIp": server.public_ip,
        "tunnels": tunnels,
        "isAdmin": me.is_admin,
        "serverName": server.name,
        "canGenerate": filled(&server.wildcard_domain) || (server.sslip_fallback && filled(&server.public_ip)),
        "certificates": certificates.iter().map(|c| json!({
            "id": c.id, "name": c.name, "domains": c.domains, "status": c.status, "provider": c.provider, "serverId": c.server_id, "serverName": c.server_name,
            // The proxy only serves certificates stored on its own server.
            "here": here(&c),
        })).collect::<Vec<_>>(),
        "balanceWarning": if is_app { balance_warning(db, &s).await? } else { None },
        "domains": of_list.iter().enumerate().map(|(i, r)| {
            let d = &r.domain;
            json!({
                "id": d.id,
                "hostname": d.hostname,
                "port": d.port,
                "composeService": d.compose_service,
                "https": d.https,
                "forceHttps": r.force_https,
                "redirectTo": d.redirect_to,
                "generated": d.generated,
                "primary": i == 0 && !d.is_redirect(),
                "cloudflare": filled(&r.cloudflare_zone_id),
                "dnsProvider": r.cloudflare_account_id.as_deref().and_then(|a| providers.get(a)),
                "managedRecord": filled(&r.cloudflare_record_id),
                "tunnel": d.tunnel_id.is_some(),
                "tunnelId": d.tunnel_id,
                "wantsTunnel": r.wants_tunnel,
                "tunnelError": r.tunnel_error,
                "cloudflareAccountId": r.cloudflare_account_id,
                "certificateId": r.certificate_id,
                "certificate": certificate(r).map(|c| json!({ "id": c.id, "status": c.status, "provider": c.provider, "error": c.last_error, "expiresAt": At(c.expires_at) })),
            })
        }).collect::<Vec<_>>(),
    });
    if let Some(port) = s.runtime.get("port") {
        manager["defaultPort"] = port.clone();
    }
    // An app on several servers can take visitors through any of them (one at a time).
    if is_app && servers.len() > 1 {
        manager["entryServers"] = entry_servers(db, &s, &me.org.id).await?.into();
        manager["entryDomains"] = entry_domains(db, &s.id).await?.into();
    }
    let app_port = if is_app { s.runtime["port"].clone() } else { main.as_deref().map_or(Value::Null, first_port) };
    let custom = |kind: &str| s.proxy_custom.as_ref().map(|c| &c[kind]).filter(|c| c.as_str().is_some_and(|c| !c.is_empty()));
    let mut options = json!({
        "serviceId": s.id,
        "initial": proxy_form(s.proxy.as_ref()),
        "isAdmin": me.is_admin,
        "isInstanceAdmin": me.is_instance_admin,
        "hasTls": rows.iter().any(|r| r.domain.https),
        "proxyKind": server.proxy_kind,
        "behindProxy": server.is_behind_proxy(),
        "replicas": if is_app { s.runtime["replicas"].as_i64().unwrap_or(1).max(1) } else { 0 },
        "dashboardDomain": is_set("dashboardDomain"),
    });
    if across {
        options["across"] = json!({ "main": server.name, "others": servers.len() - 1 });
    }
    let others: Vec<&str> = ["nginx", "caddy", "traefik"].into_iter().filter(|k| *k != server.proxy_kind && custom(k).is_some()).collect();
    Ok(Json(json!({
        "manager": manager,
        "ports": {
            "serviceId": s.id,
            "kind": if is_app { "app" } else { "compose" },
            "composeServices": services,
            "composePorts": ports,
            "appPort": app_port,
            "initial": initial_ports,
            "published": published_ports(&s, &server),
            "isLocalServer": server.is_local,
            "serverName": server.name,
        },
        "options": options,
        // Only Root admins see and replace the site the proxy gets.
        "config": (me.is_instance_admin && server.proxy_kind != "none").then(|| json!({
            "serviceId": s.id,
            "kind": server.proxy_kind,
            "custom": custom(&server.proxy_kind),
            "otherCustom": others,
            "hasDomains": !rows.is_empty(),
            "alias": s.runtime["port"].as_i64().filter(|p| is_app && *p != 0).map(|p| format!("{}:{p}", s.private_host())),
        })),
    })))
}

/// The domain that stands for the service first, the rest from old to new.
fn primary_first(rows: &[Row]) -> Vec<&Row> {
    let main = vars::primary(rows.iter().map(|r| &r.domain)).map(|d| &d.id);
    let mut list: Vec<&Row> = rows.iter().collect();
    list.sort_by_key(|r| Some(&r.domain.id) != main);
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_hash_never_leaves() {
        let saved = json!({ "login": true, "basicAuth": { "username": "a", "hash": "h", "bcryptHash": "b" }, "guests": [{ "id": "1", "email": "e", "hash": "h" }] });
        assert_eq!(proxy_form(Some(&saved)), json!({ "login": true, "basicAuthUser": "a", "basicAuthHasBcrypt": true, "guests": [{ "id": "1", "email": "e" }] }));
        assert_eq!(proxy_form(None), Value::Null);
    }
}
