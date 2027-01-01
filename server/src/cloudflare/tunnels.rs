//! Cloudflare tunnels. A container on a server keeps a connection to Cloudflare, which sends the visitors of the
//! tunnel's names through it to the server's proxy. No public address or open port is needed.

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use bollard::{
    models::{ContainerCreateBody, ContainerInspectResponse, HostConfig},
    query_parameters::{CreateContainerOptionsBuilder, ListContainersOptionsBuilder, RenameContainerOptionsBuilder, RestartContainerOptionsBuilder},
};
use chrono::{TimeDelta, Utc};
use rand::RngCore;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::FromRow;
use tokio::{sync::Mutex, time::timeout};

use super::account_number;
use crate::{
    App,
    common::{ids::new_id, settings},
    dashboard::service_servers,
    databases::engines::engine,
    docker::{self, label},
    domains::dns::{Client, MARK},
    instance,
    machine::{LOCAL, Machine},
    proxy,
    worker::queue::{self as jobs, Job},
};

const INSTANCE: &str = "serve.instance";
const TUNNEL: &str = "serve.tunnel";
/// Where an app's shared tunnel leads on every server it has a connector on: they all name the proxy so.
const SHARED_ORIGIN: &str = "http://serve-proxy:80";
/// How long Cloudflare may still send a name to the tunnel it left.
pub const SETTLE: TimeDelta = TimeDelta::minutes(5);

pub fn image() -> String {
    std::env::var("SERVE_TUNNEL_IMAGE").unwrap_or_else(|_| "cloudflare/cloudflared:latest".into())
}

#[derive(Debug, Clone, FromRow)]
pub struct Tunnel {
    pub id: String,
    pub organization_id: String,
    pub cloudflare_account_id: String,
    pub server_id: String,
    pub cf_tunnel_id: String,
    pub name: String,
    token: String,
    pub status: String,
    pub status_message: Option<String>,
    /// An app's shared tunnel: it has a connector on every server the app runs on, and Cloudflare sends each
    /// visitor to the nearest.
    pub service_id: Option<String>,
    pub restore: Option<Value>,
}

const ROW: &str = "select id, organization_id, cloudflare_account_id, server_id, cf_tunnel_id, name, token, status, status_message, service_id, restore from cloudflare_tunnel";

fn select(rest: &str) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!("{ROW} {rest}"))
}

impl Tunnel {
    pub async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(select("where id = $1")).bind(id).fetch_optional(&app.db).await
    }

    pub fn container(&self) -> String {
        format!("serve-tunnel-{}", self.id)
    }

    /// Its Cloudflare account: the client and Cloudflare's id of it.
    async fn account(&self, app: &App) -> anyhow::Result<(Client, String)> {
        let client = Client::of_account(app, &self.cloudflare_account_id).await?;
        let number = account_number(app, &client, &self.cloudflare_account_id).await?;
        Ok((client, number))
    }

    /// What Cloudflare knows of it.
    async fn seen(&self, app: &App) -> anyhow::Result<Value> {
        let (client, number) = self.account(app).await?;
        client.ask(Method::GET, &format!("/accounts/{number}/cfd_tunnel/{}", self.cf_tunnel_id), None).await
    }

    async fn note(&self, app: &App, status: &str, message: Option<&str>) -> sqlx::Result<()> {
        let message: Option<String> = message.map(|m| m.chars().take(300).collect());
        sqlx::query("update cloudflare_tunnel set status = $2, status_message = $3, updated_at = now() where id = $1")
            .bind(&self.id)
            .bind(status)
            .bind(message)
            .execute(&app.db)
            .await?;
        Ok(())
    }
}

fn explained(e: anyhow::Error) -> anyhow::Error {
    let text = format!("{e:#}").to_lowercase();
    if ["authentication", "not authorized", "permission", "10000", "code: 9109"].iter().any(|w| text.contains(w)) {
        return anyhow!("Cloudflare refused the request. The API token needs Account · Cloudflare Tunnel · Edit (and Zone · DNS · Edit).");
    }
    e
}

/// This instance's id. Its connectors carry it, so the cleanup leaves those of another instance alone.
async fn instance_id(app: &App) -> sqlx::Result<String> {
    if let Some(id) = settings::text(&app.db, "instanceId").await? {
        return Ok(id);
    }
    let id = new_id();
    settings::save(&app.db, "instanceId", Some(&json!(id))).await?;
    Ok(id)
}

/* Connectors */

/// The network connectors are in with the proxy. True when it was made now.
async fn network(m: &Machine) -> anyhow::Result<(String, bool)> {
    let Some(created) = proxy::ensure_tunnel_network(m).await else { bail!("The tunnel network could not be created on this server.") };
    let name = format!("{}-tunnel", m.network());
    proxy::connect(m, &name).await?;
    Ok((name, created))
}

async fn body(app: &App, t: &Tunnel, network: &str) -> anyhow::Result<ContainerCreateBody> {
    let token = app.cipher.decrypt(&t.token).context("The tunnel's token cannot be read: the encryption key is another one.")?;
    let labels = [(label::MANAGED, "true".to_owned()), (label::KIND, "tunnel".into()), (TUNNEL, t.id.clone()), (INSTANCE, instance_id(app).await?)];
    Ok(ContainerCreateBody {
        image: Some(image()),
        env: Some(vec![format!("TUNNEL_TOKEN={token}")]),
        cmd: Some(["tunnel", "--no-autoupdate", "--metrics", "127.0.0.1:2000", "run"].map(str::to_owned).into()),
        labels: Some(labels.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()),
        host_config: Some(HostConfig {
            restart_policy: Some(docker::keep_running()),
            network_mode: Some(network.into()),
            log_config: Some(docker::log_config("10m", "3")),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    })
}

fn runs(info: &ContainerInspectResponse) -> bool {
    info.state.as_ref().and_then(|s| s.running) == Some(true)
}

/// Starts or mends the connector of a tunnel on a server.
pub async fn connect(app: &App, t: &Tunnel, server_id: &str) -> anyhow::Result<()> {
    let m = app.machine(server_id).await?;
    let name = t.container();
    let (network, created) = network(&m).await?;
    let find = async || docker::found(m.docker.inspect_container(&name, None).await);
    let mut info = find().await?;
    let elsewhere = info.as_ref().is_some_and(|i| i.host_config.as_ref().and_then(|h| h.network_mode.as_ref()) != Some(&network));
    if elsewhere {
        docker::remove_now(&m.docker, &name).await?;
        info = None;
    }
    if (created || elsewhere)
        && let Err(e) = proxy::sync_server(app, server_id).await
    {
        // The proxy then does not believe the tunnel's visitors yet; it does after its next full round.
        tracing::warn!("The proxy of {server_id} for its tunnel: {e:#}");
    }
    let make = async || {
        docker::need_image(&m.docker, &image()).await?;
        let options = CreateContainerOptionsBuilder::default().name(&name).build();
        // Another process may make it at this moment.
        docker::done(m.docker.create_container(Some(options), body(app, t, &network).await?).await, &[409])?;
        anyhow::Ok(())
    };
    if info.is_none() {
        make().await?;
        info = find().await?;
    }
    if info.as_ref().is_some_and(runs) {
        return Ok(());
    }
    if docker::done(m.docker.start_container(&name, None).await, &[304]).is_err() {
        // Its network may be gone: once more from the start.
        docker::remove_now(&m.docker, &name).await?;
        make().await?;
        docker::done(m.docker.start_container(&name, None).await, &[304])?;
    }
    Ok(())
}

/// The servers a tunnel has a connector on. For an app's shared one: its main server always, since that shows
/// the pages of a stopped app too, and each other one while the app runs there. Cloudflare sends a visitor to
/// the nearest connector even when the app there is down.
pub async fn servers(app: &App, t: &Tunnel) -> anyhow::Result<Vec<String>> {
    let Some(service) = &t.service_id else { return Ok(vec![t.server_id.clone()]) };
    let row: Option<(String, Option<Value>)> = sqlx::query_as("select server_id, distribution from service where id = $1").bind(service).fetch_optional(&app.db).await?;
    let Some((own, distribution)) = row else { return Ok(Vec::new()) };
    let all = service_servers(&own, distribution.as_ref());
    let answers = futures_util::future::join_all(all[1..].iter().map(|id| proxy::has_targets(app, service, id)).collect::<Vec<_>>()).await;
    // One that cannot be asked keeps its connector.
    let kept = all[1..].iter().zip(answers).filter(|(_, a)| a.as_ref().is_ok_and(|n| *n) || a.is_err()).map(|(id, _)| id.clone());
    Ok(std::iter::once(own).chain(kept).collect())
}

/// Keeps a tunnel's connectors running where they belong, and removes them where not.
pub async fn connect_all(app: &App, t: &Tunnel) -> anyhow::Result<()> {
    if t.service_id.is_none() {
        return connect(app, t, &t.server_id).await;
    }
    let ids = servers(app, t).await?;
    let done = futures_util::future::join_all(ids.iter().map(|id| connect(app, t, id)).collect::<Vec<_>>()).await;
    let all: Vec<(String, String)> = sqlx::query_as("select id, name from server").fetch_all(&app.db).await?;
    futures_util::future::join_all(all.iter().filter(|(id, _)| !ids.contains(id)).map(|(id, _)| disconnect(app, t, id)).collect::<Vec<_>>()).await;
    let name = |id: &String| all.iter().find(|(i, _)| i == id).map_or(id.clone(), |(_, name)| name.clone());
    let failed: Vec<String> = ids.iter().zip(done).filter_map(|(id, d)| Some(format!("{}: {:#}", name(id), d.err()?))).collect();
    if failed.is_empty() { Ok(()) } else { bail!("The tunnel's connector did not start on {}", failed.join("; ")) }
}

/// Removes a tunnel's connector from a server. One that cannot be reached is given up after a while.
async fn disconnect(app: &App, t: &Tunnel, server_id: &str) {
    let gone = async { anyhow::Ok(docker::remove_now(&app.machine(server_id).await?.docker, &t.container()).await?) };
    match timeout(Duration::from_secs(20), gone).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("The connector of {} on {server_id}: {e:#}", t.name),
        Err(_) => tracing::warn!("The connector of {} on {server_id}: no answer", t.name),
    }
}

/// Starts the connectors again, or makes those that are missing.
pub async fn restart(app: &App, t: &Tunnel) -> anyhow::Result<()> {
    for id in servers(app, t).await? {
        let m = app.machine(&id).await?;
        let options = RestartContainerOptionsBuilder::default().t(5).build();
        match m.docker.restart_container(&t.container(), Some(options)).await {
            Err(e) if docker::status(&e) == Some(404) => connect(app, t, &id).await?,
            done => done?,
        }
    }
    t.note(app, "pending", Some("Connector restarted")).await?;
    Ok(())
}

/// Puts a newer connector in the place of the running one without losing a visitor: a tunnel takes several,
/// so the old one goes once the new one is registered.
pub async fn update(app: &App, t: &Tunnel) -> anyhow::Result<()> {
    let m = app.machine(&t.server_id).await?;
    let (name, next) = (t.container(), format!("{}-next", t.container()));
    docker::pull(&m.docker, &image(), None, None, None).await?;
    docker::remove_now(&m.docker, &next).await?;
    let (network, _) = network(&m).await?;
    m.docker.create_container(Some(CreateContainerOptionsBuilder::default().name(&next).build()), body(app, t, &network).await?).await?;
    m.docker.start_container(&next, None).await?;
    let end = Instant::now() + Duration::from_secs(60);
    let mut ready = false;
    while !ready && Instant::now() < end {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if !docker::found(m.docker.inspect_container(&next, None).await)?.is_some_and(|i| runs(&i)) {
            break;
        }
        ready = docker::last_lines(&m.docker, &next, 200).await?.to_lowercase().contains("registered tunnel connection");
    }
    if !ready {
        let said = docker::last_lines(&m.docker, &next, 20).await.unwrap_or_default();
        docker::remove_now(&m.docker, &next).await?;
        let said: String = said.chars().rev().take(600).collect::<Vec<_>>().into_iter().rev().collect();
        bail!("The new connector did not connect to Cloudflare within a minute. The old one keeps running.{}{said}", if said.is_empty() { "" } else { "\n" });
    }
    docker::remove_now(&m.docker, &name).await?;
    if m.docker.rename_container(&next, RenameContainerOptionsBuilder::default().name(&name).build()).await.is_err() {
        // The worker made the old one again at this moment, with the new image: that one stays.
        if docker::found(m.docker.inspect_container(&name, None).await)?.is_some_and(|i| runs(&i)) {
            docker::remove_now(&m.docker, &next).await?;
        } else {
            bail!("The new connector runs, but could not take over its name. Restart the connector.");
        }
    }
    t.note(app, "pending", Some("Connector updated")).await?;
    Ok(())
}

/* Routes */

/// Databases on this tunnel: the connector joins their networks, and each gets a TCP route.
async fn databases(app: &App, t: &Tunnel) -> anyhow::Result<Vec<Value>> {
    let rows: Vec<(String, String, Option<String>, Value)> = sqlx::query_as(
        "select environment_id, slug, hostname, database from service where type = 'database' and (database->>'domainTunnelId' = $1 or database->'pooler'->'public'->>'tunnelId' = $1)",
    )
    .bind(&t.id)
    .fetch_all(&app.db)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let m = app.machine(&t.server_id).await?;
    let mut routes = Vec::new();
    for (environment, slug, hostname, cfg) in rows {
        if let Err(e) = docker::join(&m.docker, &t.container(), &format!("serve-env-{environment}")).await {
            tracing::warn!("The connector of {} did not join the network of {slug}: {e:#}", t.name);
        }
        let host = hostname.filter(|h| !h.is_empty()).unwrap_or(slug);
        if let Some(domain) = cfg["domain"].as_str().filter(|d| !d.is_empty() && cfg["domainTunnelId"] == t.id.as_str()) {
            let port = cfg["engine"].as_str().and_then(engine).map_or(0, |e| e.port);
            routes.push(json!({ "hostname": domain, "service": format!("tcp://{host}:{port}") }));
        }
        let pooler = &cfg["pooler"];
        if let Some(domain) = pooler["public"]["domain"].as_str().filter(|d| !d.is_empty() && pooler["enabled"] == true && pooler["public"]["tunnelId"] == t.id.as_str()) {
            routes.push(json!({ "hostname": domain, "service": format!("tcp://{host}-pooler:5432") }));
        }
    }
    Ok(routes)
}

async fn set_routes(client: &Client, number: &str, tunnel_id: &str, mut routes: Vec<Value>) -> anyhow::Result<()> {
    routes.push(json!({ "service": "http_status:404" }));
    let path = format!("/accounts/{number}/cfd_tunnel/{tunnel_id}/configurations");
    client.ask(Method::PUT, &path, Some(json!({ "config": { "ingress": routes } }))).await.map_err(explained).map(drop)
}

/// The routes as Cloudflare has them.
pub async fn routes(app: &App, t: &Tunnel) -> anyhow::Result<Vec<Value>> {
    let (client, number) = t.account(app).await?;
    let found = client.ask(Method::GET, &format!("/accounts/{number}/cfd_tunnel/{}/configurations", t.cf_tunnel_id), None).await?;
    Ok(found["config"]["ingress"].as_array().cloned().unwrap_or_default())
}

/// Tells Cloudflare which names go through a tunnel: all of its domains lead to the server's proxy.
pub async fn sync_routes(app: &App, id: &str) -> anyhow::Result<()> {
    let Some(t) = Tunnel::find(app, id).await? else { return Ok(()) };
    let mut names: Vec<String> = sqlx::query_scalar("select hostname from domain where tunnel_id = $1 order by created_at, id").bind(id).fetch_all(&app.db).await?;
    if settings::text(&app.db, "dashboardTunnelId").await?.as_deref() == Some(id) {
        names.extend(settings::text(&app.db, "dashboardDomain").await?);
    }
    names.extend(
        sqlx::query_scalar::<_, String>("select domain from status_page where tunnel_id = $1 and domain is not null order by created_at, id").bind(id).fetch_all(&app.db).await?,
    );
    let (origin, more) = if t.service_id.is_some() {
        (SHARED_ORIGIN.to_owned(), Vec::new())
    } else {
        (format!("http://{}:80", app.machine(&t.server_id).await?.proxy_container()), databases(app, &t).await?)
    };
    let (client, number) = t.account(app).await?;
    let routes = names.iter().map(|n| json!({ "hostname": n, "service": origin })).chain(more).collect();
    set_routes(&client, &number, &t.cf_tunnel_id, routes).await
}

/// The connectors of tunnels with databases join their networks again: one that was made anew lost them.
pub async fn rejoin_databases(app: &App) -> sqlx::Result<()> {
    let tunnels: Vec<Tunnel> = sqlx::query_as(select("where id in (select database->>'domainTunnelId' from service where type = 'database')")).fetch_all(&app.db).await?;
    for t in tunnels {
        if let Err(e) = databases(app, &t).await {
            tracing::warn!("The databases of tunnel {}: {e:#}", t.name);
        }
    }
    Ok(())
}

/* Making and removing */

/// Makes a tunnel at Cloudflare: its id there and the connector's token.
async fn make(client: &Client, number: &str, name: &str) -> anyhow::Result<(String, String)> {
    let mut secret = [0; 32];
    rand::rng().fill_bytes(&mut secret);
    let body = json!({ "name": name, "config_src": "cloudflare", "tunnel_secret": STANDARD.encode(secret) });
    let made = client.ask(Method::POST, &format!("/accounts/{number}/cfd_tunnel"), Some(body)).await.map_err(explained)?;
    let id = made["id"].as_str().context("Cloudflare did not name the tunnel.")?.to_owned();
    let token = match made["token"].as_str() {
        Some(token) => token.to_owned(),
        None => client.ask(Method::GET, &format!("/accounts/{number}/cfd_tunnel/{id}/token"), None).await.map_err(explained)?.as_str().unwrap_or_default().to_owned(),
    };
    Ok((id, token))
}

async fn unmake(client: &Client, number: &str, id: &str) -> anyhow::Result<()> {
    // Its connections first, or it cannot be deleted.
    let _ = client.ask(Method::DELETE, &format!("/accounts/{number}/cfd_tunnel/{id}/connections"), None).await;
    client.ask(Method::DELETE, &format!("/accounts/{number}/cfd_tunnel/{id}"), None).await.map(drop)
}

/// A short name for Cloudflare's list.
fn short(name: &str) -> String {
    static OTHER: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new("[^a-z0-9]+").expect("the pattern is valid"));
    OTHER.replace_all(&name.to_lowercase(), "-").chars().take(30).collect()
}

/// The saved tunnel, or None when another one was saved at this moment.
async fn save(app: &App, t: &Tunnel) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "insert into cloudflare_tunnel (id, organization_id, cloudflare_account_id, server_id, service_id, cf_tunnel_id, name, token) values ($1, $2, $3, $4, $5, $6, $7, $8) on conflict do nothing",
    )
    .bind(&t.id)
    .bind(&t.organization_id)
    .bind(&t.cloudflare_account_id)
    .bind(&t.server_id)
    .bind(&t.service_id)
    .bind(&t.cf_tunnel_id)
    .bind(&t.name)
    .bind(&t.token)
    .execute(&app.db)
    .await?;
    Ok(done.rows_affected() > 0)
}

async fn of_server(app: &App, server_id: &str, account_id: &str) -> sqlx::Result<Option<Tunnel>> {
    sqlx::query_as(select("where server_id = $1 and cloudflare_account_id = $2 and service_id is null")).bind(server_id).bind(account_id).fetch_optional(&app.db).await
}

/// The tunnel of a server for a Cloudflare account, made when there is none. One that failed to start before
/// is tried again.
pub async fn create(app: &App, organization_id: &str, account_id: &str, server_id: &str) -> anyhow::Result<Tunnel> {
    if let Some(mut t) = of_server(app, server_id, account_id).await? {
        if t.status == "error" {
            sync_routes(app, &t.id).await?;
            connect(app, &t, server_id).await?;
            t.note(app, "pending", None).await?;
            (t.status, t.status_message) = ("pending".into(), None);
        }
        return Ok(t);
    }
    let m = app.machine(server_id).await?;
    let client = Client::of_account(app, account_id).await?;
    let number = account_number(app, &client, account_id).await?;
    let id = new_id();
    let name = format!("serve-{}-{}", short(&m.row.name), &id[..6]);
    let (cf_tunnel_id, token) = make(&client, &number, &name).await?;
    let t = Tunnel {
        id,
        organization_id: organization_id.into(),
        cloudflare_account_id: account_id.into(),
        server_id: server_id.into(),
        cf_tunnel_id,
        name,
        token: app.cipher.encrypt(&token),
        status: "pending".into(),
        status_message: None,
        service_id: None,
        restore: None,
    };
    if !save(app, &t).await? {
        let _ = unmake(&client, &number, &t.cf_tunnel_id).await;
        return of_server(app, server_id, account_id).await?.context("The tunnel could not be saved. Try again.");
    }
    let started = async {
        sync_routes(app, &t.id).await?;
        connect(app, &t, server_id).await
    };
    if let Err(e) = started.await {
        t.note(app, "error", Some(&format!("{e:#}"))).await?;
        return Err(e);
    }
    Ok(t)
}

/// The app a shared tunnel is made for.
pub struct Shared<'a> {
    pub organization_id: &'a str,
    pub account_id: &'a str,
    pub service_id: &'a str,
    pub slug: &'a str,
    pub server_id: &'a str,
}

/// Makes an app's shared tunnel with these names, and waits until Cloudflare sees a connection: then the names
/// can move to it without a gap. When it fails nothing is left behind.
pub async fn create_shared(app: &App, s: &Shared<'_>, names: &[String]) -> anyhow::Result<Tunnel> {
    let client = Client::of_account(app, s.account_id).await?;
    let number = account_number(app, &client, s.account_id).await?;
    let id = new_id();
    let name = format!("serve-app-{}-{}", s.slug.chars().take(30).collect::<String>(), &id[..6]);
    let (cf_tunnel_id, token) = make(&client, &number, &name).await?;
    let t = Tunnel {
        id,
        organization_id: s.organization_id.into(),
        cloudflare_account_id: s.account_id.into(),
        server_id: s.server_id.into(),
        cf_tunnel_id,
        name,
        token: app.cipher.encrypt(&token),
        status: "pending".into(),
        status_message: None,
        service_id: Some(s.service_id.into()),
        restore: None,
    };
    if !save(app, &t).await? {
        let _ = unmake(&client, &number, &t.cf_tunnel_id).await;
        bail!("This app already has a shared tunnel.");
    }
    let started = async {
        set_routes(&client, &number, &t.cf_tunnel_id, names.iter().map(|n| json!({ "hostname": n, "service": SHARED_ORIGIN })).collect()).await?;
        // The main server has to work; another one can come later.
        connect(app, &t, &t.server_id).await?;
        if let Err(e) = connect_all(app, &t).await {
            tracing::warn!("{e:#}");
        }
        let end = Instant::now() + Duration::from_secs(60);
        while !t.seen(app).await.is_ok_and(|i| i["connections"].as_array().is_some_and(|c| !c.is_empty())) {
            if Instant::now() > end {
                bail!("The tunnel's connectors did not connect to Cloudflare within a minute.");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        refresh(app, &t).await?;
        Ok(())
    };
    if let Err(e) = started.await {
        delete(app, &t.id).await?;
        return Err(e);
    }
    Ok(t)
}

/// Stops the connectors and deletes the tunnel at Cloudflare. Its domains move away before.
pub async fn delete(app: &App, id: &str) -> anyhow::Result<()> {
    let Some(t) = Tunnel::find(app, id).await? else { return Ok(()) };
    let all: Vec<String> = if t.service_id.is_some() { sqlx::query_scalar("select id from server").fetch_all(&app.db).await? } else { vec![t.server_id.clone()] };
    futures_util::future::join_all(all.iter().map(|id| disconnect(app, &t, id)).collect::<Vec<_>>()).await;
    let there = async {
        let (client, number) = t.account(app).await?;
        unmake(&client, &number, &t.cf_tunnel_id).await
    };
    if let Err(e) = there.await {
        // The account may be gone already; the person can delete it there.
        tracing::warn!("Tunnel {} at Cloudflare: {e:#}", t.name);
    }
    sqlx::query("delete from cloudflare_tunnel where id = $1").bind(id).execute(&app.db).await?;
    if settings::text(&app.db, "dashboardTunnelId").await?.as_deref() == Some(id) {
        settings::save_all(&app.db, &[("dashboardTunnelId", Value::Null), ("dashboardWantsTunnel", json!(true))]).await?;
        jobs::enqueue(&app.db, Job { kind: "proxy.sync", ..Job::default() }).await?;
    }
    Ok(())
}

async fn is_used(app: &App, id: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("select exists (select 1 from domain where tunnel_id = $1)").bind(id).fetch_one(&app.db).await
}

/// The end of a move between tunnels, once Cloudflare has caught up: the old ones lose the names that left.
pub async fn settle(app: &App, sync: &[String], remove: &[String]) -> anyhow::Result<()> {
    for id in sync {
        if let Err(e) = sync_routes(app, id).await {
            tracing::warn!("The routes of tunnel {id}: {e:#}");
        }
    }
    for id in remove {
        if !is_used(app, id).await? {
            delete(app, id).await?;
        }
    }
    Ok(())
}

/// An app's shared tunnel without a domain is over: load balancing is as it was before, and the tunnel goes,
/// at once or when Cloudflare no longer sends names to it.
pub async fn end_shared_if_unused(app: &App, id: &str, now: bool) -> anyhow::Result<()> {
    let Some(t) = Tunnel::find(app, id).await? else { return Ok(()) };
    let Some(service) = &t.service_id else { return Ok(()) };
    if is_used(app, id).await? {
        return Ok(());
    }
    if let Some(before) = t.restore.as_ref().and_then(|r| r["loadBalance"].as_bool()) {
        sqlx::query("update service set distribution = coalesce(distribution, '{}') || jsonb_build_object('loadBalance', $2::boolean) where id = $1")
            .bind(service)
            .bind(before)
            .execute(&app.db)
            .await?;
        if let Err(e) = proxy::sync_service(app, service, None).await {
            tracing::warn!("The site of {service} after its shared tunnel: {e:#}");
        }
    }
    if now {
        return delete(app, id).await;
    }
    let payload = json!({ "sync": [], "remove": [id] });
    jobs::enqueue(&app.db, Job { kind: "cloudflare-tunnel.settle", payload, at: Some(Utc::now() + SETTLE), ..Job::default() }).await?;
    Ok(())
}

/* Watching */

/// Asks Cloudflare how a tunnel is, and keeps the answer.
pub async fn refresh(app: &App, t: &Tunnel) -> sqlx::Result<String> {
    let (status, message) = match t.seen(app).await {
        Ok(info) => {
            let status = info["status"].as_str().filter(|s| matches!(*s, "healthy" | "degraded" | "down")).unwrap_or("pending").to_owned();
            let mut places: Vec<&str> = Vec::new();
            for c in info["connections"].as_array().into_iter().flatten().filter_map(|c| c["colo_name"].as_str()) {
                if !places.contains(&c) {
                    places.push(c);
                }
            }
            let message =
                if places.is_empty() { (status == "down").then(|| "No connector is running".to_owned()) } else { Some(format!("Connected through {}", places.join(", "))) };
            (status, message)
        }
        Err(e) => ("error".into(), Some(format!("{e:#}"))),
    };
    t.note(app, &status, message.as_deref()).await?;
    Ok(status)
}

/// The worker's round: every connector runs, every status is fresh, and domains that lost their tunnel get
/// one again.
pub async fn check(app: &App) -> anyhow::Result<()> {
    let all: Vec<Tunnel> = sqlx::query_as(select("order by created_at, id")).fetch_all(&app.db).await?;
    for t in all {
        if let Err(e) = connect_all(app, &t).await {
            let message = format!("{e:#}");
            // A shared one still works through its other connectors.
            let status = if t.service_id.is_some() { refresh(app, &t).await? } else { "error".into() };
            t.note(app, &status, Some(&message)).await?;
            continue;
        }
        refresh(app, &t).await?;
        if t.service_id.is_none()
            && waits(app, &t).await?
            && let Err(e) = reattach(app, &t, true, None).await
        {
            tracing::warn!("Domains that wait for tunnel {}: {e:#}", t.name);
        }
    }
    remove_orphans(app).await
}

/// Connectors whose tunnel is gone would go on serving. Those of another instance on the same Docker stay.
async fn remove_orphans(app: &App) -> anyhow::Result<()> {
    let me = instance_id(app).await?;
    let servers: Vec<String> = sqlx::query_scalar("select id from server where is_local or status = 'ready'").fetch_all(&app.db).await?;
    for id in servers {
        let Ok(m) = app.machine(&id).await else { continue };
        let filters = HashMap::from([("label", vec![format!("{}=tunnel", label::KIND)])]);
        let Ok(list) = m.docker.list_containers(Some(ListContainersOptionsBuilder::default().all(true).filters(&filters).build())).await else { continue };
        // Read after the list: a tunnel made meanwhile is known.
        let known: HashSet<String> = sqlx::query_scalar("select id from cloudflare_tunnel").fetch_all(&app.db).await?.into_iter().collect();
        for c in list {
            let labels = c.labels.unwrap_or_default();
            let Some(tunnel) = labels.get(TUNNEL).filter(|t| !known.contains(*t)) else { continue };
            let ours = match labels.get(INSTANCE) {
                Some(owner) => *owner == me,
                None => c.host_config.and_then(|h| h.network_mode).as_deref() == Some(&m.network()),
            };
            if ours && let Err(e) = docker::remove_now(&m.docker, &c.id.unwrap_or_default()).await {
                tracing::warn!("The connector of the deleted tunnel {tunnel}: {e}");
            }
        }
    }
    Ok(())
}

/* Domains that wait for a tunnel */

#[derive(FromRow)]
struct Waiting {
    id: String,
    hostname: String,
    service_id: String,
    tunnel_error: Option<String>,
}

async fn waiting(app: &App, t: &Tunnel) -> sqlx::Result<Vec<Waiting>> {
    sqlx::query_as(
        "select d.id, d.hostname, d.service_id, d.tunnel_error from domain d join service s on s.id = d.service_id join project p on p.id = s.project_id
         where d.wants_tunnel and d.tunnel_id is null and s.server_id = $1 and p.organization_id = $2 and d.hostname not like '*.%' order by d.created_at, d.id",
    )
    .bind(&t.server_id)
    .bind(&t.organization_id)
    .fetch_all(&app.db)
    .await
}

/// The dashboard's name, when it wants a tunnel of this machine and has none.
async fn dashboard_waits(app: &App) -> sqlx::Result<Option<String>> {
    let Some(domain) = settings::text(&app.db, "dashboardDomain").await? else { return Ok(None) };
    let tunnel = settings::text(&app.db, "dashboardTunnelId").await?;
    let waits = match tunnel {
        Some(id) => Tunnel::find(app, &id).await?.is_none(),
        None => settings::is_on(&app.db, "dashboardWantsTunnel").await?,
    };
    Ok(waits.then_some(domain))
}

async fn waits(app: &App, t: &Tunnel) -> sqlx::Result<bool> {
    Ok(waiting(app, t).await?.iter().any(|d| d.tunnel_error.is_none()) || (t.server_id == LOCAL && dashboard_waits(app).await?.is_some()))
}

#[derive(Default)]
pub struct Reattached {
    pub reconnected: Vec<String>,
    /// Names with the reason.
    pub failed: Vec<(String, String)>,
    /// Another tunnel may have their zone.
    pub not_in_account: Vec<String>,
}

impl Reattached {
    pub fn answer(&self) -> Value {
        let failed: Vec<Value> = self.failed.iter().map(|(h, e)| json!({ "hostname": h, "error": e })).collect();
        json!({ "reconnected": self.reconnected, "failed": failed, "notInAccount": self.not_in_account })
    }
}

/// Leads the names that wait to this tunnel: record, route and proxy. One that fails does not stop the
/// others; why is kept with it. `fresh_only`: not those that failed before. `only`: one domain.
pub async fn reattach(app: &App, t: &Tunnel, fresh_only: bool, only: Option<&str>) -> anyhow::Result<Reattached> {
    let mut out = Reattached::default();
    let client = Client::of_account(app, &t.cloudflare_account_id).await?;
    let mut services: Vec<String> = Vec::new();
    for d in waiting(app, t).await? {
        if (fresh_only && d.tunnel_error.is_some()) || only.is_some_and(|o| o != d.id) {
            continue;
        }
        let Ok(Some(zone)) = client.zone_of(&d.hostname).await else {
            out.not_in_account.push(d.hostname);
            continue;
        };
        match client.point_at_tunnel(&zone, &d.hostname, &t.cf_tunnel_id, MARK).await {
            Ok(record) => {
                sqlx::query(
                    "update domain set tunnel_id = $2, https = false, force_https = false, cloudflare_account_id = $3, cloudflare_zone_id = $4, cloudflare_record_id = $5, tunnel_error = null where id = $1",
                )
                .bind(&d.id)
                .bind(&t.id)
                .bind(&t.cloudflare_account_id)
                .bind(&zone.id)
                .bind(&record.id)
                .execute(&app.db)
                .await?;
                out.reconnected.push(d.hostname);
                if !services.contains(&d.service_id) {
                    services.push(d.service_id);
                }
            }
            Err(e) => {
                let message: String = format!("{e:#}").chars().take(300).collect();
                sqlx::query("update domain set tunnel_error = $2 where id = $1").bind(&d.id).bind(&message).execute(&app.db).await?;
                out.failed.push((d.hostname, message));
            }
        }
    }
    let root = settings::root_organization(&app.db).await?;
    if only.is_none()
        && t.server_id == LOCAL
        && root.as_ref() == Some(&t.organization_id)
        && let Some(name) = dashboard_waits(app).await?
        && let Ok(Some(zone)) = client.zone_of(&name).await
    {
        let shown = format!("{name} (dashboard)");
        match client.point_at_tunnel(&zone, &name, &t.cf_tunnel_id, MARK).await {
            Ok(_) => {
                settings::save_all(&app.db, &[("dashboardTunnelId", json!(t.id)), ("dashboardWantsTunnel", json!(true)), ("dashboardHttps", json!(false))]).await?;
                out.reconnected.push(shown);
                jobs::enqueue(&app.db, Job { kind: "proxy.sync", ..Job::default() }).await?;
            }
            Err(e) => out.failed.push((shown, format!("{e:#}").chars().take(300).collect())),
        }
    }
    if !out.reconnected.is_empty() {
        sync_routes(app, &t.id).await?;
        for id in services {
            if let Err(e) = proxy::sync_service(app, &id, None).await {
                tracing::warn!("The site of {id} on its new tunnel: {e:#}");
            }
        }
    }
    Ok(out)
}

/// The same with every tunnel of a server, and how many there are.
pub async fn reattach_on(app: &App, server_id: &str, only: Option<&str>) -> anyhow::Result<(Reattached, usize)> {
    let all: Vec<Tunnel> = sqlx::query_as(select("where server_id = $1 and service_id is null order by created_at, id")).bind(server_id).fetch_all(&app.db).await?;
    let mut total = Reattached::default();
    for t in &all {
        let r = reattach(app, t, false, only).await?;
        total.reconnected.extend(r.reconnected);
        total.failed.extend(r.failed);
        total.not_in_account.extend(r.not_in_account);
    }
    let mut seen = HashSet::new();
    total.not_in_account.retain(|h| !total.reconnected.contains(h) && seen.insert(h.clone()));
    Ok((total, all.len()))
}

/// The names that go through a tunnel: `{ id, hostname }`.
pub async fn names(app: &App, id: &str) -> sqlx::Result<Vec<Value>> {
    let mut out = Vec::new();
    if settings::text(&app.db, "dashboardTunnelId").await?.as_deref() == Some(id)
        && let Some(domain) = settings::text(&app.db, "dashboardDomain").await?
    {
        out.push(json!({ "id": "dashboard", "hostname": format!("{domain} (dashboard)") }));
    }
    let rows: Vec<(String, String)> = sqlx::query_as("select id, hostname from domain where tunnel_id = $1 order by created_at, id").bind(id).fetch_all(&app.db).await?;
    out.extend(rows.into_iter().map(|(id, hostname)| json!({ "id": id, "hostname": hostname })));
    Ok(out)
}

/* Details */

/// The newest cloudflared, asked once an hour. Only to show it.
async fn newest() -> Option<String> {
    static KEPT: Mutex<Option<(Instant, Option<String>)>> = Mutex::const_new(None);
    let mut kept = KEPT.lock().await;
    if let Some((at, version)) = &*kept
        && at.elapsed() < Duration::from_secs(3600)
    {
        return version.clone();
    }
    let asked = instance::http()
        .get("https://api.github.com/repos/cloudflare/cloudflared/releases/latest")
        .header("accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    let version = match asked {
        Ok(res) if res.status().is_success() => res.json::<Value>().await.ok().and_then(|v| v["tag_name"].as_str().map(str::to_owned)),
        _ => None,
    };
    *kept = Some((Instant::now(), version.clone()));
    version
}

/// Whether there is a newer connector than the one that runs: `{ available, pulled, latestVersion, error }`.
async fn newer(m: &Machine, running: Option<&str>) -> Value {
    let image = image();
    let (remote, local, latest) = tokio::join!(m.docker.inspect_registry_image(&image, None), m.docker.inspect_image(&image), newest());
    let Some(remote) = remote.ok().and_then(|r| r.descriptor.digest) else {
        return json!({ "available": false, "pulled": false, "latestVersion": null, "error": "Could not reach the image registry." });
    };
    let local = local.ok();
    let have = local.as_ref().and_then(|l| l.repo_digests.as_ref()).is_some_and(|d| d.iter().any(|d| d.ends_with(&format!("@{remote}"))));
    let pulled = have && running.is_some() && local.and_then(|l| l.id).as_deref() != running;
    json!({ "available": !have || pulled, "pulled": pulled, "latestVersion": latest, "error": null })
}

/// How a tunnel is now: its connections as Cloudflare sees them, and its connector.
pub async fn details(app: &App, t: &Tunnel) -> Value {
    let limit = Duration::from_secs(8);
    let cloudflare = async {
        match timeout(limit, t.seen(app)).await {
            Ok(Ok(i)) => {
                let list = i["connections"].as_array().into_iter().flatten().enumerate().map(|(n, c)| {
                    let place = c["colo_name"].as_str().unwrap_or_default();
                    json!({
                        "id": c["id"].as_str().map_or_else(|| format!("{place}-{n}"), str::to_owned), "colo": place, "originIp": c["origin_ip"], "openedAt": c["opened_at"],
                        "version": c["client_version"], "pending": c["is_pending_reconnect"] == true,
                    })
                });
                let connections: Vec<Value> = list.collect();
                json!({
                    "ok": true, "status": i["status"], "createdAt": i["created_at"], "activeAt": i["conns_active_at"], "inactiveAt": i["conns_inactive_at"], "connections": connections,
                })
            }
            Ok(Err(e)) => json!({ "ok": false, "error": format!("{:#}", explained(e)) }),
            Err(_) => json!({ "ok": false, "error": "Cloudflare did not answer in time." }),
        }
    };
    let connector = async {
        let found = timeout(limit, async {
            let m = app.machine(&t.server_id).await?;
            let info = docker::found(m.docker.inspect_container(&t.container(), None).await)?;
            anyhow::Ok((m, info))
        });
        let (m, info) = match found.await {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => return json!({ "ok": false, "error": format!("{e:#}") }),
            Err(_) => return json!({ "ok": false, "error": "The server did not answer in time." }),
        };
        let Some(info) = info else { return json!({ "ok": true, "exists": false }) };
        let update = timeout(limit, newer(&m, info.image.as_deref()))
            .await
            .unwrap_or_else(|_| json!({ "available": false, "pulled": false, "latestVersion": null, "error": "The image registry did not answer in time." }));
        let running = runs(&info);
        let state = info.state.unwrap_or_default();
        json!({
            "ok": true, "exists": true, "state": state.status.map(|s| s.to_string()), "running": running, "startedAt": state.started_at.filter(|_| running),
            "image": info.config.and_then(|c| c.image), "restarts": info.restart_count.unwrap_or(0), "error": state.error.filter(|e| !e.is_empty()), "imageId": info.image, "update": update,
        })
    };
    let (cloudflare, connector) = tokio::join!(cloudflare, connector);
    json!({ "cloudflare": cloudflare, "connector": connector })
}
