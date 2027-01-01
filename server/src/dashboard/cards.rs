//! The services of an environment as cards, and what deleted ones left behind.

use std::collections::{BTreeSet, HashMap, HashSet};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::{
    data::shown_status,
    issues,
    project::{Project, current, environments},
    service::run_on,
    volumes,
};
use crate::{
    App, Shared,
    access::session::Member,
    api::{Query, iso},
    common::error::{Answer, Error, Result},
    mesh::Mesh,
    variables::refs::{self, Named},
};

#[derive(Deserialize)]
pub struct EnvironmentQuery {
    env: Option<String>,
}

/// The project's page.
pub async fn view(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<EnvironmentQuery>) -> Answer {
    let project = Project::open(&app.db, &me, &id).await?;
    let all = environments(&app.db, &project.id).await?;
    let open = current(&all, q.env.as_deref())?;
    let canvas: Option<Value> = sqlx::query_scalar("select canvas from environment where id = $1").bind(&open.id).fetch_one(&app.db).await?;
    let positions = canvas.map(|mut c| c["positions"].take()).filter(|p| !p.is_null()).unwrap_or_else(|| json!({}));
    Ok(Json(json!({
        "project": { "id": project.id, "name": project.name, "color": project.color, "groupServices": project.group_services },
        "environments": all.iter().map(|e| json!({ "id": e.id, "name": e.name })).collect::<Vec<_>>(),
        "environment": { "id": open.id, "name": open.name },
        "initialServices": services(&app, &open.id).await?,
        "initialKept": kept(&app.db, &open.id, &me.org.id).await?,
        "positions": positions,
    })))
}

#[derive(Deserialize)]
pub struct ServicesQuery {
    env: Option<String>,
}

/// GET /api/projects/{id}/services?env=<id>: the cards again, for a page that stays open.
pub async fn refresh(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<ServicesQuery>) -> Answer {
    let not_found = || Error::Status(StatusCode::NOT_FOUND, "Not found".into());
    let project = Project::open(&app.db, &me, &id).await.map_err(|e| if matches!(e, Error::Status(..)) { not_found() } else { e })?;
    let open: String =
        sqlx::query_scalar("select id from environment where id = $1 and project_id = $2").bind(q.env).bind(&project.id).fetch_optional(&app.db).await?.ok_or_else(not_found)?;
    Ok(Json(json!({ "services": services(&app, &open).await?, "kept": kept(&app.db, &open, &me.org.id).await? })))
}

#[derive(FromRow)]
struct Service {
    id: String,
    name: String,
    slug: String,
    r#type: String,
    icon: Option<String>,
    status: String,
    server_id: String,
    source: Option<Value>,
    runtime: Value,
    database: Option<Value>,
    compose: Option<Value>,
    distribution: Option<Value>,
    balance: Option<Value>,
    proxy: Option<Value>,
    current_deployment_id: Option<String>,
}

impl Named for Service {
    fn name(&self) -> &str {
        &self.name
    }
    fn slug(&self) -> &str {
        &self.slug
    }
}

impl Service {
    /// The servers it runs on, its own first.
    fn servers(&self) -> Vec<String> {
        run_on(&self.server_id, self.distribution.as_ref().filter(|_| self.r#type == "app"))
    }

    /// Whether its own server spreads visitors over the others.
    fn balances(&self) -> bool {
        self.distribution.as_ref().is_some_and(|d| d["loadBalance"] == Value::Bool(true)) && self.servers().len() > 1
    }

    /// Where it comes from, in a few words.
    fn origin(&self) -> Option<String> {
        let source = self.source.as_ref();
        let text = |key: &str| source.and_then(|s| s[key].as_str()).unwrap_or_default();
        Some(match text("type") {
            "git" => {
                let repository = text("repository");
                let address = repository.strip_prefix("https://").or(repository.strip_prefix("http://"));
                let short = address.map_or(repository, |a| a.strip_prefix("www.").unwrap_or(a));
                short.strip_suffix(".git").unwrap_or(short).into()
            }
            "image" => text("image").into(),
            "dockerfile" => "Dockerfile".into(),
            "upload" => "CLI upload".into(),
            _ => match self.compose.as_ref().and_then(|c| c["template"].as_str()).filter(|t| !t.is_empty()) {
                Some(template) => format!("Template · {template}"),
                None if self.r#type == "compose" => "Docker Compose".into(),
                None => return None,
            },
        })
    }
}

#[derive(FromRow)]
struct Variable {
    service_id: String,
    key: String,
    value: String,
}

/// The cards of an environment. Previews belong to their app: they are on its Previews tab.
pub async fn services(app: &App, environment_id: &str) -> Result<Vec<Value>> {
    #[derive(FromRow)]
    struct Server {
        id: String,
        name: String,
        status: String,
        is_local: bool,
    }
    #[derive(FromRow)]
    struct Domain {
        service_id: String,
        hostname: String,
        https: bool,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Deploy {
        id: String,
        #[serde(skip)]
        service_id: String,
        status: String,
        commit_message: Option<String>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    let db = &app.db;
    let services: Vec<Service> = sqlx::query_as(
        "select id, name, slug, type, icon, status, server_id, source, runtime, database, compose, distribution, balance, proxy, current_deployment_id
         from service where environment_id = $1 and preview_pr is null order by created_at",
    )
    .bind(environment_id)
    .fetch_all(db)
    .await?;
    if services.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<&str> = services.iter().map(|s| s.id.as_str()).collect();
    let own_servers: Vec<&str> = services.iter().map(|s| s.server_id.as_str()).collect();
    let (servers, domains, deploys, mut variables, shared) = tokio::try_join!(
        sqlx::query_as::<_, Server>("select id, name, status, is_local from server").fetch_all(db),
        // The main domain of each.
        sqlx::query_as::<_, Domain>(
            "select distinct on (service_id) service_id, hostname, https from domain where service_id = any($1) and coalesce(redirect_to, '') = ''
             order by service_id, is_primary desc, generated, created_at",
        )
        .bind(&ids)
        .fetch_all(db),
        sqlx::query_as::<_, Deploy>(
            "select distinct on (service_id) id, service_id, status, commit_message, created_at from deployment where service_id = any($1) order by service_id, created_at desc",
        )
        .bind(&ids)
        .fetch_all(db),
        // Literal values reference nothing: their ${{…}} is text.
        sqlx::query_as::<_, Variable>("select service_id, key, value from env_var where service_id = any($1) and not literal").bind(&ids).fetch_all(db),
        sqlx::query_as::<_, (String, String, String)>(
            "select case when v.environment_id is not null then 'environment' when v.project_id is not null then 'project' else 'org' end, v.key, v.value
             from environment e join project p on p.id = e.project_id
             join shared_var v on v.environment_id = e.id or v.project_id = p.id or v.organization_id = p.organization_id where e.id = $1",
        )
        .bind(environment_id)
        .fetch_all(db),
    )?;
    for v in &mut variables {
        v.value = app.cipher.decrypt(&v.value).unwrap_or_default();
    }
    let shared: HashMap<(String, String), String> = shared.into_iter().map(|(scope, key, value)| ((scope, key), app.cipher.decrypt(&value).unwrap_or_default())).collect();
    let mesh = Mesh::load(db).await?;
    let mut issues = issues::of_services(db, &ids).await?;
    let mut uses = uses(&services, &variables, &shared, &mesh);
    let name_of = |id: &str| servers.iter().find(|s| s.id == id).map_or("another server", |s| &s.name).to_owned();
    let mut spreads = spreads(db, &services, &mesh, &name_of).await?;
    let sizes = volumes::sizes(db, &own_servers).await?;
    let mut cards = Vec::new();
    for s in &services {
        let server = servers.iter().find(|v| v.id == s.server_id);
        let reachable = server.is_none_or(|v| v.is_local || !matches!(v.status.as_str(), "unreachable" | "error"));
        let domain = domains.iter().find(|d| d.service_id == s.id);
        let shape = volumes::Service { kind: &s.r#type, name: &s.name, slug: &s.slug, server_id: &s.server_id, runtime: &s.runtime, database: s.database.as_ref() };
        cards.push(json!({
            "id": s.id,
            "name": s.name,
            "type": s.r#type,
            "icon": s.icon,
            "status": shown_status(s.status.clone(), reachable),
            "engine": s.database.as_ref().map(|d| &d["engine"]),
            "source": s.origin(),
            "domain": domain.map(|d| &d.hostname),
            "domainHttps": domain.is_some_and(|d| d.https),
            "lastDeploy": deploys.iter().find(|d| d.service_id == s.id),
            "issues": issues.remove(&s.id).unwrap_or_default(),
            "serverId": s.server_id,
            "serverName": server.map(|v| v.name.as_str()).unwrap_or_default(),
            "alsoOn": s.servers()[1..].iter().map(|id| json!({ "id": id, "name": name_of(id) })).collect::<Vec<_>>(),
            "spread": spreads.remove(&s.id),
            "uses": uses.remove(s.id.as_str()).unwrap_or_default(),
            "volumes": volumes::of_service(&shape, &sizes),
        }));
    }
    Ok(cards)
}

#[derive(Serialize)]
struct Use {
    id: String,
    variables: BTreeSet<String>,
    /// Through a private name (host, port, connection URL) rather than a public one.
    private: bool,
    /// Private names it cannot reach from every server it runs on: they do not resolve.
    broken: bool,
}

/// What each service uses, from the references in its variables.
fn uses<'a>(services: &'a [Service], variables: &[Variable], shared: &HashMap<(String, String), String>, mesh: &Mesh) -> HashMap<&'a str, Vec<Use>> {
    let in_scope = |scope: &str, key: &str| {
        let scope = match scope {
            "shared" | "environment" => "environment",
            "project" => "project",
            _ => "org",
        };
        shared.get(&(scope.to_owned(), key.to_owned())).map(String::as_str)
    };
    let mut out: HashMap<&str, Vec<Use>> = HashMap::new();
    for v in variables {
        let Some(consumer) = services.iter().find(|s| s.id == v.service_id) else { continue };
        // The service's own variable, else the environment's shared one.
        let own = |key: &str| variables.iter().find(|x| x.service_id == consumer.id && x.key == key).map(|x| x.value.as_str()).or_else(|| in_scope("environment", key));
        for (name, key) in refs::services_in(&v.value, &own, &in_scope) {
            let Some(provider) = refs::referenced(services, &name).filter(|p| p.id != consumer.id) else { continue };
            let list = out.entry(&consumer.id).or_default();
            let i = list.iter().position(|u| u.id == provider.id).unwrap_or_else(|| {
                list.push(Use { id: provider.id.clone(), variables: BTreeSet::new(), private: false, broken: false });
                list.len() - 1
            });
            list[i].variables.insert(v.key.clone());
            if refs::is_private(&key) {
                list[i].private = true;
                list[i].broken |= !mesh.reaches(&consumer.servers(), &provider.server_id, &provider.servers());
            }
        }
    }
    out
}

/// How each app on more than one server reaches the others: its own server spreads visitors over them
/// (balance), Cloudflare sends each visitor to the nearest (closest), or they only run it (copies).
async fn spreads(db: &PgPool, services: &[Service], mesh: &Mesh, name_of: &impl Fn(&str) -> String) -> Result<HashMap<String, Value>> {
    let apps: Vec<&Service> = services.iter().filter(|s| s.r#type == "app" && s.servers().len() > 1).collect();
    if apps.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<&str> = apps.iter().map(|s| s.id.as_str()).collect();
    let deploys: Vec<&str> = apps.iter().filter_map(|s| s.current_deployment_id.as_deref()).collect();
    let (tunnels, deploys, addresses) = tokio::try_join!(
        // Closest server is on while its shared tunnel carries a domain.
        sqlx::query_as::<_, (String, String)>(
            "select service_id, status from cloudflare_tunnel t where service_id = any($1) and exists (select from domain d where d.tunnel_id = t.id)"
        )
        .bind(&ids)
        .fetch_all(db),
        sqlx::query_as::<_, (String, String, String, Option<Value>)>("select id, service_id, status, targets from deployment where id = any($1)").bind(&deploys).fetch_all(db),
        sqlx::query_as::<_, (String, String)>("select server_id, key from mesh_address where key like 'lb:%'").fetch_all(db),
    )?;
    let addresses: HashSet<(String, String)> = addresses.into_iter().collect();
    let mut out = HashMap::new();
    for s in apps {
        let others = &s.servers()[1..];
        let deploy = deploys.iter().find(|(id, ..)| Some(id) == s.current_deployment_id.as_ref());
        let target = |server: &str| {
            let targets = deploy.and_then(|(.., targets)| targets.as_ref()?.as_array());
            targets.into_iter().flatten().find(|t| t["serverId"] == server).and_then(|t| t["status"].as_str())
        };
        let tunnel = tunnels.iter().find(|(id, _)| *id == s.id);
        if tunnel.is_some() || !s.balances() {
            let copies: Vec<Value> = others
                .iter()
                .map(|id| {
                    let state = match target(id) {
                        Some("success") => "running",
                        Some("failed" | "skipped") => "failed",
                        _ => "pending",
                    };
                    json!({ "serverId": id, "serverName": name_of(id), "state": state, "share": null })
                })
                .collect();
            let mode = if tunnel.is_some() { "closest" } else { "copies" };
            out.insert(s.id.clone(), json!({ "mode": mode, "tunnelStatus": tunnel.map(|(_, status)| status), "mainShare": null, "copies": copies }));
            continue;
        }
        let replicas = s.runtime["replicas"].as_i64().filter(|n| *n != 0).unwrap_or(1);
        let proxy = s.proxy.as_ref();
        let main_first = proxy.is_some_and(|p| p["balancing"] == "main-first");
        let checks = s.balance.as_ref().unwrap_or(&Value::Null);
        // Main server first: the others wait while the main server's replicas answer.
        let standby = main_first && checks["main"]["ok"] != Value::Bool(false);
        // Pending or deploying only counts while the deploy runs.
        let runs = deploy.is_some_and(|(_, service, status, _)| *service == s.id && matches!(status.as_str(), "queued" | "building" | "deploying"));
        let traffic: Vec<std::result::Result<i64, &str>> = others
            .iter()
            .map(|id| {
                let deployed =
                    deploy.is_some_and(|(_, service, ..)| *service == s.id) && matches!((target(id), runs), (Some("success"), _) | (Some("pending" | "deploying"), true));
                let problem = |slot: i64| {
                    if !mesh.connected(&s.server_id, id) {
                        Some("network")
                    } else if !addresses.contains(&(id.clone(), format!("lb:{}:{id}:{slot}", s.id))) {
                        Some("address")
                    } else if !deployed {
                        Some("deploy")
                    } else if checks["copies"][format!("{id}:{slot}")]["ok"] == Value::Bool(false) {
                        Some("down")
                    } else {
                        None
                    }
                };
                let problems: Vec<Option<&str>> = (1..=replicas.clamp(1, 20)).map(problem).collect();
                match problems.iter().filter(|p| p.is_none()).count() {
                    0 => Err(["network", "address", "deploy", "down"].into_iter().find(|p| problems.contains(&Some(p))).unwrap_or("down")),
                    up => Ok(up as i64),
                }
            })
            .collect();
        let own = if standby || !main_first { replicas.max(1) } else { 0 };
        let weight = own + if standby { 0 } else { traffic.iter().filter_map(|t| t.ok()).sum() };
        let mut main = 100;
        let copies: Vec<Value> = others
            .iter()
            .zip(&traffic)
            .map(|(id, t)| {
                let (state, share) = match t {
                    Err(problem) => (*problem, None),
                    Ok(_) if standby => ("standby", None),
                    Ok(up) => ("traffic", Some(if weight > 0 { (*up as f64 / weight as f64 * 100.0).round() as i64 } else { 0 })),
                };
                main -= share.unwrap_or(0);
                json!({ "serverId": id, "serverName": name_of(id), "state": state, "share": share })
            })
            .collect();
        out.insert(s.id.clone(), json!({ "mode": "balance", "tunnelStatus": null, "mainShare": main.max(0), "copies": copies }));
    }
    Ok(out)
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Kept {
    kind: String,
    id: String,
    /// Docker's name, or a folder of the server.
    volume: String,
    service_name: String,
    service_type: String,
    engine: Option<String>,
    version: Option<String>,
    mount_path: Option<String>,
    /// Made by Serve: deleting the data deletes the volume.
    owned: bool,
    bytes: Option<i64>,
    server_id: String,
    server_name: String,
    #[serde(serialize_with = "iso")]
    created_at: DateTime<Utc>,
}

/// What the deleted services of an environment left behind, newest first.
pub async fn kept(db: &PgPool, environment_id: &str, organization_id: &str) -> Result<Value> {
    let rows: Vec<Kept> = sqlx::query_as(
        "select k.*, coalesce(v.name, '') as server_name, z.bytes from (
           select 'database' as kind, id, volume, name as service_name, 'database' as service_type, engine, version, data_mount_path as mount_path, owned, server_id, created_at
           from kept_database where environment_id = $1 and organization_id = $2
           union all
           select 'volume', id, volume, service_name, service_type, null, null, mount_path, owned, server_id, created_at from kept_volume where environment_id = $1 and organization_id = $2
         ) k left join server v on v.id = k.server_id left join volume_size z on z.server_id = k.server_id and z.name = k.volume and k.volume not like '/%'
         order by k.created_at desc",
    )
    .bind(environment_id)
    .bind(organization_id)
    .fetch_all(db)
    .await?;
    Ok(json!(rows))
}
