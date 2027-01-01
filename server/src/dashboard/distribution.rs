//! Apps on more than one server.

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::service::Service;
use crate::{common::error::Result, mesh::Mesh};

/// Where an app is built, stored and run, with every field.
pub fn normalized(s: &Service) -> Value {
    normal(&s.server_id, s.distribution.as_ref().unwrap_or(&Value::Null))
}

/// The main server is neither the build server nor an extra one, and each comes once.
pub fn normal(own: &str, d: &Value) -> Value {
    let text = |key: &str| d[key].as_str().map(str::trim).filter(|v| !v.is_empty());
    let mut extra = super::service::run_on(own, Some(d));
    extra.remove(0);
    json!({
        "buildServerId": text("buildServerId").filter(|id| *id != own),
        "registryId": text("registryId"),
        "repository": text("repository"),
        "tag": text("tag"),
        "tagLatest": d["tagLatest"] == true,
        "extraServerIds": extra,
        "loadBalance": d["loadBalance"].as_bool(),
    })
}

/// Whether its own server spreads visitors over the others.
pub fn balances(s: &Service) -> bool {
    s.distribution.as_ref().is_some_and(|d| d["loadBalance"] == true) && s.servers().len() > 1
}

/// What the servers did with a deployment: (its status, a target per server).
async fn deployment(db: &PgPool, s: &Service) -> Result<Option<(String, Vec<Value>)>> {
    let row: Option<(String, Option<Value>)> =
        sqlx::query_as("select status, targets from deployment where id = $1 and service_id = $2").bind(&s.current_deployment_id).bind(&s.id).fetch_optional(db).await?;
    Ok(row.map(|(status, targets)| (status, targets.and_then(|t| t.as_array().cloned()).unwrap_or_default())))
}

fn target<'a>(targets: &'a [Value], server: &str) -> Option<&'a str> {
    targets.iter().find(|t| t["serverId"] == server).and_then(|t| t["status"].as_str())
}

/// Every server an app runs on, the main one first, with what visitors need to enter through it.
pub async fn entry_servers(db: &PgPool, s: &Service, organization_id: &str) -> Result<Vec<Value>> {
    #[derive(FromRow)]
    struct Server {
        id: String,
        name: String,
        status: String,
        is_local: bool,
        proxy_kind: String,
        proxy_stopped: bool,
        public_ip: Option<String>,
        http: i32,
        https: i32,
        challenge: Option<String>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Tunnel {
        id: String,
        #[serde(skip)]
        server_id: String,
        account_id: String,
        account_name: String,
        status: String,
    }
    let ids = s.servers();
    let (servers, tunnels, shared) = tokio::try_join!(
        sqlx::query_as::<_, Server>(
            "select id, name, status, is_local, proxy_kind, proxy_stopped, public_ip, proxy_http_port as http, proxy_https_port as https, proxy_config->'traefik'->>'acmeChallenge' as challenge
             from server where id = any($1)",
        )
        .bind(&ids)
        .fetch_all(db),
        sqlx::query_as::<_, Tunnel>(
            "select t.id, t.server_id, t.cloudflare_account_id as account_id, a.name as account_name, t.status
             from cloudflare_tunnel t join cloudflare_account a on a.id = t.cloudflare_account_id
             where t.organization_id = $1 and t.server_id = any($2) and t.service_id is null order by t.created_at",
        )
        .bind(organization_id)
        .bind(&ids)
        .fetch_all(db),
        sqlx::query_scalar::<_, bool>("select exists (select from cloudflare_tunnel where service_id = $1)").bind(&s.id).fetch_one(db),
    )?;
    let targets = deployment(db, s).await?.map(|(_, targets)| targets).unwrap_or_default();
    // With load balancing, the main server reaches the others only through a private network.
    let mesh = if balances(s) { Some(Mesh::load(db).await?) } else { None };
    Ok(ids
        .iter()
        .filter_map(|id| {
            let x = servers.iter().find(|x| x.id == *id)?;
            let main = *id == s.server_id;
            let mut out = json!({
                "id": id,
                "name": x.name,
                "main": main,
                "reachable": x.is_local || x.status == "ready",
                "proxyKind": x.proxy_kind,
                "proxyStopped": x.proxy_stopped,
                "publicIp": x.public_ip,
                "tunnels": tunnels.iter().filter(|t| t.server_id == *id).collect::<Vec<_>>(),
                // Before any deploy (or one without targets) the main server is all there is.
                "deployed": main || target(&targets, id) == Some("success"),
                "proxyPorts": { "http": x.http, "https": x.https },
                "acmeChallenge": x.challenge.as_deref().unwrap_or("http"),
            });
            if shared {
                out["sharedTunnel"] = true.into();
            }
            if let Some(mesh) = &mesh {
                out["apartFrom"] = ids.iter().filter(|o| *o != id && !mesh.connected(id, o)).cloned().collect::<Vec<_>>().into();
            }
            Some(out)
        })
        .collect())
}

/// The service's domains as the plan for its entry servers reads them.
pub async fn entry_domains(db: &PgPool, service_id: &str) -> Result<Vec<Value>> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        id: String,
        hostname: String,
        generated: bool,
        https: bool,
        tunnel_id: Option<String>,
        wants_tunnel: bool,
        tunnel_account_id: Option<String>,
        shared_tunnel: bool,
        cloudflare_account_id: Option<String>,
        cloudflare_zone_id: Option<String>,
        managed_record: bool,
    }
    let rows: Vec<Entry> = sqlx::query_as(
        "select d.id, d.hostname, d.generated, d.https, d.tunnel_id, d.wants_tunnel, t.cloudflare_account_id as tunnel_account_id, t.service_id is not null as shared_tunnel,
           d.cloudflare_account_id, d.cloudflare_zone_id, coalesce(d.cloudflare_record_id, '') <> '' as managed_record
         from domain d left join cloudflare_tunnel t on t.id = d.tunnel_id where d.service_id = $1 order by d.created_at, d.id",
    )
    .bind(service_id)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(|r| json!(r)).collect())
}

/// Servers that an app's main one shares no private network with, so that load balancing sends them nobody.
pub struct Apart {
    main: String,
    names: String,
    is_one: bool,
}

impl Apart {
    pub async fn find(db: &PgPool, main: &str, others: &[String]) -> Result<Option<Self>> {
        if others.is_empty() {
            return Ok(None);
        }
        let mesh = Mesh::load(db).await?;
        let apart: Vec<&String> = others.iter().filter(|id| !mesh.connected(main, id)).collect();
        if apart.is_empty() {
            return Ok(None);
        }
        let rows: Vec<(String, String)> = sqlx::query_as("select id, name from server where id = $1 or id = any($2)").bind(main).bind(others).fetch_all(db).await?;
        let name = |id: &str| rows.iter().find(|(x, _)| x == id).map_or("a server", |(_, name)| name);
        let list: Vec<&str> = apart.iter().map(|id| name(id)).collect();
        let names = match list.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => list.concat(),
        };
        Ok(Some(Self { main: name(main).into(), names, is_one: list.len() == 1 }))
    }

    fn words(&self) -> (&'static str, &'static str) {
        if self.is_one { ("is", "it") } else { ("are", "them") }
    }

    /// Why it cannot be turned on.
    pub fn refusal(&self) -> String {
        let (Self { main, names, .. }, (is, them)) = (self, self.words());
        format!(
            "{names} {is} not in a private network with {main}, so load balancing cannot send {them} any visitors. Add {them} and {main} to the same private network in Servers → Private network first, then try again. Or turn load balancing off to run the app there without visitors."
        )
    }

    /// The same once it is on: a server left the network.
    pub fn warning(&self) -> String {
        let (Self { main, names, .. }, (is, them)) = (self, self.words());
        format!(
            "{names} {is} not in a private network with {main}, so every visitor goes to the replicas on {main}. Add {them} back to the same private network to share the visitors again."
        )
    }
}

/// Load balancing over servers that left the private network: visitors stay on the main server.
pub async fn balance_warning(db: &PgPool, s: &Service) -> Result<Option<String>> {
    if !balances(s) {
        return Ok(None);
    }
    Ok(Apart::find(db, &s.server_id, &s.servers()[1..]).await?.map(|a| a.warning()))
}

/// How each extra server takes part in the load balancing.
async fn traffic(db: &PgPool, s: &Service, mesh: &Mesh) -> Result<Value> {
    if !balances(s) {
        return Ok(json!({}));
    }
    let (checks, proxy): (Option<Value>, Option<Value>) = sqlx::query_as("select balance, proxy from service where id = $1").bind(&s.id).fetch_one(db).await?;
    let checks = checks.unwrap_or_default();
    // Main server first: the others wait while the main server's replicas answer.
    let main_first = proxy.is_some_and(|p| p["balancing"] == "main-first");
    let standby = main_first && checks["main"]["ok"] != false;
    let addresses: Vec<(String, String)> = sqlx::query_as("select server_id, key from mesh_address where key like 'lb:' || $1 || ':%'").bind(&s.id).fetch_all(db).await?;
    let (status, targets) = deployment(db, s).await?.unwrap_or_default();
    // Pending or deploying only counts while the deploy runs: one cut short leaves those servers on an
    // older version, which gets no traffic.
    let runs = matches!(status.as_str(), "queued" | "building" | "deploying");
    let replicas = s.runtime["replicas"].as_i64().filter(|n| *n != 0).unwrap_or(1).clamp(1, 20);
    let mut out = json!({});
    for id in &s.servers()[1..] {
        let deployed = matches!((target(&targets, id), runs), (Some("success"), _) | (Some("pending" | "deploying"), true));
        let linked = mesh.connected(&s.server_id, id);
        let health = |slot: i64| &checks["copies"][format!("{id}:{slot}")];
        let problem = |slot: i64| {
            if !linked {
                Some("network")
            } else if !addresses.iter().any(|(server, key)| server == id && *key == format!("lb:{}:{id}:{slot}", s.id)) {
                Some("address")
            } else if !deployed {
                Some("deploy")
            } else {
                (health(slot)["ok"] == false).then_some("down")
            }
        };
        let problems: Vec<Option<&str>> = (1..=replicas).map(problem).collect();
        let up = problems.iter().filter(|p| p.is_none()).count();
        let worst = ["network", "address", "deploy", "down"].into_iter().find(|p| problems.contains(&Some(p))).filter(|_| up == 0);
        let down = (1..=replicas).map(health).find(|h| h["ok"] == false).unwrap_or(&Value::Null);
        out[id] = json!({ "problem": worst, "up": up, "total": replicas, "error": down["error"], "since": down["since"], "standby": standby, "takeover": main_first && !standby });
    }
    Ok(out)
}

/// The servers and registry section of an app's settings.
pub async fn section(db: &PgPool, s: &Service, organization_id: &str, is_admin: bool, servers: &[super::servers::ServerChoice]) -> Result<Value> {
    #[derive(FromRow, Serialize)]
    struct Registry {
        id: String,
        name: String,
        host: String,
        namespace: Option<String>,
        username: String,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Last {
        deployment_id: String,
        targets: Option<Value>,
        registry_image: Option<String>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Shared {
        id: String,
        status: String,
        status_message: Option<String>,
        account_name: String,
        hostnames: Vec<String>,
    }
    let (registries, last, domains, public_ip, accounts, shared) = tokio::try_join!(
        sqlx::query_as::<_, Registry>("select id, name, host, namespace, username from container_registry where organization_id = $1 order by created_at, id").bind(organization_id).fetch_all(db),
        sqlx::query_as::<_, Last>("select id as deployment_id, targets, registry_image from deployment where id = $1").bind(&s.current_deployment_id).fetch_optional(db),
        sqlx::query_as::<_, (i32, i32)>("select count(*)::int, count(tunnel_id)::int from domain where service_id = $1").bind(&s.id).fetch_one(db),
        sqlx::query_scalar::<_, Option<String>>("select public_ip from server where id = $1").bind(&s.server_id).fetch_one(db),
        sqlx::query_as::<_, (String, String)>("select id, name from cloudflare_account where organization_id = $1 and provider = 'cloudflare' order by name").bind(organization_id).fetch_all(db),
        // One without domains is winding down after it was turned off: off already.
        sqlx::query_as::<_, Shared>(
            "select t.id, t.status, t.status_message, a.name as account_name, array(select hostname from domain d where d.tunnel_id = t.id order by d.created_at, d.id) as hostnames
             from cloudflare_tunnel t join cloudflare_account a on a.id = t.cloudflare_account_id where t.service_id = $1 limit 1",
        )
        .bind(&s.id)
        .fetch_optional(db),
    )?;
    let mesh = Mesh::load(db).await?;
    let mut out = json!({
        // Only apps with a domain: without one, no proxy sends visitors anywhere.
        "traffic": if domains.0 > 0 { traffic(db, s, &mesh).await? } else { json!({}) },
        // How visitors reach the own server: its public address, or a Cloudflare Tunnel per domain.
        "entry": { "publicIp": public_ip, "domains": domains.0, "tunneled": domains.1 },
        // Built images can come from a build server and a registry.
        "gitSource": matches!(s.source()["type"].as_str(), Some("git" | "dockerfile" | "upload")),
        "servers": servers.iter().map(|x| json!({ "id": x.id, "name": x.name, "status": x.status, "isLocal": x.is_local })).collect::<Vec<_>>(),
        // Servers the main server shares no private network with: load balancing cannot reach them.
        "apart": servers.iter().filter(|x| x.id != s.server_id && !mesh.connected(&s.server_id, &x.id)).map(|x| &x.id).collect::<Vec<_>>(),
        "registries": registries,
        "initial": normalized(s),
        "last": last,
        "canEdit": is_admin && s.parent_service_id.is_none(),
        "closest": {
            "tunnel": shared.filter(|t| !t.hostnames.is_empty()),
            "accounts": accounts.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>(),
        },
    });
    // Any server the app runs on can be made the main one.
    if s.parent_service_id.is_none() && s.servers().len() > 1 {
        out["entryServers"] = entry_servers(db, s, organization_id).await?.into();
        out["entryDomains"] = entry_domains(db, &s.id).await?.into();
    }
    Ok(out)
}
