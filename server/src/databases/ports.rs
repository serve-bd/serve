//! Ports databases take on servers

use std::collections::BTreeSet;

use anyhow::bail;
use bollard::query_parameters::ListContainersOptions;
use serde_json::Value;

use crate::{App, docker::label, machine::Machine, variables::vars};

/// Whose port it is: the database's own, its pooler's or that of its replicas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Holder {
    Database,
    Pooler,
    Replicas,
}

/// The servers a database's replicas run on.
pub fn replica_servers(own: &str, cfg: &Value) -> Vec<String> {
    let source = vars::Source { name: "", slug: "", hostname: None, kind: "database", runtime: &Value::Null, database: Some(cfg), compose: None };
    let on: Vec<&str> = source.replicas();
    let instances = cfg["replica"]["instances"].as_array();
    on.iter().map(|id| instances.into_iter().flatten().find(|r| r["id"] == *id).and_then(|r| r["serverId"].as_str()).unwrap_or(own).to_owned()).collect()
}

/// Ports that databases hold on a server, whether they run or not. `except`: the one that is about to change.
pub async fn held(app: &App, server_id: &str, except: (&str, Holder)) -> sqlx::Result<BTreeSet<u16>> {
    let all: Vec<(String, String, Value)> =
        sqlx::query_as("select id, server_id, database from service where type = 'database' and database is not null").fetch_all(&app.db).await?;
    let mut out = BTreeSet::new();
    for (id, server, cfg) in all {
        let here = server == server_id;
        let mut hold = |holder: Holder, port: &Value, there: bool| {
            if let Some(port) = port.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0 && there && (id.as_str(), holder) != except) {
                out.insert(port);
            }
        };
        hold(Holder::Database, &cfg["publicPort"], here);
        hold(Holder::Pooler, &cfg["pooler"]["public"]["port"], here && cfg["pooler"]["enabled"] == true);
        hold(Holder::Replicas, &cfg["replica"]["public"]["port"], replica_servers(&server, &cfg).iter().any(|s| s == server_id));
    }
    Ok(out)
}

/// Ports of the machine that other services' containers publish, and those Serve has itself.
pub async fn published(m: &Machine, service_id: &str) -> anyhow::Result<BTreeSet<u16>> {
    let (http, https) = m.proxy_ports();
    let mut out: BTreeSet<u16> = [http, https].into_iter().filter(|p| *p > 0).collect();
    if m.is_local() {
        out.insert(3000);
        out.extend(std::env::var("PORT").ok().and_then(|p| p.parse::<u16>().ok()));
    }
    for c in m.docker.list_containers(None::<ListContainersOptions>).await? {
        if c.labels.as_ref().and_then(|l| l.get(label::SERVICE)).is_some_and(|s| s == service_id) {
            continue;
        }
        out.extend(c.ports.into_iter().flatten().filter_map(|p| p.public_port));
    }
    Ok(out)
}

/// Ports something of the machine itself listens on, like its own PostgreSQL.
async fn listening(m: &Machine) -> BTreeSet<u16> {
    let out = m.run("ss -ltnH 2>/dev/null || netstat -ltn 2>/dev/null").await.map(|o| o.stdout).unwrap_or_default();
    out.lines().filter_map(|l| l.split_whitespace().nth(3)?.rsplit(':').next()?.parse().ok()).collect()
}

/// Every port in use on a server, for one that is about to take a port.
pub async fn busy(app: &App, server_id: &str, holder: (&str, Holder)) -> anyhow::Result<BTreeSet<u16>> {
    let m = app.machine(server_id).await?;
    let mut all = published(&m, holder.0).await?;
    all.extend(held(app, server_id, holder).await?);
    all.extend(listening(&m).await);
    Ok(all)
}

/// A port that is free on all of these servers, from `start` on.
pub async fn free(app: &App, servers: &[String], holder: (&str, Holder), start: u16) -> anyhow::Result<u16> {
    let mut taken = BTreeSet::new();
    for id in servers {
        taken.extend(busy(app, id, holder).await?);
    }
    match (start..=u16::MAX).find(|p| !taken.contains(p)) {
        Some(port) => Ok(port),
        None => bail!("No free port on the server."),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn where_replicas_run() {
        let cfg = json!({ "engine": "postgres", "replica": { "enabled": true, "instances": [{ "id": "1", "serverId": "b" }, { "id": "2" }] } });
        assert_eq!(replica_servers("a", &cfg), ["b", "a"]);
        assert_eq!(replica_servers("a", &json!({ "engine": "postgres", "replica": { "enabled": true } })), ["a"]);
        assert!(replica_servers("a", &json!({ "engine": "postgres" })).is_empty());
    }
}
