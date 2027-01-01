//! Bringing the servers of the private network in line with the database.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{LazyLock, Mutex as StdMutex},
    time::{Duration, Instant},
};

use anyhow::bail;
use bollard::{
    models::{ContainerCreateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum},
    query_parameters as query,
};
use futures_util::future::join_all;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use tokio::{sync::Mutex, time::timeout};

use super::uses::Written;
use super::{
    Mesh,
    plan::{self, Address, Server, Service, allocate, changes, config, names_host, needed, sticky},
};
use crate::{
    App,
    common::ids::new_id,
    dashboard,
    deploy::{Run, args, container::aliases},
    docker::{self, label, networks},
    machine::Machine,
    variables::{
        refs::{self, Named},
        vars::{Source, compose_alias},
    },
};

const FILES: [(&str, &str); 5] = [
    ("agent.sh", include_str!("../../data/mesh/agent.sh")),
    ("wg.jq", include_str!("../../data/mesh/wg.jq")),
    ("rules.jq", include_str!("../../data/mesh/rules.jq")),
    ("links.jq", include_str!("../../data/mesh/links.jq")),
    ("Dockerfile", include_str!("../../data/mesh/Dockerfile")),
];
const AGENT: &str = "serve-mesh";

static VERSION: LazyLock<String> = LazyLock::new(|| {
    let mut all = Sha256::new();
    FILES.iter().for_each(|(_, text)| all.update(text));
    hex::encode(all.finalize())[..12].to_owned()
});

/// The version of Serve's part on the servers, and the image that it is made from.
pub fn agent_version() -> (&'static str, &'static str) {
    let from = FILES[4].1.lines().find_map(|l| l.strip_prefix("FROM ")).unwrap_or_default();
    (&VERSION, from.trim())
}

fn agent_image() -> String {
    format!("{AGENT}:{}", *VERSION)
}

#[derive(Debug, Clone, FromRow)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub hostname: Option<String>,
    pub r#type: String,
    pub environment_id: String,
    pub project_id: String,
    pub server_id: String,
    pub current_deployment_id: Option<String>,
    pub distribution: Option<Value>,
    pub runtime: Value,
    pub database: Option<Value>,
    pub compose: Option<Value>,
    pub mesh_uses: Option<Value>,
    pub mesh_uses_pending: Option<Value>,
}

pub const ROWS: &str = "select id, name, slug, hostname, type, environment_id, project_id, server_id, current_deployment_id, distribution, runtime, database, compose, mesh_uses, mesh_uses_pending from service";

impl Named for Row {
    fn name(&self) -> &str {
        &self.name
    }
    fn slug(&self) -> &str {
        &self.slug
    }
}

impl Row {
    pub fn servers(&self) -> Vec<String> {
        dashboard::service_servers(&self.server_id, self.distribution.as_ref().filter(|_| self.r#type == "app"))
    }

    /// The service, and the pooler and read replicas of a database.
    fn planned(&self) -> Vec<Service> {
        let stack = self.compose.as_ref().filter(|c| self.r#type == "compose" && c.is_object());
        let content = stack.and_then(|c| c["content"].as_str()).unwrap_or_default();
        let extra: Vec<String> = self.servers().into_iter().skip(1).collect();
        let main = Service {
            id: self.id.clone(),
            environment_id: self.environment_id.clone(),
            server_id: self.server_id.clone(),
            kind: self.r#type.clone(),
            aliases: aliases(&self.slug, self.hostname.as_deref()),
            parts: match stack {
                // An isolated stack is not on the environment's network.
                Some(c) if c["isolated"] != true => crate::compose::service_names(content).into_iter().map(|n| (n.clone(), compose_alias(&self.slug, &n))).collect(),
                _ => Vec::new(),
            },
            subnet: stack.and_then(|c| c["subnet"].as_str()).map(str::to_owned),
            deployment_id: self.current_deployment_id.clone(),
            replicas: if self.r#type == "app" { refs::replicas_per_server(&self.runtime) } else { 1 },
            balance: self.r#type == "app" && !extra.is_empty() && self.distribution.as_ref().is_some_and(|d| d["loadBalance"] == true),
            extra_server_ids: extra,
            container_kind: (self.r#type == "database").then(|| "database".into()),
            ..Service::default()
        };
        let Some(cfg) = self.database.as_ref().filter(|_| self.r#type == "database") else { return vec![main] };
        let source =
            Source { name: &self.name, slug: &self.slug, hostname: self.hostname.as_deref(), kind: &self.r#type, runtime: &self.runtime, database: Some(cfg), compose: None };
        let host = source.private_host();
        let part = |suffix: String, server: String, kind: String, aliases| Service {
            id: format!("{}~{suffix}", self.id),
            server_id: server,
            aliases,
            container_kind: Some(kind),
            of: Some(self.id.clone()),
            ..main.clone()
        };
        let mut out = vec![main.clone()];
        if cfg["engine"] == "postgres" && cfg["pooler"]["enabled"] == true {
            out.push(part("pooler".into(), self.server_id.clone(), "pooler".into(), aliases(&format!("{}-pooler", self.slug), Some(&format!("{host}-pooler")))));
        }
        let at = |id: &str| cfg["replica"]["instances"].as_array().into_iter().flatten().find(|r| r["id"] == id).and_then(|r| r["serverId"].as_str()).map(str::to_owned);
        for id in source.replicas() {
            // Each answers to its own name and to the one all of them share.
            let names = aliases(&format!("{host}-replica-{id}"), Some(&format!("{host}-replica")));
            out.push(part(format!("replica-{id}"), at(id).filter(|s| !s.is_empty()).unwrap_or_else(|| self.server_id.clone()), format!("replica-{id}"), names));
        }
        out
    }

    /// Every private name it has.
    fn names(&self) -> Vec<String> {
        self.planned().iter().flat_map(Service::keys).flat_map(|(.., names)| names).collect()
    }
}

/// The services each one uses: through references, or by a private name in its variables or compose file.
async fn uses(app: &App, rows: &[Row]) -> sqlx::Result<HashMap<String, BTreeSet<String>>> {
    let written = Written::load(app, rows).await?;
    let mut environments: HashMap<&str, Vec<Row>> = HashMap::new();
    for r in rows {
        environments.entry(&r.environment_id).or_default().push(r.clone());
    }
    let mut out = HashMap::new();
    for list in environments.into_values() {
        let names: Vec<(&str, Vec<String>)> = list.iter().map(|r| (r.id.as_str(), r.names())).collect();
        for r in &list {
            let content = r.compose.as_ref().and_then(|c| c["content"].as_str()).unwrap_or_default();
            let mut used: BTreeSet<String> = written.references(&list, r).into_iter().map(|f| f.to.id.clone()).collect();
            for (id, names) in names.iter().filter(|(id, _)| *id != r.id) {
                if written.values_of(&r.id).chain([content]).any(|t| names_host(t, names)) {
                    used.insert((*id).to_owned());
                }
            }
            out.insert(r.id.clone(), used);
        }
    }
    Ok(out)
}

/// What the running containers of each service may use, saved when it changes.
async fn settled(app: &App, rows: &[Row]) -> sqlx::Result<HashMap<String, BTreeSet<String>>> {
    let mut servers: HashMap<&str, BTreeSet<String>> = HashMap::new();
    for r in rows {
        for s in r.planned() {
            servers.entry(&r.environment_id).or_default().extend(std::iter::once(s.server_id).chain(s.extra_server_ids));
        }
    }
    // An environment on one server needs no links.
    let spread: Vec<Row> = rows.iter().filter(|r| servers[r.environment_id.as_str()].len() > 1).cloned().collect();
    if spread.is_empty() {
        return Ok(HashMap::new());
    }
    let now = uses(app, &spread).await?;
    let ids: Vec<&String> = spread.iter().filter_map(|r| r.current_deployment_id.as_ref()).collect();
    // On a server where the deploy failed the old containers still run.
    let partial: Vec<String> = sqlx::query_scalar(
        "select id from deployment where id = any($1) and exists (select 1 from jsonb_array_elements(case when jsonb_typeof(targets) = 'array' then targets else '[]' end) t where t->>'status' <> 'success')",
    )
    .bind(ids)
    .fetch_all(&app.db)
    .await?;
    let mut out = HashMap::new();
    for r in &spread {
        let current = r.current_deployment_id.as_deref();
        let pending = r.mesh_uses_pending.as_ref().filter(|_| current.is_none_or(|c| !partial.iter().any(|p| p == c)));
        let stored = r.mesh_uses.as_ref().filter(|v| v.is_object());
        let next = sticky(stored, pending, &now[&r.id], current);
        if stored != Some(&next) {
            sqlx::query("update service set mesh_uses = $2 where id = $1").bind(&r.id).bind(&next).execute(&app.db).await?;
        }
        out.insert(r.id.clone(), next["ids"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(str::to_owned)).collect());
    }
    Ok(out)
}

#[derive(Clone, FromRow)]
struct Member {
    id: String,
    mesh: Value,
    mesh_index: i32,
    tailscale: Option<Value>,
}

/// Everything a run works with.
pub struct State {
    members: Vec<Member>,
    pub servers: Vec<Server>,
    pub services: Vec<Service>,
    pub addresses: Vec<Address>,
}

const ADDRESSES: &str = "select id, server_id, key, ip from mesh_address";

/// None when no server joined.
pub async fn load(app: &App) -> sqlx::Result<Option<State>> {
    let db = &app.db;
    let members: Vec<Member> =
        sqlx::query_as("select id, mesh, mesh_index, tailscale from server where mesh_index is not null and coalesce((mesh->>'enabled')::boolean, false)").fetch_all(db).await?;
    if members.is_empty() {
        return Ok(None);
    }
    let (rows, addresses, links) = tokio::try_join!(
        sqlx::query_as::<_, Row>(ROWS).fetch_all(db),
        sqlx::query_as::<_, Address>(ADDRESSES).fetch_all(db),
        sqlx::query_as::<_, (String, String)>("select server_id, network_id from private_network_member order by network_id").fetch_all(db),
    )?;
    let filled = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let servers = members
        .iter()
        .map(|m| Server {
            id: m.id.clone(),
            index: m.mesh_index,
            endpoint: filled(&m.mesh["endpoint"]),
            port: m.mesh["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(51820),
            public_key: filled(&m.mesh["publicKey"]).unwrap_or_default(),
            networks: links.iter().filter(|(s, _)| *s == m.id).map(|(_, n)| n.clone()).collect(),
            tailnet: m.tailscale.as_ref().and_then(|t| filled(&t["tailnetId"]).and_then(|_| filled(&t["address"]))),
        })
        .collect();
    let current: Vec<&String> = rows.iter().filter_map(|r| r.current_deployment_id.as_ref()).collect();
    let targets: HashMap<String, Value> =
        sqlx::query_as("select id, targets from deployment where id = any($1) and jsonb_typeof(targets) = 'array'").bind(current).fetch_all(db).await?.into_iter().collect();
    let uses = settled(app, &rows).await?;
    let mut services = Vec::new();
    for r in &rows {
        for mut s in r.planned() {
            // One that is alone on its server uses nobody elsewhere.
            let mut own = uses.get(&r.id).cloned().unwrap_or_default();
            if s.container_kind.as_deref().is_some_and(|k| k.starts_with("replica-")) {
                // A replica reads from its database.
                own.insert(r.id.clone());
            }
            s.uses = Some(own);
            if s.balance {
                let list = r.current_deployment_id.as_ref().and_then(|d| targets.get(d)).and_then(Value::as_array);
                s.switched = list
                    .into_iter()
                    .flatten()
                    .filter(|t| t["status"] == "success")
                    .filter_map(|t| t["serverId"].as_str())
                    .filter(|id| *id != s.server_id)
                    .map(str::to_owned)
                    .collect();
            }
            services.push(s);
        }
    }
    Ok(Some(State { members, servers, services, addresses }))
}

/// Follows moved services, forgets what is gone, and hands out what the network now needs. True: no address
/// was left for some.
async fn hand_out(db: &PgPool, state: &mut State) -> sqlx::Result<(Vec<plan::Need>, bool)> {
    let (gone, moved) = changes(&state.addresses, &state.services);
    let gone: Vec<String> = gone.into_iter().map(|a| a.id.clone()).collect();
    let moved: Vec<(String, String)> = moved.into_iter().map(|(a, to)| (a.id.clone(), to)).collect();
    if !gone.is_empty() {
        sqlx::query("delete from mesh_address where id = any($1)").bind(&gone).execute(db).await?;
    }
    for (id, to) in &moved {
        sqlx::query("update mesh_address set server_id = $2 where id = $1").bind(id).bind(to).execute(db).await?;
    }
    state.addresses.retain(|a| !gone.contains(&a.id));
    for a in &mut state.addresses {
        if let Some((_, to)) = moved.iter().find(|(id, _)| *id == a.id) {
            a.server_id.clone_from(to);
        }
    }
    let needs = needed(&state.servers, &state.services);
    let mut have: HashSet<(String, String)> = state.addresses.iter().map(|a| (a.server_id.clone(), a.key.clone())).collect();
    let mut taken: HashSet<String> = state.addresses.iter().map(|a| a.ip.clone()).collect();
    let mut full = false;
    for n in &needs {
        if !have.insert((n.server_id.clone(), n.key.clone())) {
            continue;
        }
        let index = state.servers.iter().find(|s| s.id == n.server_id).map_or(0, |s| s.index);
        let Some(ip) = allocate(index, n.key.starts_with("env:"), &taken) else {
            full = true;
            continue;
        };
        let made: Option<Address> = sqlx::query_as(
            "insert into mesh_address (id, server_id, key, service_id, environment_id, ip) values ($1, $2, $3, $4, $5, $6) on conflict do nothing returning id, server_id, key, ip",
        )
        .bind(new_id())
        .bind(&n.server_id)
        .bind(&n.key)
        .bind(&n.service_id)
        .bind(&n.environment_id)
        .bind(&ip)
        .fetch_optional(db)
        .await?;
        if let Some(a) = made {
            taken.insert(a.ip.clone());
            state.addresses.push(a);
        }
    }
    Ok((needs, full))
}

/* The agent */

async fn build_agent(m: &Machine) -> anyhow::Result<()> {
    let files: Vec<(&str, Vec<u8>, u32)> = FILES.iter().map(|(name, text)| (*name, text.as_bytes().to_vec(), 0o755)).collect();
    docker::build(&m.docker, &agent_image(), "mesh", &files).await.map_err(|e| anyhow::anyhow!("Could not build the private network agent: {e:#}"))?;
    crate::deploy::image::prune_tags(&m.docker, AGENT, &[agent_image()]).await
}

/// True when it was started now.
async fn ensure_agent(m: &Machine) -> anyhow::Result<bool> {
    let (d, image) = (&m.docker, agent_image());
    if !docker::image_exists(d, &image).await? {
        build_agent(m).await?;
    }
    if let Some(info) = docker::found(d.inspect_container(AGENT, None).await)? {
        let runs = info.state.and_then(|s| s.running) == Some(true);
        if runs && info.config.and_then(|c| c.image).as_ref() == Some(&image) {
            return Ok(false);
        }
        docker::remove_now(d, AGENT).await?;
    }
    let body = ContainerCreateBody {
        image: Some(image.clone()),
        cmd: Some(args(["run"])),
        labels: Some(HashMap::from([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), "mesh".to_owned())])),
        env: Some(vec![format!("SERVE_MESH_IMAGE={image}")]),
        host_config: Some(HostConfig {
            init: Some(true),
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ALWAYS), maximum_retry_count: None }),
            binds: Some(vec![format!("{}:/etc/serve-mesh", m.path("mesh")), "/var/run/docker.sock:/var/run/docker.sock".into()]),
            log_config: Some(docker::log_config("5m", "2")),
            ..on_the_host()
        }),
        ..ContainerCreateBody::default()
    };
    d.create_container(Some(query::CreateContainerOptionsBuilder::default().name(AGENT).build()), body).await?;
    d.start_container(AGENT, None).await?;
    Ok(true)
}

/// It makes an interface and firewall rules of the server.
fn on_the_host() -> HostConfig {
    HostConfig { network_mode: Some("host".into()), privileged: Some(true), ..HostConfig::default() }
}

/// The agent looks at its settings and the containers now, not within 3 seconds.
async fn kick(m: &Machine) {
    let options = query::KillContainerOptionsBuilder::default().signal("SIGUSR1").build();
    let _ = m.docker.kill_container(AGENT, Some(options)).await;
}

async fn push(m: &Machine, config: &Value) -> anyhow::Result<()> {
    m.write(&m.path("mesh/config.json"), format!("{config:#}\n"), Some(0o600)).await?;
    if !ensure_agent(m).await? {
        kick(m).await;
    }
    Ok(())
}

/// Removes the agent, its interface and its firewall rules from a server.
pub async fn tear_down(m: &Machine) -> anyhow::Result<()> {
    docker::remove_now(&m.docker, AGENT).await?;
    let filters = HashMap::from([("reference", vec![format!("{AGENT}:*")])]);
    let images = m.docker.list_images(Some(query::ListImagesOptionsBuilder::default().filters(&filters).build())).await?;
    if let Some(image) = images.iter().flat_map(|i| &i.repo_tags).next() {
        let body = ContainerCreateBody {
            image: Some(image.clone()),
            cmd: Some(args(["down"])),
            host_config: Some(HostConfig { binds: Some(vec!["/var/run/docker.sock:/var/run/docker.sock".into()]), ..on_the_host() }),
            ..ContainerCreateBody::default()
        };
        let (code, said) = docker::run_once(&m.docker, body, |_| {}).await?;
        if code != 0 {
            bail!("The network was not taken down: {}", said.trim());
        }
        crate::deploy::image::prune_tags(&m.docker, AGENT, &[]).await?;
    }
    m.remove(&m.path("mesh")).await
}

/// Changes parts of a server's `mesh`.
async fn note(db: &PgPool, id: &str, patch: Value) -> sqlx::Result<()> {
    sqlx::query("update server set mesh = mesh || $2 where id = $1 and mesh is not null").bind(id).bind(patch).execute(db).await.map(drop)
}

/* Syncing */

/// Which servers a sync writes to.
#[derive(Default)]
pub struct Scope {
    /// None: all of them. A deploy only needs its environment's, so one that is offline elsewhere does not slow it.
    pub servers: Option<BTreeSet<String>>,
    /// These look for new containers at once.
    pub kick: Vec<String>,
}

/// A server that does not answer soon is skipped, so it does not hold up the rest.
async fn reach(app: &App, id: &str) -> anyhow::Result<std::sync::Arc<Machine>> {
    let m = app.machine(id).await?;
    match timeout(Duration::from_secs(10), m.docker.ping()).await {
        Ok(Ok(_)) => Ok(m),
        Ok(Err(e)) => bail!("Could not reach {}: {}", m.row.name, docker::reason(&e)),
        Err(_) => bail!("Could not reach {0}: {0} did not answer.", m.row.name),
    }
}

/// Hands out addresses, writes each agent's settings where they changed, and takes the network off servers that
/// left it. One at a time.
// ponytail: calls made while one runs each run after it; share one run when many deploys at once make that slow.
pub async fn sync(app: &App, scope: Scope) -> anyhow::Result<()> {
    static ONE: Mutex<()> = Mutex::const_new(());
    let _one = ONE.lock().await;
    if scope.servers.is_none() {
        leave(app).await?;
    }
    let Some(mut state) = load(app).await? else { return Ok(()) };
    let (needs, full) = hand_out(&app.db, &mut state).await?;
    let state = &state;
    let each = state.members.iter().filter(|m| scope.servers.as_ref().is_none_or(|s| s.contains(&m.id) || scope.kick.contains(&m.id))).map(async |member| {
        let own = state.servers.iter().find(|s| s.id == member.id).expect("each member is a server");
        let key = app.cipher.decrypt(member.mesh["privateKey"].as_str().unwrap_or_default()).unwrap_or_default();
        let config = config(own, &key, &state.servers, &state.services, &state.addresses, &needs);
        let mut current = member.mesh["configHash"] == config.hash && member.mesh["agent"] == *VERSION && member.mesh["state"] == "ready";
        if current && scope.servers.is_none() && is_time(&member.id) {
            current = agent_runs(app, &member.id).await;
        }
        let kicked = scope.kick.contains(&member.id);
        if current && !kicked {
            return Ok::<(), sqlx::Error>(());
        }
        let done = async {
            let m = reach(app, &member.id).await?;
            if current {
                kick(&m).await;
                return Ok(());
            }
            push(&m, &config.file).await?;
            let message = full.then_some("No free private addresses are left; some services are not reachable from other servers.");
            let now = crate::instance::now_iso();
            Ok(note(&app.db, &member.id, json!({ "configHash": config.hash, "agent": *VERSION, "state": "ready", "message": message, "syncedAt": now })).await?)
        };
        let done: anyhow::Result<()> = done.await;
        if let Err(e) = done {
            let why: String = format!("{e:#}").chars().take(500).collect();
            note(&app.db, &member.id, json!({ "state": "error", "message": why, "configHash": null })).await?;
        }
        Ok::<(), sqlx::Error>(())
    });
    for done in join_all(each).await {
        done?;
    }
    Ok(())
}

/// Whether an agent was not looked at for two minutes.
fn is_time(id: &str) -> bool {
    static LOOKED: LazyLock<StdMutex<HashMap<String, Instant>>> = LazyLock::new(StdMutex::default);
    let mut all = LOOKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let late = all.get(id).is_none_or(|t| t.elapsed() > Duration::from_secs(120));
    if late {
        all.insert(id.to_owned(), Instant::now());
    }
    late
}

/// Whether the agent of a server is there. A server that does not answer counts as fine: it is no news here.
async fn agent_runs(app: &App, id: &str) -> bool {
    let Ok(m) = app.machine(id).await else { return true };
    match timeout(Duration::from_secs(10), m.docker.inspect_container(AGENT, None)).await {
        Ok(Ok(info)) => info.state.and_then(|s| s.running) == Some(true) && info.config.and_then(|c| c.image) == Some(agent_image()),
        Ok(Err(e)) => docker::status(&e) != Some(404),
        Err(_) => true,
    }
}

/// Takes the network off servers that were turned off, also ones that were offline then.
async fn leave(app: &App) -> anyhow::Result<()> {
    let leaving: Vec<String> =
        sqlx::query_scalar("select id from server where mesh is not null and not coalesce((mesh->>'enabled')::boolean, false) and coalesce(mesh->>'state', '') <> 'off'")
            .fetch_all(&app.db)
            .await?;
    for id in leaving {
        let gone = async { tear_down(&*reach(app, &id).await?).await };
        if let Err(e) = gone.await {
            note(&app.db, &id, json!({ "message": format!("Could not remove the private network: {e:#}") })).await?;
            continue;
        }
        let mut tx = app.db.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(hashtext('serve-mesh'))").execute(&mut *tx).await?;
        // It may have joined again meanwhile.
        let off = json!({ "state": "off", "message": null, "configHash": null, "agent": null, "syncedAt": crate::instance::now_iso() });
        let done = sqlx::query("update server set mesh_index = null, mesh = mesh || $2 where id = $1 and mesh is not null and not coalesce((mesh->>'enabled')::boolean, false)")
            .bind(&id)
            .bind(off)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() > 0 {
            // Its slot goes; the services keep their addresses.
            sqlx::query("delete from mesh_address where server_id = $1 and key like 'env:%'").bind(&id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

/* Around a deploy */

/// Before containers start on a server: the names of services on other servers have to work there. A network
/// that has a problem is only a warning.
pub async fn before_start(run: &Run, s: &dashboard::Service, server_id: &str, deployment_id: Option<&str>) {
    if let Err(e) = run.cancel.or(prepare(run, s, server_id, deployment_id)).await
        && !run.cancel.is_cancelled()
    {
        run.log.line(format!("Warning: private network: {e:#}"));
    }
}

async fn is_member(app: &App, id: &str) -> anyhow::Result<bool> {
    Ok(Mesh::load(&app.db).await?.is_member(id))
}

async fn prepare(run: &Run, s: &dashboard::Service, server_id: &str, deployment_id: Option<&str>) -> anyhow::Result<()> {
    let app = &run.app;
    let mesh = Mesh::load(&app.db).await?;
    if !mesh.is_member(server_id) {
        return Ok(());
    }
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{ROWS} where environment_id = $1"))).bind(&s.environment_id).fetch_all(&app.db).await?;
    if let Some(id) = deployment_id {
        // What these containers use; it counts once they are live.
        let ids: Vec<String> = uses(app, &rows).await?.remove(&s.id).unwrap_or_default().into_iter().collect();
        sqlx::query("update service set mesh_uses_pending = $2 where id = $1").bind(&s.id).bind(json!({ "deploymentId": id, "ids": ids })).execute(&app.db).await?;
    }
    let mut servers: BTreeSet<String> = rows.iter().flat_map(Row::planned).flat_map(|p| std::iter::once(p.server_id).chain(p.extra_server_ids)).collect();
    servers.insert(server_id.to_owned());
    servers.retain(|id| mesh.is_member(id));
    sync(app, Scope { servers: Some(servers), kick: vec![server_id.to_owned()] }).await?;
    let Some(state) = load(app).await? else { return Ok(()) };
    let Some(own) = state.servers.iter().find(|x| x.id == server_id) else { return Ok(()) };
    let needs = needed(&state.servers, &state.services);
    let network = networks::name_of(&s.environment_id);
    let wanted: Vec<plan::Import> = config(own, "", &state.servers, &state.services, &state.addresses, &needs).imports.into_iter().filter(|i| i.network == network).collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = wanted.iter().flat_map(|i| &i.aliases).map(String::as_str).collect();
    if !names.is_empty() {
        run.log.line(format!("Private network: {} on other servers", names.join(", ")));
    }
    let m = app.machine(server_id).await?;
    let until = Instant::now() + Duration::from_secs(20);
    let filters = HashMap::from([("label", vec![format!("{}=mesh-link", label::KIND)])]);
    loop {
        let running = m.docker.list_containers(Some(query::ListContainersOptionsBuilder::default().filters(&filters).build())).await?;
        let there: HashSet<&str> = running.iter().filter_map(|c| c.names.as_ref()?.first()).map(|n| n.trim_start_matches('/')).collect();
        if wanted.iter().all(|w| there.contains(w.name.as_str())) {
            return Ok(());
        }
        if Instant::now() > until {
            run.log.line("Warning: private network: names on other servers are not ready yet; they start working within a few seconds.");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
}

/// After new containers run on a server: its private addresses lead to them at once.
pub async fn after_start(run: &Run, server_id: &str) {
    let done = async {
        if is_member(&run.app, server_id).await? {
            sync(&run.app, Scope { servers: Some(BTreeSet::from([server_id.to_owned()])), kick: vec![server_id.to_owned()] }).await?;
        }
        anyhow::Ok(())
    };
    if let Err(e) = done.await {
        run.log.line(format!("Warning: private network: {e:#}"));
    }
}

/// What the agent of a server last reported; None when it did not yet.
pub async fn status(m: &Machine) -> Option<Map<String, Value>> {
    let text = timeout(Duration::from_secs(6), m.read_text(&m.path("mesh/status.json"))).await.ok()?.ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_is_the_one_node_had() {
        assert_eq!(*VERSION, "66fb8f598391");
    }
}
