//! The pages of the servers. What only a running server knows (its health, containers, proxy) the pages ask for themselves.

use axum::{
    Json,
    extract::{Path, State},
};
use base64::{Engine, engine::general_purpose::STANDARD, engine::general_purpose::STANDARD_NO_PAD};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};

use super::servers;
use crate::{
    App, Shared,
    access::session::Member,
    api::{iso, iso_opt},
    common::{
        error::{Answer, Error, Result},
        settings,
    },
};

#[derive(FromRow)]
struct Server {
    id: String,
    name: String,
    description: Option<String>,
    is_local: bool,
    host: String,
    port: i32,
    username: String,
    private_key_id: Option<String>,
    host_key: Option<String>,
    status: String,
    status_message: Option<String>,
    data_dir: Option<String>,
    public_ip: Option<String>,
    wildcard_domain: Option<String>,
    sslip_fallback: bool,
    organization_ids: Option<Vec<String>>,
    owner_organization_id: Option<String>,
    last_seen_at: Option<DateTime<Utc>>,
    build_concurrency: Option<i32>,
    image_retention: Option<i32>,
    deploy_timeout_minutes: Option<i32>,
    deploy_queue_limit: Option<i32>,
    metrics_enabled: bool,
    metrics_retention_hours: Option<i32>,
    image_scan: bool,
    mesh: Option<Value>,
    tunnel: Option<Value>,
    tailscale: Option<Value>,
    agent: Option<Value>,
    os_updates: Option<Value>,
}

const NOTHING: &Value = &Value::Null;

/// Who may do what with a server.
fn is_allowed(me: &Member, owner: Option<&str>, shared_with: Option<&[String]>) -> bool {
    owner == Some(&me.org.id) || shared_with.is_none_or(|ids| ids.contains(&me.org.id))
}

/// Root admins manage every server, admins of the organization that owns one manage that one.
fn manages(me: &Member, owner: Option<&str>) -> bool {
    me.is_instance_admin || (me.is_admin && owner == Some(&me.org.id))
}

impl Server {
    /// A server for those who may see it, and whether they manage it.
    async fn view(db: &PgPool, me: &Member, id: &str) -> Result<(Self, bool)> {
        let row: Self = sqlx::query_as(
            "select id, name, description, is_local, host, port, username, private_key_id, host_key, status, status_message, data_dir, public_ip, wildcard_domain, sslip_fallback,
               organization_ids, owner_organization_id, last_seen_at, build_concurrency, image_retention, deploy_timeout_minutes, deploy_queue_limit, metrics_enabled,
               metrics_retention_hours, image_scan, mesh, tunnel, tailscale, agent, os_updates
             from server where id = $1",
        )
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Error::not_found("Server"))?;
        let manage = manages(me, row.owner_organization_id.as_deref());
        if !manage && !is_allowed(me, row.owner_organization_id.as_deref(), row.organization_ids.as_deref()) {
            return Err(Error::go("/"));
        }
        Ok((row, manage))
    }

    /// A server for those who manage it.
    async fn managed(db: &PgPool, me: &Member, id: &str) -> Result<Self> {
        let (row, manage) = Self::view(db, me, id).await?;
        if manage { Ok(row) } else { Err(Error::go("/")) }
    }

    fn json(value: &Option<Value>) -> &Value {
        value.as_ref().unwrap_or(NOTHING)
    }

    /// Its address in a tailnet, while it uses one.
    fn tailnet_address(&self) -> Option<&str> {
        let tailscale = Self::json(&self.tailscale);
        tailscale["address"].as_str().filter(|a| !a.is_empty() && tailscale["tailnetId"].as_str().is_some_and(|t| !t.is_empty()))
    }

    fn is_mesh_on(&self) -> bool {
        Self::json(&self.mesh)["enabled"] == true
    }

    async fn services(&self, db: &PgPool) -> Result<i32> {
        Ok(sqlx::query_scalar("select count(*)::int from service where server_id = $1").bind(&self.id).fetch_one(db).await?)
    }

    /// What the connection and danger pages show of it.
    fn details(&self, services: i32) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "description": self.description,
            "isLocal": self.is_local,
            "host": self.host,
            "port": self.port,
            "username": self.username,
            "privateKeyId": self.private_key_id,
            "hostKey": self.host_key,
            "hostKeyFingerprint": self.host_key.as_deref().filter(|k| !k.is_empty()).map(fingerprint),
            "tunnel": self.tunnel.is_some(),
            "tunnelConnected": Self::json(&self.tunnel)["connectedAt"].is_string(),
            "dataDir": self.data_dir,
            "status": self.status,
            "statusMessage": self.status_message,
            "lastSeenAt": At(self.last_seen_at),
            "organizationIds": self.organization_ids,
            "ownerOrganizationId": self.owner_organization_id,
            "services": services,
            "tailscaleOnly": Self::json(&self.tailscale)["only"] == true,
        })
    }
}

#[derive(Serialize)]
struct At(#[serde(serialize_with = "iso_opt")] Option<DateTime<Utc>>);

/// What ssh-keygen shows for a public key line.
pub fn fingerprint(line: &str) -> String {
    let key = line.split_whitespace().nth(1).unwrap_or_default();
    let bytes = STANDARD.decode(key).or_else(|_| STANDARD_NO_PAD.decode(key)).unwrap_or_default();
    format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(bytes)))
}

pub async fn list(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: String,
        name: String,
        description: Option<String>,
        host: String,
        tunnel: bool,
        /// Reached at this address while it uses a tailnet.
        tailnet_address: Option<String>,
        port: i32,
        username: String,
        is_local: bool,
        status: String,
        status_message: Option<String>,
        info: Option<Value>,
        public_ip: Option<String>,
        #[serde(serialize_with = "iso_opt")]
        last_seen_at: Option<DateTime<Utc>>,
        mesh: bool,
        services: i32,
        running: i32,
        alerts: i32,
        owner: Option<String>,
        #[serde(skip)]
        own_services: i32,
        #[serde(skip)]
        own_running: i32,
        #[serde(skip)]
        owner_organization_id: Option<String>,
        #[serde(skip)]
        organization_ids: Option<Vec<String>>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select v.id, v.name, v.description, v.host, v.tunnel is not null as tunnel, case when v.tailscale->>'tailnetId' is not null then v.tailscale->>'address' end as tailnet_address,
           v.port, v.username, v.is_local, v.status, v.status_message, v.info, v.public_ip, v.last_seen_at, coalesce((v.mesh->>'enabled')::boolean, false) as mesh,
           count(s.id)::int as services, count(s.id) filter (where s.status = 'running' or s.up_during_deploy)::int as running,
           (select count(*)::int from incident i where i.server_id = v.id and i.resolved_at is null) as alerts,
           (select o.name from organization o where o.id = v.owner_organization_id) as owner,
           count(p.id)::int as own_services, count(p.id) filter (where s.status = 'running' or s.up_during_deploy)::int as own_running, v.owner_organization_id, v.organization_ids
         from server v left join service s on s.server_id = v.id left join project p on p.id = s.project_id and p.organization_id = $1
         group by v.id order by v.is_local desc, v.created_at",
    )
    .bind(&me.org.id)
    .fetch_all(&app.db)
    .await?;
    // In Root every server; in another organization its own, and for Root admins those shared with it.
    let is_listed = |r: &Row| {
        let owner = r.owner_organization_id.as_deref();
        if me.is_root {
            manages(&me, owner)
        } else if owner == Some(&me.org.id) {
            me.is_admin || me.is_instance_admin
        } else {
            me.is_instance_admin && is_allowed(&me, owner, r.organization_ids.as_deref())
        }
    };
    let (mut listed, others): (Vec<Row>, Vec<Row>) = rows.into_iter().partition(is_listed);
    if !me.is_instance_admin {
        listed.iter_mut().for_each(|r| r.owner = None);
    }
    // Servers this organization deploys to but does not manage: read-only, with only its own services counted.
    let shared: Vec<Value> = others
        .iter()
        .filter(|r| is_allowed(&me, r.owner_organization_id.as_deref(), r.organization_ids.as_deref()))
        .map(|r| {
            let own = r.owner_organization_id.as_ref().map_or(me.is_root, |owner| *owner == me.org.id);
            json!({ "id": r.id, "name": r.name, "description": r.description, "status": r.status, "services": r.own_services, "running": r.own_running, "own": own })
        })
        .collect();
    let default = servers::for_organization(&app.db, &me.org.id).await?.into_iter().find(|s| s.is_default).map(|s| s.id);
    Ok(Json(json!({ "servers": listed, "shared": shared, "canAdd": me.can_add_servers(), "defaultServerId": default })))
}

#[derive(FromRow, Serialize)]
struct Named {
    id: String,
    name: String,
}

async fn tailnets(db: &PgPool) -> Result<Vec<Named>> {
    Ok(sqlx::query_as("select id, name from tailscale_tailnet order by created_at").fetch_all(db).await?)
}

pub async fn new(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Key {
        id: String,
        name: String,
        public_key: String,
        fingerprint: String,
    }
    if !me.can_add_servers() {
        return Err(Error::go("/servers"));
    }
    // The new server belongs to this organization (the instance in Root), and so do the keys it can use.
    let owner = (!me.is_root).then_some(&me.org.id);
    let (keys, public_ip) = tokio::try_join!(
        sqlx::query_as::<_, Key>("select id, name, public_key, fingerprint from private_key where organization_id is not distinct from $1 order by created_at desc")
            .bind(owner)
            .fetch_all(&app.db),
        sqlx::query_scalar::<_, Option<String>>("select public_ip from server where is_local").fetch_optional(&app.db),
    )?;
    // Where a server without a public IP connects out to: this machine. Never a loopback address: the
    // other machine would connect to itself.
    let own = std::env::var("BETTER_AUTH_URL").ok().and_then(|u| url::Url::parse(&u).ok()?.host_str().map(str::to_owned)).unwrap_or_else(|| "localhost".into());
    let loopback = own.starts_with("localhost") || own.starts_with("127.") || matches!(own.as_str(), "0.0.0.0" | "::1" | "[::1]");
    let port: i64 = std::env::var("SERVE_TUNNEL_PORT").ok().and_then(|p| p.parse().ok()).filter(|p| *p != 0).unwrap_or(7822);
    // Root admins add instance servers through a connected tailnet too.
    let tailnets = if me.is_root && me.is_instance_admin { Some(tailnets(&app.db).await?) } else { None };
    Ok(Json(json!({
        "keys": keys,
        "tunnel": { "address": public_ip.flatten().unwrap_or_else(|| if loopback { String::new() } else { own }), "port": port },
        "tailnets": tailnets,
    })))
}

/// The header and menu around a server's pages.
pub async fn frame(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let db = &app.db;
    let (s, manage) = Server::view(db, &me, &id).await?;
    let is_ready = s.is_local || s.status == "ready";
    // New services go to the organization's default server unless someone picks another.
    let choices = servers::for_organization(db, &me.org.id).await?;
    let choice = choices.iter().find(|x| x.id == s.id);
    let is_default = choice.is_some_and(|x| x.is_default);
    let alerts: bool = sqlx::query_scalar("select exists (select from incident where server_id = $1 and resolved_at is null)").bind(&s.id).fetch_one(db).await?;
    let at = |host: &str| format!("{}@{host}{}", s.username, if s.port == 22 { String::new() } else { format!(":{}", s.port) });
    let address = match s.tailnet_address() {
        Some(address) => format!("{} · through Tailscale", at(address)),
        None if s.tunnel.is_some() => format!("{}@{} · no public IP, connects out through a tunnel", s.username, s.host),
        None => at(&s.host),
    };
    Ok(Json(json!({
        "server": { "id": s.id, "name": s.name, "isLocal": s.is_local, "status": s.status },
        "manage": manage,
        "own": s.owner_organization_id.as_ref().map_or(me.is_root, |owner| *owner == me.org.id),
        "address": (manage && !s.is_local).then_some(address),
        "isDefault": is_default,
        "canMakeDefault": me.is_admin && !is_default && choice.is_some() && is_ready,
        "warn": { "mesh": s.is_mesh_on() && Server::json(&s.mesh)["state"] == "error", "updates": Server::json(&s.os_updates)["run"]["state"] == "failed", "alerts": alerts },
        // Why it is not ready, for a server that is not asked for its health.
        "statusMessage": s.status_message,
        "asksHealth": is_ready,
        "cleanupDiskThreshold": settings::get(db, "cleanupDiskThreshold").await?.unwrap_or_else(|| json!(80)),
    })))
}

pub async fn general(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let db = &app.db;
    let (s, manage) = Server::view(db, &me, &id).await?;
    if !manage {
        return Ok(Json(json!({ "isAdmin": me.is_admin })));
    }
    // Keys of the server's owner (instance keys for instance servers).
    let keys: Vec<Named> =
        sqlx::query_as("select id, name from private_key where organization_id is not distinct from $1 order by name").bind(&s.owner_organization_id).fetch_all(db).await?;
    let mut details = s.details(s.services(db).await?);
    // Through Tailscale it is reached without its tunnel.
    details["tunnelConnected"] = (details["tunnelConnected"] == true || s.tailnet_address().is_some()).into();
    // The tailnet is the instance's: Root admins manage it, for the instance's servers.
    let choices = if me.is_instance_admin && s.owner_organization_id.is_none() { tailnets(db).await? } else { Vec::new() };
    let tailscale = Server::json(&s.tailscale);
    // Its device left the tailnet: the way back is its join command, offered right where the error shows.
    let filled = |v: &Value| v.as_str().is_some_and(|v| !v.is_empty());
    let rejoins = me.is_instance_admin && !s.is_local && filled(&tailscale["tailnetId"]) && filled(&tailscale["error"]);
    let listener = settings::get(db, "tunnelListener").await?.unwrap_or_default();
    Ok(Json(json!({
        "details": details,
        "keys": keys,
        "rejoin": rejoins.then(|| {
            let name = choices.iter().find(|t| tailscale["tailnetId"] == t.id.as_str()).map_or("the tailnet", |t| &t.name);
            json!({ "tailnetId": tailscale["tailnetId"], "tailnetName": name, "user": s.username })
        }),
        "tunnel": s.tunnel.as_ref().map(|t| json!({
            "connectedAt": t["connectedAt"],
            "remote": t["remote"],
            "joined": filled(&t["clientKey"]),
            "address": t["address"],
            "port": t["port"],
            "listenerError": listener["error"],
        })),
        "tailnets": (me.is_instance_admin && (s.tailscale.is_some() || !choices.is_empty())).then_some(choices),
        "hasTailscale": s.tailscale.is_some(),
    })))
}

pub async fn metrics(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let (s, manage) = Server::view(&app.db, &me, &id).await?;
    Ok(Json(json!({
        "serverId": s.id,
        "enabled": s.metrics_enabled,
        "hours": s.metrics_retention_hours,
        "manage": manage,
        "agent": (!s.is_local).then(|| agent(&s, Utc::now())),
    })))
}

/// How samples of a remote server arrive, from what its agent last did.
fn agent(s: &Server, now: DateTime<Utc>) -> Value {
    let a = Server::json(&s.agent);
    if a.is_null() {
        return json!({ "kind": if s.status == "ready" { "none" } else { "starting" } });
    }
    if let Some(error) = a["error"].as_str().filter(|e| !e.is_empty()) {
        return json!({ "kind": "error", "message": error });
    }
    let since = |v: &Value| v.as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok()).map(|at| (now - at).num_seconds());
    if since(&a["seenAt"]).is_some_and(|s| s < 5 * 60) {
        return json!({ "kind": if a["via"] == "ssh" { "ssh" } else { "push" }, "seenAt": a["seenAt"], "version": a["version"] });
    }
    if since(&a["installedAt"]).is_some_and(|s| s < 3 * 60) {
        return json!({ "kind": "starting" });
    }
    json!({ "kind": "error", "message": if a["seenAt"].is_string() { "no samples for a while" } else { "it has not reported yet" } })
}

pub async fn domains(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let s = Server::managed(&app.db, &me, &id).await?;
    Ok(Json(json!({
        "serverId": s.id,
        "isLocal": s.is_local,
        "host": s.host,
        "addressing": { "publicIp": s.public_ip.unwrap_or_default(), "wildcardDomain": s.wildcard_domain.unwrap_or_default(), "sslipFallback": s.sslip_fallback },
    })))
}

pub async fn alerts(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Incident {
        id: String,
        title: String,
        detail: Option<String>,
        severity: String,
        #[serde(serialize_with = "iso")]
        started_at: DateTime<Utc>,
        #[serde(serialize_with = "iso_opt")]
        resolved_at: Option<DateTime<Utc>>,
    }
    let s = Server::managed(&app.db, &me, &id).await?;
    let (saved, incidents) = tokio::try_join!(
        sqlx::query_scalar::<_, Value>("select config from server_alerts where server_id = $1").bind(&s.id).fetch_optional(&app.db),
        sqlx::query_as::<_, Incident>(
            "select id, title, detail, severity, started_at, resolved_at from incident where server_id = $1 and kind = 'resource' order by started_at desc limit 20"
        )
        .bind(&s.id)
        .fetch_all(&app.db),
    )?;
    let mut config = json!({ "enabled": true, "diskWarn": 85, "diskCritical": 95, "memory": 90, "cpu": 90, "cpuMinutes": 10 });
    for (key, value) in saved.as_ref().and_then(Value::as_object).into_iter().flatten() {
        config[key] = value.clone();
    }
    Ok(Json(json!({ "serverId": s.id, "serverName": if s.is_local { "this server" } else { &s.name }, "config": config, "incidents": incidents })))
}

pub async fn network(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let s = Server::managed(&app.db, &me, &id).await?;
    let outside: i32 = sqlx::query_scalar("select count(*)::int from server where not coalesce((mesh->>'enabled')::boolean, false)").fetch_one(&app.db).await?;
    let filled = |v: &Value| v.as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    let endpoint = &Server::json(&s.mesh)["endpoint"];
    let host = s.host.to_lowercase();
    let loopback = host.starts_with("localhost") || host.starts_with("127.") || host == "::1";
    // Nobody can connect to it: it connects out itself.
    let inside = s.tunnel.is_some() || Server::json(&s.tailscale)["only"] == true;
    let own = if s.is_local || loopback || inside { String::new() } else { s.host.clone() };
    Ok(Json(json!({
        "serverId": s.id,
        "serverName": s.name,
        "ready": s.is_local || s.status == "ready",
        "suggestedEndpoint": endpoint.as_str().map(str::to_owned).or(s.public_ip.clone()).unwrap_or(own),
        "behindNat": inside && filled(endpoint).is_none(),
        "outside": (outside - i32::from(!s.is_mesh_on())).max(0),
        "services": s.services(&app.db).await?,
    })))
}

pub async fn services(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: String,
        name: String,
        r#type: String,
        status: String,
        icon: Option<String>,
        engine: Option<String>,
        source_type: Option<String>,
        server_id: String,
        #[serde(serialize_with = "iso")]
        updated_at: DateTime<Utc>,
        project_id: String,
        project_name: String,
        environment_name: String,
        #[serde(skip)]
        organization_id: String,
    }
    let (s, _) = Server::view(&app.db, &me, &id).await?;
    // Services whose own server this is, and apps that run extra replicas here. Previews are listed with their app.
    let mut rows: Vec<Row> = sqlx::query_as(
        "select s.id, s.name, s.type, s.status, s.icon, s.database->>'engine' as engine, s.source->>'type' as source_type, s.server_id, s.updated_at, p.id as project_id, p.name as project_name,
           e.name as environment_name, p.organization_id
         from service s join project p on p.id = s.project_id join environment e on e.id = s.environment_id
         where s.preview_pr is null and (s.server_id = $1 or coalesce(s.distribution->'extraServerIds', '[]'::jsonb) ? $1) order by p.name, s.name",
    )
    .bind(&s.id)
    .fetch_all(&app.db)
    .await?;
    let all = rows.len();
    // Only this organization's services are shown; others are counted, never named.
    rows.retain(|r| r.organization_id == me.org.id && me.can_access_project(&r.project_id));
    // On a server Serve cannot reach, what its containers did is only the last thing it saw.
    if !s.is_local && matches!(s.status.as_str(), "unreachable" | "error") {
        for r in rows.iter_mut().filter(|r| matches!(r.status.as_str(), "running" | "crashed" | "restarting")) {
            r.status = "unknown".into();
        }
    }
    Ok(Json(json!({ "serverId": s.id, "serverName": s.name, "hidden": all - rows.len(), "services": rows })))
}

pub async fn danger(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let (s, manage) = Server::view(&app.db, &me, &id).await?;
    // The machine Serve runs on is never removed.
    if !manage || s.is_local {
        return Err(Error::not_found("Page"));
    }
    let tunnels: i32 = sqlx::query_scalar("select count(*)::int from cloudflare_tunnel where server_id = $1").bind(&s.id).fetch_one(&app.db).await?;
    let mut details = s.details(s.services(&app.db).await?);
    let device = Server::json(&s.tailscale);
    details["cloudflareTunnels"] = tunnels.into();
    details["tailnetDevice"] = match device["deviceId"].as_str().filter(|d| !d.is_empty()) {
        Some(_) if device["dnsName"].is_null() => device["hostname"].clone(),
        Some(_) => device["dnsName"].clone(),
        None => Value::Null,
    };
    Ok(Json(details))
}

pub async fn updates(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let s = Server::managed(&app.db, &me, &id).await?;
    Ok(Json(json!({ "serverId": s.id, "local": s.is_local, "state": s.os_updates, "sshUser": (!s.is_local).then_some(s.username) })))
}

pub async fn builds(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let s = Server::managed(&app.db, &me, &id).await?;
    Ok(Json(json!({
        "serverId": s.id,
        "builds": { "buildConcurrency": s.build_concurrency, "imageRetention": s.image_retention },
        "deployments": { "deployTimeoutMinutes": s.deploy_timeout_minutes, "deployQueueLimit": s.deploy_queue_limit },
    })))
}

pub async fn scans(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let s = Server::managed(&app.db, &me, &id).await?;
    Ok(Json(json!({ "serverId": s.id, "enabled": s.image_scan })))
}

pub async fn sharing(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let s = Server::managed(&app.db, &me, &id).await?;
    if !me.is_instance_admin {
        return Ok(Json(json!({ "organization": me.org.name })));
    }
    let organizations: Vec<Named> = sqlx::query_as("select id, name from organization order by created_at").fetch_all(&app.db).await?;
    Ok(Json(json!({
        "server": {
            "id": s.id,
            "name": s.name,
            "isLocal": s.is_local,
            "organizationIds": s.organization_ids,
            "ownerOrganizationId": s.owner_organization_id,
            "services": s.services(&app.db).await?,
            "tunnel": s.tunnel.is_some(),
        },
        "organizations": organizations,
    })))
}

/// For pages that show only what the running server says: who may open them.
pub async fn access(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let s = Server::managed(&app.db, &me, &id).await?;
    Ok(Json(json!({ "serverId": s.id, "name": s.name, "isLocal": s.is_local, "username": s.username, "canMove": me.is_instance_admin && me.is_root })))
}

pub async fn cleanup(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    let s = Server::managed(&app.db, &me, &id).await?;
    let (saved, history) = cleanup_settings(&app).await?;
    // Entries without a server are from before there could be more than one.
    let history: Vec<&Value> = history.as_array().into_iter().flatten().filter(|r| r["serverId"].as_str().unwrap_or("local") == s.id).collect();
    Ok(Json(json!({
        "serverId": s.id,
        "isInstanceAdmin": me.is_instance_admin,
        "lastAt": history.first().map(|r| &r["at"]),
        "history": history,
        "settings": saved,
    })))
}

async fn cleanup_settings(app: &App) -> Result<(Map<String, Value>, Value)> {
    let mut all: Map<String, Value> = [
        ("cleanupEnabled", json!(true)),
        ("cleanupIntervalHours", json!(24)),
        ("cleanupDiskThreshold", json!(80)),
        ("cleanupBuildCacheDays", json!(7)),
        ("cleanupUnusedImages", json!(false)),
        ("cleanupUnusedVolumes", json!(false)),
        ("cleanupUnusedNetworks", json!(false)),
        ("cleanupHistory", json!([])),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let keys: Vec<String> = all.keys().cloned().collect();
    all.extend(settings::many(&app.db, &keys).await?);
    let history = all.shift_remove("cleanupHistory").unwrap_or_default();
    Ok((all, history))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_is_as_ssh_shows_it() {
        // ssh-keygen -lf of this key.
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl github.com";
        assert_eq!(fingerprint(key), "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU");
    }
}
