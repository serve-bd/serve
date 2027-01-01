//! Public names of databases, poolers and read replicas: DNS records, certificates, and where someone reaches them
//! from outside.

use std::collections::BTreeSet;

use bollard::models::{ContainerCreateBody, HostConfig};
use serde_json::{Value, json};

use super::tls;
use crate::{
    App,
    cloudflare::tunnels,
    dashboard::Service,
    docker,
    domains::{
        certificates,
        dns::{self, Client},
    },
    services::teardown::{DATABASE_MARK, remove_database_records},
};

/// Where a database is reached from outside: its own name or the server's address, and its port. `verified`: the
/// name's certificate is there, so clients can check it.
pub struct Outside {
    pub host: String,
    pub port: i64,
    pub verified: bool,
}

pub async fn public_ip(app: &App, server_id: &str) -> sqlx::Result<Option<String>> {
    let ip: Option<Option<String>> = sqlx::query_scalar("select public_ip from server where id = $1").bind(server_id).fetch_optional(&app.db).await?;
    Ok(ip.flatten().filter(|ip| !ip.is_empty()))
}

/// None: it has no public port.
pub async fn outside(app: &App, s: &Service) -> anyhow::Result<Option<Outside>> {
    let cfg = s.database();
    let Some(port) = cfg["publicPort"].as_i64().filter(|p| *p > 0 && cfg["publicBind"] != "127.0.0.1") else { return Ok(None) };
    let own = cfg["domain"].as_str().filter(|d| !d.is_empty() && cfg["domainTunnelId"].as_str().is_none_or(str::is_empty));
    let host = match own {
        Some(name) => Some(name.to_owned()),
        None => public_ip(app, &s.server_id).await?,
    };
    let verified = match own.filter(|_| cfg["tls"]["enabled"] == true) {
        Some(name) => tls::is_active(app, &s.organization_id, &s.server_id, name).await?,
        None => false,
    };
    Ok(host.map(|host| Outside { host, port, verified }))
}

/// Whether an address takes a connection from outside, asked from another server: one behind a router can have the
/// port open and still not answer from the internet. None: there is no other server to ask from.
pub async fn answers(app: &App, ip: &str, port: i64, server_id: &str) -> Option<bool> {
    let others: Vec<String> = sqlx::query_scalar("select id from server where id <> $1 and status = 'ready' order by created_at").bind(server_id).fetch_all(&app.db).await.ok()?;
    for id in others {
        let Ok(m) = app.machine(&id).await else { continue };
        let body = ContainerCreateBody {
            image: Some("alpine:3.22.6".into()),
            cmd: Some(["nc", "-z", "-w", "5", ip, &port.to_string()].map(str::to_owned).into()),
            labels: Some([(docker::label::KIND.to_owned(), "helper".to_owned())].into()),
            host_config: Some(HostConfig { network_mode: Some("bridge".into()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        if let Ok((code, _)) = docker::run_once(&m.docker, body, |_| {}).await {
            return Some(code == 0);
        }
    }
    None
}

/// What came of a change of name.
#[derive(Default)]
pub struct Synced {
    pub warnings: Vec<String>,
    /// Servers whose port does not answer from outside: the name leaves them out.
    pub unreachable: Vec<String>,
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().filter(|t| !t.is_empty())
}

/// Leads the name of a pooler or of replicas to their servers, each with a certificate, and takes the old name
/// away. `before` and `next`: the public side as it is saved; null when it is private.
pub async fn sync(app: &App, s: &Service, before: &Value, next: &Value, servers: &[String]) -> anyhow::Result<Synced> {
    let mut out = Synced::default();
    let organization = &s.organization_id;
    let host = text(next, "domain");
    if let Some(name) = host {
        let mut ips = Vec::new();
        for id in servers {
            let Some(ip) = public_ip(app, id).await? else { continue };
            // A port that only some may reach cannot be asked from elsewhere.
            let port = next["port"].as_i64().filter(|p| *p > 0 && next["allow"].as_array().is_none_or(Vec::is_empty));
            if let Some(port) = port
                && answers(app, &ip, port, id).await == Some(false)
            {
                out.unreachable.push(id.clone());
                continue;
            }
            ips.push((id.clone(), ip));
        }
        match dns::account_for(app, &[name.to_owned()], organization, None).await? {
            Some(account) if !ips.is_empty() => {
                let point = async {
                    let client = Client::of_account(app, &account).await?;
                    let Some(zone) = client.zone_of(name).await? else { return Ok(()) };
                    client.point_at_all(&zone, name, &ips.iter().map(|(_, ip)| ip.clone()).collect::<Vec<_>>(), DATABASE_MARK).await
                };
                if let Err(e) = point.await {
                    out.warnings.push(format!("DNS records not created: {e:#}"));
                }
            }
            Some(_) => {}
            None => {
                let what = if servers.len() > 1 { "each replica server's IP with an A record" } else { "this server's IP with an A record" };
                out.warnings.push(format!("Point {name} at {what}. If it is in Cloudflare, keep it DNS only (grey cloud)."));
            }
        }
        for (id, _) in &ips {
            if let Err(why) = tls::ensure(app, name, id, organization).await? {
                out.warnings.push(why);
            }
        }
    }
    if let Some(tunnel) = text(before, "tunnelId") {
        let _ = tunnels::sync_routes(app, tunnel).await;
    }
    if let Some(old) = text(before, "domain").filter(|o| Some(*o) != host) {
        let all: BTreeSet<&str> = servers.iter().map(String::as_str).chain([s.server_id.as_str()]).collect();
        for id in all {
            certificates::retire_for(app, old, id, organization).await?;
        }
        if let Err(e) = remove_database_records(app, old, organization).await {
            out.warnings.push(format!("The DNS records of {old} were not removed: {e:#}"));
        }
    }
    Ok(out)
}

/// The settings of an add-on's public side with the servers that do not answer.
pub fn with_unreachable(public: &Value, servers: &[String]) -> Value {
    let mut out = public.clone();
    out["unreachable"] = if servers.is_empty() { Value::Null } else { json!(servers) };
    out
}
