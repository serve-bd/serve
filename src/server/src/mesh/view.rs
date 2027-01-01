//! What the page of a server shows of the private network.

use std::collections::HashSet;

use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    plan::{self, config, endpoint, linked, needed, peer_endpoint, server_address},
    sync,
};
use crate::{App, api::org::by_name};

/// `ask`: also what its agent reports now.
pub async fn overview(app: &App, server_id: &str, ask: bool) -> anyhow::Result<Value> {
    #[derive(FromRow)]
    struct Server {
        id: String,
        name: String,
        mesh: Option<Value>,
        mesh_index: Option<i32>,
        owner_organization_id: Option<String>,
    }
    #[derive(FromRow)]
    struct Held {
        ip: String,
        key: String,
        service_id: Option<String>,
        service_name: Option<String>,
        project_id: Option<String>,
        environment_name: Option<String>,
        project_name: Option<String>,
    }
    let db = &app.db;
    let (servers, mut networks, links) = tokio::try_join!(
        sqlx::query_as::<_, Server>("select id, name, mesh, mesh_index, owner_organization_id from server").fetch_all(db),
        sqlx::query_as::<_, (String, String, Option<String>)>("select id, name, organization_id from private_network").fetch_all(db),
        sqlx::query_as::<_, (String, String)>("select network_id, server_id from private_network_member").fetch_all(db),
    )?;
    let enabled = |s: &Server| s.mesh.as_ref().is_some_and(|m| m["enabled"] == true);
    let joined = |s: &Server| enabled(s) && s.mesh_index.is_some();
    let row = servers.iter().find(|s| s.id == server_id);
    let state = sync::load(app).await?;
    let own = state.as_ref().and_then(|s| s.servers.iter().find(|x| x.id == server_id));
    let agent = match own.filter(|_| ask) {
        Some(_) => match app.machine(server_id).await {
            Ok(m) => sync::status(&m).await.map(Value::Object),
            Err(_) => None,
        },
        None => None,
    };
    let (mut peers, mut reachable, mut wanted) = (Vec::new(), Vec::new(), HashSet::new());
    if let (Some(state), Some(own)) = (&state, own) {
        let mut others: Vec<&plan::Server> = state.servers.iter().filter(|p| linked(own, p)).collect();
        others.sort_by_key(|p| p.index);
        for p in others {
            let seen = agent.iter().flat_map(|a| a["peers"].as_array().into_iter().flatten()).find(|x| x["publicKey"] == p.public_key.as_str()).cloned().unwrap_or_default();
            let (dialed, s) = (peer_endpoint(own, p), servers.iter().find(|s| s.id == p.id));
            let mesh = s.and_then(|s| s.mesh.clone()).unwrap_or_default();
            let number = |k: &str| seen[k].as_i64().unwrap_or(0);
            peers.push(json!({
                "serverId": p.id, "name": s.map(|s| &s.name), "address": server_address(p.index),
                "endpoint": seen["endpoint"].as_str().map(str::to_owned).or_else(|| dialed.map(|d| endpoint(d, p.port))),
                "latestHandshake": number("latestHandshake"), "rx": number("rx"), "tx": number("tx"), "state": mesh["state"], "message": mesh["message"],
                // One that is reached through the tailnet can be dialed.
                "nat": dialed.is_none(), "tailnet": own.endpoint.is_none() && p.endpoint.is_none() && dialed.is_some(),
            }));
        }
        let needs = needed(&state.servers, &state.services);
        let imports = config(own, "", &state.servers, &state.services, &state.addresses, &needs).imports;
        let ips: Vec<&String> = imports.iter().map(|i| &i.ip).collect();
        let from: Vec<(String, String, String, String, String)> = sqlx::query_as(
            "select a.ip, s.id, s.name, s.project_id, v.name from mesh_address a join service s on s.id = a.service_id join server v on v.id = a.server_id where a.ip = any($1)",
        )
        .bind(ips)
        .fetch_all(db)
        .await?;
        reachable = imports
            .iter()
            .map(|i| {
                let r = from.iter().find(|r| r.0 == i.ip);
                json!({
                    "ip": i.ip, "names": i.aliases, "serviceName": r.map(|r| &r.2).or(i.aliases.first()), "serverName": r.map_or("", |r| &r.4),
                    "href": r.map(|(_, id, _, project, _)| format!("/projects/{project}/services/{id}")),
                })
            })
            .collect();
        wanted = needs.into_iter().filter(|n| n.server_id == server_id).map(|n| n.key).collect();
    }
    let mut held: Vec<Held> = if own.is_some() {
        sqlx::query_as(
            "select a.ip, a.key, a.service_id, s.name as service_name, s.project_id, e.name as environment_name, p.name as project_name from mesh_address a left join service s on s.id = a.service_id
             left join environment e on e.id = coalesce(a.environment_id, s.environment_id) left join project p on p.id = e.project_id where a.server_id = $1",
        )
        .bind(server_id)
        .fetch_all(db)
        .await?
    } else {
        Vec::new()
    };
    held.sort_by_key(|a| a.ip.split('.').filter_map(|p| p.parse::<u32>().ok()).collect::<Vec<_>>());
    let addresses: Vec<Value> = held
        .iter()
        .map(|a| {
            let (is_environment, service) = (a.key.starts_with("env:"), a.service_name.as_deref().unwrap_or("Service"));
            let name = if is_environment {
                a.environment_name.clone().unwrap_or_else(|| "Environment".into())
            } else if a.key.starts_with("lb:") {
                format!("{service} · copy for load balancing")
            } else {
                a.key.split(':').nth(2).filter(|p| !p.is_empty()).map_or_else(|| service.to_owned(), |part| format!("{service} · {part}"))
            };
            let href = a.service_id.as_ref().zip(a.project_id.as_ref()).map(|(id, project)| format!("/projects/{project}/services/{id}"));
            json!({
                "ip": a.ip, "kind": if is_environment { "environment" } else { "service" }, "name": name, "projectName": a.project_name, "environmentName": a.environment_name, "href": href,
                // Handed out, but nothing needs it now.
                "idle": !wanted.contains(&a.key),
            })
        })
        .collect();
    networks.sort_by(|a, b| by_name(&a.1, &b.1));
    // Those of who owns the server, and any that it is in.
    let networks: Vec<Value> = networks
        .iter()
        .filter_map(|(id, name, organization)| {
            let mut members: Vec<&Server> = servers.iter().filter(|s| links.iter().any(|(n, of)| n == id && *of == s.id)).collect();
            members.sort_by(|a, b| by_name(&a.name, &b.name));
            let member = members.iter().any(|s| s.id == server_id);
            let shown = member || *organization == row.and_then(|r| r.owner_organization_id.clone());
            shown.then(|| json!({ "id": id, "name": name, "servers": members.iter().map(|s| json!({ "id": s.id, "name": s.name, "joined": joined(s) })).collect::<Vec<_>>(), "member": member }))
        })
        .collect();
    let mesh = row.and_then(|r| r.mesh.clone()).unwrap_or_default();
    let stale = agent.as_ref().is_some_and(|a| chrono::Utc::now().timestamp() - a["updatedAt"].as_i64().unwrap_or(0) > 30);
    let agent = agent.map(|mut a| {
        a.as_object_mut().map(|o| o.shift_remove("peers"));
        a
    });
    Ok(json!({
        "enabled": row.is_some_and(enabled), "networks": networks, "state": mesh["state"], "message": mesh["message"], "endpoint": mesh["endpoint"], "port": mesh["port"],
        "address": own.map(|o| server_address(o.index)), "agent": agent, "stale": stale, "peers": peers, "reachable": reachable, "addresses": addresses,
    }))
}
