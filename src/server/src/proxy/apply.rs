//! The proxies' containers and files. A change is written, tested by the proxy itself and taken back when it refuses.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use bollard::{
    models::{ContainerCreateBody, ContainerInspectResponse, HostConfig, NetworkCreateRequest, PortBinding},
    query_parameters::{
        CreateContainerOptionsBuilder, ListContainersOptionsBuilder, ListNetworksOptionsBuilder, LogsOptionsBuilder, RenameContainerOptionsBuilder, RestartContainerOptionsBuilder,
        StopContainerOptionsBuilder,
    },
};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex as AsyncMutex;

use super::{Defaults, Kind, State, Visitor, caddy, nginx, paths, relay, render, traefik};
use crate::{
    App,
    access::visitor::CLOUDFLARE,
    common::{crypto::sha256_hex, settings},
    dashboard::service_servers,
    docker::{self, label},
    machine::{LOCAL, Machine, sh},
};

const KIND_LABEL: &str = "serve.proxy-kind";
const SPEC_LABEL: &str = "serve.proxy-spec";
const TRAEFIK_API: &str = "http://127.0.0.1:8080";
const TRAEFIK_BASE: &str = "_serve.yml";
/// Files an admin added begin with this.
pub const OWN: &str = "user-";
const MAIN_TEST: &str = ".serve-nginx-main.test";

/// The proxy, or the server, does not take the settings: said to the person who made them.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Refused(pub String);

fn refused(message: impl Into<String>) -> anyhow::Error {
    Refused(message.into()).into()
}

pub fn image(kind: Kind) -> String {
    let (variable, own) = match kind {
        Kind::Caddy => ("SERVE_CADDY_IMAGE", "caddy:2.11.4-alpine"),
        Kind::Traefik => ("SERVE_TRAEFIK_IMAGE", "traefik:v3.7.13"),
        _ => ("SERVE_PROXY_IMAGE", "nginx:1.30.5-alpine"),
    };
    std::env::var(variable).unwrap_or_else(|_| own.into())
}

/// One change after another on each server: two deploys never get in each other's way.
pub async fn turn(server_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    static TURNS: LazyLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = LazyLock::new(Mutex::default);
    let lock = TURNS.lock().expect("nothing panics while it is held").entry(server_id.into()).or_default().clone();
    lock.lock_owned().await
}

/// Servers whose nginx still sees its main file from before: a file that was replaced is another one to a
/// container that mounted it, until it starts again.
static STALE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn stale(server_id: &str, now: Option<bool>) -> bool {
    let mut all = STALE.lock().expect("nothing panics while it is held");
    match now {
        Some(true) => all.insert(server_id.into()),
        Some(false) => all.remove(server_id),
        None => all.contains(server_id),
    }
}

/// Networks a server's proxy takes visitors' addresses from.
async fn network_config(m: &Machine, name: &str) -> anyhow::Result<Vec<bollard::models::IpamConfig>> {
    let info = docker::found(m.docker.inspect_network(name, None).await)?;
    Ok(info.and_then(|i| i.ipam?.config).unwrap_or_default())
}

pub async fn state(app: &App, m: &Machine) -> anyhow::Result<State> {
    let row: (String, Value, bool, Option<Value>) =
        sqlx::query_as("select proxy_kind, proxy_config, proxy_stopped, trusted_proxies from server where id = $1").bind(&m.row.id).fetch_one(&app.db).await?;
    let (kind, config, stopped, trusted) = row;
    let tunnel: Vec<String> = network_config(m, &format!("{}-tunnel", m.network())).await?.into_iter().filter_map(|c| c.subnet).collect();
    let mut visitor = Visitor { tunnel, ..Visitor::default() };
    if let Some(t) = trusted.filter(|t| !t.is_null()) {
        let mut ranges: Vec<String> = t["ranges"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(str::to_owned)).collect();
        if t["cloudflare"] == true {
            ranges.extend(cloudflare_ranges(app).await?);
        }
        if t["machine"] == true {
            // Docker hands the machine's ports over from the gateway of the main network.
            let gateways = network_config(m, &m.network()).await?.into_iter().filter_map(|c| c.gateway);
            ranges.extend(gateways.map(|g| format!("{g}/{}", if g.contains(':') { 128 } else { 32 })));
        }
        let mut seen = HashSet::new();
        ranges.retain(|r| seen.insert(r.clone()));
        visitor.ranges = ranges;
        visitor.header = t["header"].as_str().map(str::to_owned);
    }
    let kind = Kind::read(&kind);
    Ok(State { defaults: Defaults::of(&config, kind), kind, config, stopped, visitor, only_here: trusted_machine(app, m).await? })
}

/// A proxy of the machine itself stands in front: then the ports answer it alone.
async fn trusted_machine(app: &App, m: &Machine) -> sqlx::Result<bool> {
    sqlx::query_scalar("select coalesce(trusted_proxies->'machine' = 'true', false) from server where id = $1").bind(&m.row.id).fetch_one(&app.db).await
}

pub async fn cloudflare_ranges(app: &App) -> anyhow::Result<Vec<String>> {
    let saved = settings::get(&app.db, "cloudflareRanges").await?.and_then(|v| v["ranges"].as_array().cloned()).filter(|r| !r.is_empty());
    Ok(match saved {
        Some(ranges) => ranges.iter().filter_map(|r| r.as_str().map(str::to_owned)).collect(),
        None => CLOUDFLARE.map(str::to_owned).into(),
    })
}

pub fn is_own_file(name: &str, kind: Kind) -> bool {
    let stem = match kind {
        Kind::Traefik => name.strip_suffix(".yaml").or_else(|| name.strip_suffix(".yml")),
        kind => name.strip_suffix(kind.extension()),
    };
    let good = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b);
    stem.is_some_and(|s| (1..=61).contains(&s.len()) && s.bytes().all(good) && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// Writes the files an admin added and removes those that are gone.
async fn write_own(m: &Machine, dir: &str, files: &Value, kind: Kind) -> anyhow::Result<bool> {
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().to_owned();
    let wanted: Vec<(String, String)> =
        files.as_array().into_iter().flatten().filter(|f| is_own_file(&text(f, "name"), kind)).map(|f| (format!("{OWN}{}", text(f, "name")), text(f, "content"))).collect();
    let mut changed = false;
    for name in m.list(dir).await? {
        if name.strip_prefix(OWN).is_some_and(|n| is_own_file(n, kind)) && !wanted.iter().any(|(w, _)| *w == name) {
            m.remove(&format!("{dir}/{name}")).await?;
            changed = true;
        }
    }
    for (name, content) in wanted {
        let content = if content.ends_with('\n') { content } else { format!("{content}\n") };
        changed |= m.write(&format!("{dir}/{name}"), content, None).await?;
    }
    Ok(changed)
}

/// Writes a file, or removes it when there is nothing to write.
async fn write_or_remove(m: &Machine, file: &str, content: Option<String>) -> anyhow::Result<bool> {
    if let Some(content) = content {
        return m.write(file, content, None).await;
    }
    let there = m.exists(file).await?;
    if there {
        m.remove(file).await?;
    }
    Ok(there)
}

async fn write_pages(app: &App, m: &Machine) -> anyhow::Result<bool> {
    let icon = match settings::get(&app.db, "brandAsset:favicon").await? {
        Some(icon) => Some(icon),
        None => settings::get(&app.db, "brandAsset:logo").await?,
    };
    let icon = icon.map(|i| format!("data:{};base64,{}", i["mime"].as_str().unwrap_or_default(), i["data"].as_str().unwrap_or_default()));
    let mut changed = false;
    for (name, html) in nginx::error_pages(&crate::notify::email::brand(app).await, icon.as_deref()) {
        changed |= m.write(&m.path(&format!("proxy/pages/{name}")), html, None).await?;
    }
    Ok(changed)
}

/// Everything beside the sites. True when something changed.
async fn write_static(app: &App, m: &Machine, s: &State) -> anyhow::Result<bool> {
    if s.kind == Kind::None {
        return Ok(false);
    }
    let dirs = ["proxy/sites", "proxy/sites/custom", "proxy/logs", "acme", "letsencrypt", "certs"].map(|d| sh(&m.path(d))).join(" ");
    m.run(&format!("mkdir -p {dirs}")).await?.ok()?;
    let mut changed = write_pages(app, m).await?;
    let own = &s.config[s.kind.id()];
    let custom = m.path("proxy/sites/custom");
    let acme_email = settings::text(&app.db, "acmeEmail").await?;
    match s.kind {
        Kind::Nginx => {
            for file in ["nginx.conf", "proxy_params.conf"] {
                // Docker makes a folder where a mounted file is missing.
                let path = m.path(&format!("proxy/{file}"));
                if m.stat(&path).await?.is_some_and(|s| s.is_dir) {
                    m.remove(&path).await?;
                    changed = true;
                }
            }
            let main = nginx::main(&serde_json::from_value(without_nulls(own))?, &s.defaults, s.visitor.uses_proxy_protocol());
            let main_changed = m.write(&m.path("proxy/nginx.conf"), main.clone(), None).await?;
            let params_changed = m.write(&m.path("proxy/proxy_params.conf"), nginx::PARAMS, None).await?;
            if main_changed || params_changed {
                m.write(&m.path(&format!("proxy/sites/{MAIN_TEST}")), main, None).await?;
                stale(&m.row.id, Some(true));
                changed = true;
            }
            changed |= m.write(&m.path("proxy/sites/params/plain.conf"), nginx::PARAMS_PLAIN.clone(), None).await?;
            // The instance's own directives are not for servers organizations brought.
            let shared = if m.row.owner_organization_id.is_none() { settings::text(&app.db, "proxyCustomConfig").await? } else { None };
            changed |= write_or_remove(m, &format!("{custom}/custom.conf"), shared_directives(shared.as_deref())).await?;
            changed |= write_or_remove(m, &format!("{custom}/server.conf"), None).await?;
            changed |= write_or_remove(m, &format!("{custom}/00-real-ip.conf"), nginx::real_ip(&s.visitor)).await?;
            changed |= write_own(m, &custom, &own["files"], s.kind).await?;
            changed |= write_or_remove(m, &m.path("proxy/sites/host-ports/serve.stream"), None).await?;
        }
        Kind::Caddy => {
            m.run(&format!("mkdir -p {} {}", sh(&m.path("proxy/caddy-data")), sh(&m.path("proxy/caddy-config")))).await?.ok()?;
            let staging = settings::is_on(&app.db, "acmeStaging").await?;
            let image = own["container"]["image"].as_str().filter(|i| !i.is_empty()).map_or_else(|| image(s.kind), str::to_owned);
            let main = caddy::main(&serde_json::from_value(without_nulls(own))?, acme_email.as_deref(), staging, &s.visitor, &s.defaults, caddy::logs_upstream(&image));
            changed |= m.write(&m.path("proxy/caddy/Caddyfile"), main, None).await?;
            changed |= write_or_remove(m, &format!("{custom}/extra.caddy"), None).await?;
            changed |= write_own(m, &custom, &own["files"], s.kind).await?;
        }
        _ => {
            m.make_dir(&m.path("proxy/traefik-data")).await?;
            let base = traefik::base(&serde_json::from_value(without_nulls(own))?, &format!("http://{}:80", pages_container(m)), acme_email.is_some(), &s.defaults);
            changed |= m.write(&m.path(&format!("proxy/sites/{TRAEFIK_BASE}")), base, None).await?;
            changed |= write_or_remove(m, &m.path("proxy/sites/_custom.yml"), None).await?;
            if m.write(&m.path("proxy/pages-server/default.conf"), nginx::PAGES_SERVER, None).await? {
                changed = true;
                let _ = docker::exec(&m.docker, &pages_container(m), &["nginx", "-s", "reload"], &[]).await;
            }
            changed |= write_own(m, &m.path("proxy/sites"), &own["files"], s.kind).await?;
        }
    }
    Ok(changed)
}

/// A setting that is null counts as not given.
fn without_nulls(v: &Value) -> Value {
    Value::Object(v.as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>())
}

/* The container */

fn pages_container(m: &Machine) -> String {
    format!("{}-pages", m.proxy_container())
}

/// How the proxy's container has to be.
struct Spec {
    image: String,
    command: Option<Vec<String>>,
    env: Vec<String>,
    /// "80/tcp" with the machine's address and port for it.
    ports: BTreeMap<String, Vec<(Option<String>, String)>>,
    binds: Vec<String>,
}

impl Spec {
    /// Kept on the container: another one means it has to be made again.
    fn hash(&self) -> String {
        let all = json!([self.image, self.command, self.env, self.ports, self.binds]);
        sha256_hex(&all.to_string())[..16].to_owned()
    }

    fn tcp_ports(&self) -> Vec<u16> {
        let mut ports: Vec<u16> = self.ports.iter().filter(|(k, _)| k.ends_with("/tcp")).flat_map(|(_, v)| v.iter().filter_map(|(_, p)| p.parse().ok())).collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    }
}

/// The variable Traefik reads a DNS provider's token from, with the token.
async fn dns_token(app: &App, m: &Machine, s: &State) -> anyhow::Result<Option<(String, String)>> {
    let own = &s.config["traefik"];
    let Some(id) = own["cloudflareAccountId"].as_str().filter(|i| !i.is_empty() && own["acmeChallenge"] == "dns-cloudflare") else { return Ok(None) };
    let owner = match &m.row.owner_organization_id {
        Some(owner) => Some(owner.clone()),
        None => settings::root_organization(&app.db).await?,
    };
    let row: Option<(String, String)> = sqlx::query_as(
        "select a.provider, c.secret from cloudflare_account a join cloudflare_credential c on c.id = a.credential_id where a.id = $1 and a.organization_id = $2 and c.auth_type = 'token'",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(&app.db)
    .await?;
    Ok(row.and_then(|(provider, secret)| Some((provider, app.cipher.decrypt(&secret)?))))
}

async fn spec(app: &App, m: &Machine, s: &State) -> anyhow::Result<Spec> {
    let p = |rest: &str| m.path(rest);
    let host = s.only_here.then(|| "127.0.0.1".to_owned());
    let (http, https) = m.proxy_ports();
    let mut ports = BTreeMap::new();
    let mut open = |inside: String, port: u16| {
        if port > 0 {
            ports.insert(inside, vec![(host.clone(), port.to_string())]);
        }
    };
    let shared = [
        format!("{}:{}:ro", p("proxy/pages"), paths::PAGES),
        format!("{}:{}:ro", p("proxy/sites"), paths::SITES),
        format!("{}:{}:ro", p("letsencrypt"), paths::LETSENCRYPT),
        format!("{}:{}:ro", p("certs"), paths::CERTS),
        format!("{}:{}", p("proxy/logs"), paths::LOGS),
    ];
    let own = &s.config[s.kind.id()];
    let (mut command, mut env, mut binds) = (None, Vec::new(), Vec::new());
    match s.kind {
        Kind::Nginx => {
            let (a, b) = if s.visitor.uses_proxy_protocol() { nginx::PROXY_PROTOCOL_PORTS } else { (80, 443) };
            open(format!("{a}/tcp"), http);
            open(format!("{b}/tcp"), https);
            binds.push(format!("{}:/etc/nginx/nginx.conf:ro", p("proxy/nginx.conf")));
            binds.push(format!("{}:/etc/nginx/serve/proxy_params.conf:ro", p("proxy/proxy_params.conf")));
            binds.extend_from_slice(&shared[..2]);
            binds.push(format!("{}:{}:ro", p("acme"), paths::ACME));
            binds.extend_from_slice(&shared[2..]);
        }
        Kind::Caddy => {
            open("80/tcp".into(), http);
            open("443/tcp".into(), https);
            if own["http3"] == true && https > 0 {
                ports.insert("443/udp".into(), vec![(None, https.to_string())]);
            }
            command = Some(["caddy", "run", "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile"].map(str::to_owned).into());
            binds.push(format!("{}:/etc/caddy:ro", p("proxy/caddy")));
            binds.extend(shared);
            binds.extend([format!("{}:/data", p("proxy/caddy-data")), format!("{}:/config", p("proxy/caddy-config"))]);
        }
        _ => {
            open("80/tcp".into(), http);
            open("443/tcp".into(), https);
            let dns = dns_token(app, m, s).await?;
            let v = &s.visitor;
            let protocol: &[String] = if v.uses_proxy_protocol() { &v.ranges } else { &[] };
            let (email, staging) = (settings::text(&app.db, "acmeEmail").await?, settings::is_on(&app.db, "acmeStaging").await?);
            command = Some(traefik::arguments(
                &serde_json::from_value(without_nulls(own))?,
                email.as_deref(),
                staging,
                &v.header_trusted(),
                protocol,
                dns.as_ref().map(|d| d.0.as_str()),
            ));
            if let Some((provider, token)) = dns {
                let variable = match provider.as_str() {
                    "hetzner" => "HETZNER_API_TOKEN",
                    "digitalocean" => "DO_AUTH_TOKEN",
                    _ => "CF_DNS_API_TOKEN",
                };
                env.push(format!("{variable}={token}"));
            }
            binds.extend(shared);
            binds.push(format!("{}:/data", p("proxy/traefik-data")));
        }
    }
    // What an admin changed about the container.
    let more = &own["container"];
    let list = |key: &str| more[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>();
    let args = list("args");
    if !args.is_empty() {
        command.get_or_insert_with(|| ["nginx", "-g", "daemon off;"].map(str::to_owned).into()).extend(args);
    }
    for e in more["env"].as_array().into_iter().flatten() {
        let value = e["value"].as_str().and_then(|v| app.cipher.decrypt(v)).unwrap_or_default();
        env.push(format!("{}={value}", e["name"].as_str().unwrap_or_default()));
    }
    binds.extend(list("volumes"));
    for port in list("ports") {
        // [address:]port:inside[/udp]
        let (rest, protocol) = port.rsplit_once('/').unwrap_or((&port, "tcp"));
        let mut parts = rest.rsplitn(3, ':');
        if let (Some(inside), Some(outside)) = (parts.next(), parts.next()) {
            ports.entry(format!("{inside}/{protocol}")).or_insert_with(Vec::new).push((parts.next().map(str::to_owned), outside.to_owned()));
        }
    }
    let image = more["image"].as_str().filter(|i| !i.is_empty()).map_or_else(|| image(s.kind), str::to_owned);
    Ok(Spec { image, command, env, ports, binds })
}

/// The container's definition as a compose file would have it, for an admin to read. Values of variables are left out.
pub async fn definition(app: &App, m: &Machine) -> anyhow::Result<Option<String>> {
    let s = state(app, m).await?;
    if s.kind == Kind::None {
        return Ok(None);
    }
    let spec = spec(app, m, &s).await?;
    let q = |v: &str| if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "_./:@=-".contains(c)) { v.to_owned() } else { json!(v).to_string() };
    let mut out = vec!["services:".to_owned(), "  proxy:".into(), format!("    container_name: {}", m.proxy_container()), format!("    image: {}", spec.image)];
    let mut list = |name: &str, all: Vec<String>| {
        if !all.is_empty() {
            out.push(format!("    {name}:"));
            out.extend(all.into_iter().map(|v| format!("      - {v}")));
        }
    };
    list("command", spec.command.iter().flatten().map(|c| q(c)).collect());
    list("environment", spec.env.iter().map(|e| format!("{}=********", e.split('=').next().unwrap_or_default())).collect());
    let port = |(inside, at): (&String, &Vec<(Option<String>, String)>)| {
        let (port, protocol) = inside.split_once('/').unwrap_or((inside, "tcp"));
        let end = if protocol == "udp" { "/udp" } else { "" };
        at.iter().map(|(ip, outside)| q(&format!("{}{outside}:{port}{end}", ip.as_ref().map(|i| format!("{i}:")).unwrap_or_default()))).collect::<Vec<_>>()
    };
    list("ports", spec.ports.iter().flat_map(port).collect());
    list("volumes", spec.binds.iter().map(|b| q(b)).collect());
    list("networks", vec![m.network()]);
    out.push("    restart: unless-stopped".into());
    Ok(Some(out.join("\n")))
}

/// A small nginx of our own beside the proxy: the pages for Traefik, the ways to the machine's ports.
pub async fn small_nginx(m: &Machine, name: &str, kind: &str, network: &str, binds: Vec<String>, command: Option<Vec<String>>) -> anyhow::Result<()> {
    let image = image(Kind::Nginx);
    docker::need_image(&m.docker, &image).await?;
    let body = ContainerCreateBody {
        image: Some(image),
        cmd: command,
        labels: Some(HashMap::from([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), kind.to_owned())])),
        host_config: Some(HostConfig {
            restart_policy: Some(docker::keep_running()),
            network_mode: Some(network.into()),
            binds: Some(binds),
            log_config: Some(docker::log_config("5m", "2")),
            ulimits: Some(vec![bollard::models::ResourcesUlimits { name: Some("nofile".into()), soft: Some(65_536), hard: Some(65_536) }]),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    m.docker.create_container(Some(CreateContainerOptionsBuilder::default().name(name).build()), body).await?;
    m.docker.start_container(name, None).await?;
    Ok(())
}

/// Traefik cannot show files: a small nginx has Serve's pages for it.
async fn ensure_pages(m: &Machine) -> anyhow::Result<()> {
    let name = pages_container(m);
    let info = docker::found(m.docker.inspect_container(&name, None).await)?;
    let current = info.as_ref().is_some_and(|i| i.config.as_ref().and_then(|c| c.image.as_ref()) == Some(&image(Kind::Nginx)));
    if current && (info.is_some_and(|i| i.state.and_then(|s| s.running) == Some(true)) || m.docker.start_container(&name, None).await.is_ok()) {
        return Ok(());
    }
    docker::remove_now(&m.docker, &name).await?;
    let binds = vec![format!("{}:/etc/nginx/conf.d:ro", m.path("proxy/pages-server")), format!("{}:/usr/share/serve-pages:ro", m.path("proxy/pages"))];
    small_nginx(m, &name, "proxy-pages", &m.network(), binds, None).await
}

/// What already uses these ports of the machine, by port. The proxy itself does not count.
pub async fn busy_ports(m: &Machine, ports: &[u16]) -> anyhow::Result<Vec<(u16, String)>> {
    let mut busy: Vec<(u16, String)> = Vec::new();
    let mut mine: HashSet<u16> = HashSet::new();
    let (proxy, pages) = (m.proxy_container(), pages_container(m));
    for c in m.docker.list_containers(Some(ListContainersOptionsBuilder::default().build())).await? {
        let names: Vec<&str> = c.names.iter().flatten().map(|n| n.trim_start_matches('/')).collect();
        let own = names.iter().any(|n| *n == proxy || *n == pages || n.starts_with(&format!("{proxy}-previous")));
        for port in c.ports.iter().flatten().filter_map(|p| p.public_port).filter(|p| ports.contains(p)) {
            if own {
                mine.insert(port);
            } else if !busy.iter().any(|(p, _)| *p == port) {
                busy.push((port, format!("the container {}", names.first().copied().unwrap_or_default())));
            }
        }
    }
    // Inside a container the dashboard sees its own ports only; then nothing more is found.
    let out = m.run("ss -ltnpH 2>/dev/null || ss -ltnH 2>/dev/null || netstat -ltn 2>/dev/null").await.map(|o| o.stdout).unwrap_or_default();
    for line in out.lines() {
        let Some(port) = line.split_whitespace().nth(3).and_then(|a| a.rsplit(':').next()?.parse::<u16>().ok()) else { continue };
        if ports.contains(&port) && !mine.contains(&port) && !busy.iter().any(|(p, _)| *p == port) {
            let program = line.split_once("users:((\"").and_then(|(_, r)| r.split('"').next());
            busy.push((port, program.map_or_else(|| "another program".into(), |p| format!("the program {p}"))));
        }
    }
    Ok(busy)
}

async fn check_ports(m: &Machine, ports: &[u16]) -> anyhow::Result<()> {
    let busy = busy_ports(m, ports).await?;
    let Some((port, who)) = busy.first() else { return Ok(()) };
    let name = &m.row.name;
    match who.strip_prefix("the program ") {
        Some(own @ ("nginx" | "apache2" | "httpd" | "caddy" | "lighttpd")) => Err(refused(format!(
            "Port {port} is already used on {name} by its own {own}. Stop it for good with: sudo systemctl disable --now {own}. Serve's proxy then starts on its own."
        ))),
        _ => Err(refused(format!("Port {port} is already used on {name} (by {who}). Stop it, or choose another port."))),
    }
}

/// Puts the proxy in a network; a proxy that is not there yet is put in all of them when it is made.
pub async fn connect(m: &Machine, network: &str) -> anyhow::Result<()> {
    docker::join(&m.docker, &m.proxy_container(), network).await
}

/// The network only the proxy and cloudflared are in. Without it the proxy works too: it then believes no
/// visitor's address from a tunnel.
pub async fn ensure_tunnel_network(m: &Machine) -> Option<bool> {
    let name = format!("{}-tunnel", m.network());
    let made = async {
        let filters = HashMap::from([("name", vec![name.as_str()])]);
        let list = m.docker.list_networks(Some(ListNetworksOptionsBuilder::default().filters(&filters).build())).await?;
        if list.iter().any(|n| n.name.as_deref() == Some(&name)) {
            return anyhow::Ok(false);
        }
        let labels = HashMap::from([(label::MANAGED.to_owned(), "true".to_owned())]);
        let wanted = NetworkCreateRequest { name: name.clone(), driver: Some("bridge".into()), attachable: Some(true), labels: Some(labels), ..NetworkCreateRequest::default() };
        docker::create_network(&m.docker, wanted, docker::tunnel_subnet).await?;
        Ok(true)
    };
    match made.await {
        Ok(created) => Some(created),
        Err(e) => {
            tracing::warn!("Could not create the {name} network ({e:#}); Cloudflare Tunnel visitors show the tunnel's address until it exists.");
            None
        }
    }
}

async fn create(m: &Machine, s: &State, spec: &Spec, tunnel: bool) -> anyhow::Result<()> {
    docker::need_image(&m.docker, &spec.image).await?;
    let name = m.proxy_container();
    let bindings = spec.ports.iter().map(|(k, v)| {
        let list = v.iter().map(|(ip, port)| PortBinding { host_ip: ip.clone(), host_port: Some(port.clone()) }).collect();
        (k.clone(), Some(list))
    });
    let labels = [(label::MANAGED, "true".to_owned()), (label::KIND, "proxy".into()), (KIND_LABEL, s.kind.id().into()), (SPEC_LABEL, spec.hash())];
    let body = ContainerCreateBody {
        image: Some(spec.image.clone()),
        cmd: spec.command.clone(),
        env: Some(spec.env.clone()),
        labels: Some(labels.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()),
        exposed_ports: Some(spec.ports.keys().cloned().collect()),
        host_config: Some(HostConfig {
            restart_policy: Some(docker::keep_running()),
            network_mode: Some(m.network()),
            port_bindings: Some(bindings.collect()),
            extra_hosts: Some(vec!["host.docker.internal:host-gateway".into()]),
            binds: Some(spec.binds.clone()),
            log_config: Some(docker::log_config("10m", "3")),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    m.docker.create_container(Some(CreateContainerOptionsBuilder::default().name(&name).build()), body).await?;
    stale(&m.row.id, Some(false));
    // Every environment's network, and those of stacks that keep to themselves.
    let all = m.docker.list_networks(None::<bollard::query_parameters::ListNetworksOptions>).await?;
    for n in all {
        let Some(network) = n.name else { continue };
        let has = |l: &str| n.labels.as_ref().is_some_and(|labels| labels.contains_key(l));
        if (network.starts_with("serve-env-") || has("serve.environment") || has("serve.stack-network"))
            && let Err(e) = connect(m, &network).await
        {
            tracing::warn!("The proxy of {} did not join {network}: {e:#}", m.row.name);
        }
    }
    if tunnel {
        connect(m, &format!("{}-tunnel", m.network())).await?;
    }
    m.docker.start_container(&name, None).await?;
    Ok(())
}

/// Another container in the place of the running one, never leaving the server without: the old one is
/// renamed and stopped, and comes back when the new one does not start.
async fn replace(m: &Machine, s: &State, spec: &Spec, tunnel: bool) -> anyhow::Result<()> {
    let name = m.proxy_container();
    let old = render::container(m).await?;
    let parked = format!("{name}-previous-{}", chrono::Utc::now().timestamp_millis());
    if old.is_some() {
        m.docker.rename_container(&name, RenameContainerOptionsBuilder::default().name(&parked).build()).await?;
        let _ = m.docker.stop_container(&parked, Some(StopContainerOptionsBuilder::default().t(5).build())).await;
    }
    let Err(error) = create(m, s, spec, tunnel).await else {
        if old.is_some() {
            docker::remove_now(&m.docker, &parked).await?;
        }
        return Ok(());
    };
    docker::remove_now(&m.docker, &name).await?;
    if let Some(old) = old {
        m.docker.rename_container(&parked, RenameContainerOptionsBuilder::default().name(&name).build()).await?;
        if old.state.and_then(|s| s.running) == Some(true) {
            m.docker.start_container(&name, None).await?;
        }
    }
    let message = format!("{error:#}");
    let lower = message.to_lowercase();
    if lower.contains("port is already allocated") || lower.contains("address already in use") {
        let after = message.split("Bind for").nth(1).unwrap_or(&message);
        let port = after.split(':').find_map(|p| p.split(|c: char| !c.is_ascii_digit()).next().filter(|p| !p.is_empty())).unwrap_or("80/443").to_owned();
        return Err(refused(format!("Port {port} is already used on {} (by another program). Choose another port.", m.row.name)));
    }
    Err(error)
}

/// Whether a container was made in this way, although its label does not say so: that of a proxy made by another version of Serve
/// may be counted differently. To make it again without need would take every site away for a second.
async fn is_made_so(m: &Machine, info: Option<&ContainerInspectResponse>, spec: &Spec) -> bool {
    let Some((config, host)) = info.and_then(|i| Some((i.config.as_ref()?, i.host_config.as_ref()?))) else { return false };
    let Ok(image) = m.docker.inspect_image(&spec.image).await else { return false };
    let of_image = image.config.and_then(|c| c.env).unwrap_or_default();
    let same_env = config.env.iter().flatten().all(|e| spec.env.contains(e) || of_image.contains(e)) && spec.env.iter().all(|e| config.env.iter().flatten().any(|c| c == e));
    let ports: BTreeMap<String, Vec<(Option<String>, String)>> = host
        .port_bindings
        .iter()
        .flatten()
        .map(|(inside, at)| (inside.clone(), at.iter().flatten().map(|b| (b.host_ip.clone().filter(|ip| !ip.is_empty()), b.host_port.clone().unwrap_or_default())).collect()))
        .collect();
    config.image.as_ref() == Some(&spec.image)
        && spec.command.as_ref().is_none_or(|c| config.cmd.as_ref() == Some(c))
        && same_env
        && ports == spec.ports
        && host.binds.as_ref() == Some(&spec.binds)
}

/// Makes or mends the proxy's container of a server. One that was stopped stays stopped.
pub async fn ensure(app: &App, m: &Machine) -> anyhow::Result<()> {
    let s = state(app, m).await?;
    ensure_container(app, m, &s).await?;
    sync_relay(m, &s).await;
    Ok(())
}

async fn ensure_container(app: &App, m: &Machine, s: &State) -> anyhow::Result<()> {
    if s.kind == Kind::None {
        return remove(m).await;
    }
    docker::ensure_network(&m.docker, &m.network()).await?;
    let tunnel = ensure_tunnel_network(m).await.is_some();
    let changed = write_static(app, m, s).await?;
    let info = render::container(m).await?;
    if info.is_some() && tunnel {
        connect(m, &format!("{}-tunnel", m.network())).await?;
    }
    // The tunnel's network may be new: its range counts for who is believed.
    let s = &if s.visitor.tunnel.is_empty() && tunnel { state(app, m).await? } else { s.clone() };
    let spec = spec(app, m, s).await?;
    let labels = info.as_ref().and_then(|i| i.config.as_ref()?.labels.clone()).unwrap_or_default();
    let running = info.as_ref().and_then(|i| i.state.as_ref()?.running) == Some(true);
    let other_kind = info.is_some() && labels.get(KIND_LABEL).map_or("nginx", String::as_str) != s.kind.id();
    let name = m.proxy_container();
    if s.stopped {
        if other_kind {
            return remove(m).await;
        }
        for (name, wait) in [(name, 5), (pages_container(m), 2)] {
            docker::done(m.docker.stop_container(&name, Some(StopContainerOptionsBuilder::default().t(wait).build())).await, &[304, 404])?;
        }
        return Ok(());
    }
    if s.kind == Kind::Traefik {
        ensure_pages(m).await?;
    } else {
        docker::remove_now(&m.docker, &pages_container(m)).await?;
    }
    if info.is_none() {
        check_ports(m, &spec.tcp_ports()).await?;
        return create(m, s, &spec, tunnel).await;
    }
    let is_current = labels.get(SPEC_LABEL) == Some(&spec.hash()) || is_made_so(m, info.as_ref(), &spec).await;
    if other_kind || !is_current {
        check_ports(m, &spec.tcp_ports()).await?;
        docker::need_image(&m.docker, &spec.image).await?;
        return replace(m, s, &spec, tunnel).await;
    }
    if !running {
        if m.docker.start_container(&name, None).await.is_err() {
            check_ports(m, &spec.tcp_ports()).await?;
            docker::remove_now(&m.docker, &name).await?;
            create(m, s, &spec, tunnel).await?;
        }
    } else if changed {
        reload(m, s, &[], None).await?;
    }
    Ok(())
}

pub async fn remove(m: &Machine) -> anyhow::Result<()> {
    for name in [m.proxy_container(), pages_container(m)] {
        docker::remove_now(&m.docker, &name).await?;
    }
    relay::remove(m).await
}

/// The way to the machine's own ports that files of an admin name.
async fn sync_relay(m: &Machine, s: &State) {
    let done = if s.kind == Kind::None || s.stopped { relay::remove(m).await } else { relay::sync(m, s).await };
    if let Err(e) = done {
        tracing::warn!("Host port relay on {}: {e:#}", m.row.name);
    }
}

/* Loading settings */

async fn in_proxy(m: &Machine, command: &[&str]) -> anyhow::Result<(i64, String)> {
    docker::exec(&m.docker, &m.proxy_container(), command, &[]).await
}

/// Whether the proxy answers its own check.
pub async fn healthy(m: &Machine, kind: Kind) -> bool {
    let url = if kind == Kind::Traefik { format!("{TRAEFIK_API}/ping") } else { "http://127.0.0.1/__serve/health".into() };
    kind == Kind::None || in_proxy(m, &["wget", "-q", "-O-", &url]).await.is_ok_and(|(code, _)| code == 0)
}

pub async fn wait_healthy(m: &Machine, kind: Kind, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    loop {
        if healthy(m, kind).await {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

/// Tests the settings and loads them without dropping a connection. `changed`: the files Traefik has to
/// have read; `since`: when its log is read from for errors in them.
async fn reload(m: &Machine, s: &State, changed: &[String], since: Option<Option<String>>) -> anyhow::Result<()> {
    match s.kind {
        Kind::None => Ok(()),
        Kind::Nginx if stale(&m.row.id, None) => {
            let test = format!("{}/{MAIN_TEST}", paths::SITES);
            let (code, out) = in_proxy(m, &["nginx", "-t", "-c", &test]).await?;
            if code != 0 {
                return Err(refused(out.trim().replace(&test, "/etc/nginx/nginx.conf")));
            }
            m.docker.restart_container(&m.proxy_container(), Some(RestartContainerOptionsBuilder::default().t(5).build())).await?;
            stale(&m.row.id, Some(false));
            wait_healthy(m, s.kind, Duration::from_secs(10)).await;
            Ok(())
        }
        Kind::Nginx => match in_proxy(m, &["sh", "-c", "nginx -t 2>&1 && nginx -s reload 2>&1"]).await? {
            (0, _) => Ok(()),
            (_, out) => Err(refused(out.trim())),
        },
        Kind::Caddy => match in_proxy(m, &["caddy", "reload", "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile", "--force"]).await? {
            (0, _) => Ok(()),
            (_, out) => Err(refused(out.trim())),
        },
        Kind::Traefik => {
            let mut wanted = Vec::new();
            for file in changed.iter().filter(|f| f.ends_with(".yml") || f.ends_with(".yaml")) {
                if let Ok(content) = m.read_text(file).await {
                    wanted.extend(routers(&content));
                }
            }
            check_routers(m, &wanted, Duration::from_secs(8)).await?;
            if let Some(since) = since { traefik_errors(m, since.as_deref()).await } else { Ok(()) }
        }
    }
}

struct Router {
    name: String,
    rule: String,
    service: String,
    middlewares: Vec<String>,
}

fn routers(content: &str) -> Vec<Router> {
    let file = crate::compose::yaml::parse_any(content).unwrap_or_default();
    let all = file.get("http").and_then(|h| h["routers"].as_object().cloned()).unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    all.into_iter()
        .map(|(name, r)| Router { name, rule: text(&r["rule"]), service: text(&r["service"]), middlewares: r["middlewares"].as_array().into_iter().flatten().map(text).collect() })
        .collect()
}

/// Waits until Traefik says it uses every router just as its file has it.
async fn check_routers(m: &Machine, wanted: &[Router], limit: Duration) -> anyhow::Result<()> {
    let end = Instant::now() + limit;
    let plain = |v: &Value| v.as_str().unwrap_or_default().trim_end_matches("@file").to_owned();
    let mut problems: Vec<String> = Vec::new();
    loop {
        let url = format!("{TRAEFIK_API}/api/http/routers?per_page=10000");
        if let Ok((0, out)) = in_proxy(m, &["wget", "-q", "-O-", &url]).await {
            let loaded: Vec<Value> = serde_json::from_str(&out).unwrap_or_default();
            problems.clear();
            let mut broken = false;
            for w in wanted {
                let Some(r) = loaded.iter().find(|r| plain(&r["name"]) == w.name) else {
                    problems.push(format!("{}: not loaded", w.name));
                    continue;
                };
                let middlewares: Vec<String> = r["middlewares"].as_array().into_iter().flatten().map(plain).collect();
                let same = |a: &[String]| a.iter().map(|m| m.trim_end_matches("@file")).eq(middlewares.iter().map(String::as_str));
                if r["rule"] != w.rule.as_str() || plain(&r["service"]) != w.service.trim_end_matches("@file") || !same(&w.middlewares) {
                    problems.push(format!("{}: previous version still active", w.name));
                } else if r["status"] != "enabled" {
                    let errors: Vec<&str> = r["error"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    problems.push(format!("{}: {}", w.name, if errors.is_empty() { r["status"].as_str().unwrap_or("disabled").to_owned() } else { errors.join("; ") }));
                    broken = true;
                }
            }
            if problems.is_empty() {
                return Ok(());
            }
            if broken {
                break;
            }
        }
        if Instant::now() > end {
            break;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    let mut lines = vec!["Traefik did not accept the configuration.".to_owned()];
    lines.extend(problems.into_iter().take(5));
    let logs = log_lines(m, 40, 0).await.unwrap_or_default();
    let bad: Vec<String> = logs.into_iter().map(|(_, t)| t).filter(|t| ["error", "cannot", "invalid"].iter().any(|w| t.to_lowercase().contains(w))).collect();
    lines.extend(bad.iter().rev().take(3).rev().map(|t| t.split_once("ERR ").map_or(t.as_str(), |(_, r)| r).trim().to_owned()));
    Err(refused(lines.join("\n")))
}

fn without_colors(text: &str) -> String {
    static COLOR: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new("\x1b\\[[0-9;]*m").expect("the pattern is valid"));
    COLOR.replace_all(text, "").into_owned()
}

/// The proxy's last lines, with their time. `since`: seconds since 1970; 0 for all.
pub async fn log_lines(m: &Machine, tail: usize, since: i32) -> anyhow::Result<Vec<(String, String)>> {
    let options = LogsOptionsBuilder::default().stdout(true).stderr(true).timestamps(true).since(since).tail(&if tail == 0 { "all".into() } else { tail.to_string() }).build();
    let mut parts = m.docker.logs(&m.proxy_container(), Some(options));
    let mut text = String::new();
    while let Some(part) = parts.next().await {
        text += &String::from_utf8_lossy(&part?.into_bytes());
    }
    let split = |l: &str| l.split_once(' ').filter(|(t, _)| t.contains('T')).map_or_else(|| (String::new(), l.to_owned()), |(t, r)| (t.to_owned(), r.to_owned()));
    Ok(without_colors(&text).lines().filter(|l| !l.is_empty()).map(split).collect())
}

/// Errors Traefik wrote about its files after a moment. A broken file keeps the settings before it.
async fn traefik_errors(m: &Machine, since: Option<&str>) -> anyhow::Result<()> {
    tokio::time::sleep(Duration::from_millis(600)).await;
    let from = since.and_then(|s| s.parse::<chrono::DateTime<chrono::Utc>>().ok()).and_then(|t| i32::try_from(t.timestamp()).ok()).unwrap_or(0);
    let bad = |(time, text): &(String, String)| {
        let lower = text.to_lowercase();
        since.is_none_or(|s| time.as_str() > s)
            && (text.contains(" ERR ") || lower.contains("level=error"))
            && ["providername=file", "file provider", "configuration", "unmarshal", "yaml"].iter().any(|w| lower.contains(w))
    };
    let errors: Vec<(String, String)> = log_lines(m, 0, from).await?.into_iter().filter(bad).collect();
    if errors.is_empty() {
        return Ok(());
    }
    let last = errors.iter().rev().take(3).rev().map(|(_, t)| t.split_once(" ERR ").map_or(t.as_str(), |(_, r)| r).to_owned());
    Err(refused(std::iter::once("Traefik could not load the configuration files.".to_owned()).chain(last).collect::<Vec<_>>().join("\n")))
}

/// Writes these files, tests them and loads them; when the proxy refuses, all of them are as before. True
/// when something changed.
async fn apply(m: &Machine, s: &State, files: Vec<(String, Option<String>)>) -> anyhow::Result<bool> {
    let since = if s.kind == Kind::Traefik { Some(log_lines(m, 1, 0).await.unwrap_or_default().pop().map(|(t, _)| t)) } else { None };
    let mut before: Vec<(String, Option<String>)> = Vec::new();
    for (file, content) in files {
        let old = if m.exists(&file).await? { Some(m.read_text(&file).await?) } else { None };
        if old == content {
            continue;
        }
        before.push((file.clone(), old));
        put(m, &file, content).await?;
    }
    if before.is_empty() {
        return Ok(false);
    }
    let running = render::container(m).await?.and_then(|i| i.state?.running) == Some(true);
    if !running {
        return Ok(true);
    }
    let changed: Vec<String> = before.iter().map(|(f, _)| f.clone()).collect();
    let Err(error) = reload(m, s, &changed, since).await else { return Ok(true) };
    for (file, old) in before {
        put(m, &file, old).await?;
    }
    // Caddy may have read a part of it; Traefik reads its files again by itself, which is waited for.
    if s.kind != Kind::Nginx {
        let _ = reload(m, s, &changed, None).await;
    }
    Err(error)
}

async fn put(m: &Machine, file: &str, content: Option<String>) -> anyhow::Result<()> {
    match content {
        // Only its owner reads passwords, and nginx, which starts as root.
        Some(content) => m.write(file, content, None).await.map(drop),
        None => m.remove(file).await,
    }
}

/* What the rest of Serve calls */

/// Writes a service's site on the servers it runs on, or on one of them.
pub async fn sync_service(app: &App, service_id: &str, server_id: Option<&str>) -> anyhow::Result<()> {
    let row: Option<(String, String, Option<Value>)> =
        sqlx::query_as("select environment_id, server_id, distribution from service where id = $1").bind(service_id).fetch_optional(&app.db).await?;
    let servers = match (server_id, &row) {
        (Some(id), _) => vec![id.to_owned()],
        (None, Some((_, own, distribution))) => service_servers(own, distribution.as_ref()),
        (None, None) => vec![LOCAL.into()],
    };
    let mut first = None;
    for (i, id) in servers.iter().enumerate() {
        let done = async {
            let m = app.machine(id).await?;
            let _turn = turn(id).await;
            let s = state(app, &m).await?;
            if s.kind == Kind::None {
                return anyhow::Ok(());
            }
            if let Some((environment, ..)) = &row {
                connect(&m, &format!("serve-env-{environment}")).await?;
            }
            apply(&m, &s, render::service_files(app, &m, &s, service_id).await?).await.map(drop)
        };
        if let Err(e) = done.await {
            // Its own server's trouble is told; an extra one catches up at the next full sync.
            if i == 0 {
                first = Some(e);
            } else {
                tracing::warn!("The site of {service_id} on {id}: {e:#}");
            }
        }
    }
    first.map_or(Ok(()), Err)
}

/// Removes a service's site from a server, or from all it ran on.
pub async fn remove_service(app: &App, service_id: &str, servers: &[String]) -> anyhow::Result<()> {
    for id in servers {
        let m = app.machine(id).await?;
        let _turn = turn(id).await;
        let s = state(app, &m).await?;
        let mut files: Vec<(String, Option<String>)> = [Kind::Nginx, Kind::Caddy, Kind::Traefik].map(|k| (render::site_file(&m, &format!("svc-{service_id}"), k), None)).into();
        files.push((render::auth_file(&m, service_id), None));
        files.push((render::maintenance_file(&m, service_id), None));
        apply(&m, &s, files).await?;
    }
    Ok(())
}

/// All sites of a server; files of services that are gone are removed.
async fn all_sites(app: &App, m: &Machine, s: &State) -> anyhow::Result<Vec<(String, Option<String>)>> {
    let mut files: indexmap::IndexMap<String, Option<String>> = indexmap::IndexMap::new();
    for name in m.list(&m.path("proxy/sites")).await? {
        let ours = [".conf", ".caddy", ".yml"].iter().any(|e| name.ends_with(e));
        if ours && !matches!(name.as_str(), TRAEFIK_BASE | "_custom.yml") && !name.starts_with(OWN) {
            files.insert(m.path(&format!("proxy/sites/{name}")), None);
        }
    }
    let services: Vec<String> = sqlx::query_scalar(
        "select id from service where type in ('app', 'compose') and (server_id = $1 or coalesce(distribution->'extraServerIds', '[]') @> jsonb_build_array($1::text)) order by created_at, id",
    )
    .bind(&m.row.id)
    .fetch_all(&app.db)
    .await?;
    for id in services {
        files.extend(render::service_files(app, m, s, &id).await?);
    }
    if m.is_local() {
        files.insert(render::site_file(m, "_dashboard", s.kind), render::dashboard(app, s).await?);
        files.insert(render::site_file(m, "_status", s.kind), render::status_pages(app, s).await?);
    }
    Ok(files.into_iter().collect())
}

/// Everything on one server as it should be: its container and all its files.
pub async fn sync_server(app: &App, id: &str) -> anyhow::Result<()> {
    let m = app.machine(id).await?;
    ensure(app, &m).await?;
    let _turn = turn(id).await;
    let s = state(app, &m).await?;
    if s.kind == Kind::None {
        return Ok(());
    }
    let changed = write_static(app, &m, &s).await?;
    let applied = apply(&m, &s, all_sites(app, &m, &s).await?).await?;
    if changed && !applied && render::container(&m).await?.and_then(|i| i.state?.running) == Some(true) {
        reload(&m, &s, &[m.path(&format!("proxy/sites/{TRAEFIK_BASE}"))], None).await?;
    }
    sync_relay(&m, &s).await;
    Ok(())
}

/// The same on every server that is set up. This one first: the dashboard is reached through it. One that
/// fails does not stop the others.
pub async fn sync_all(app: &App) -> anyhow::Result<()> {
    let own = sync_server(app, LOCAL).await;
    sync_others(app).await?;
    own
}

pub async fn sync_others(app: &App) -> anyhow::Result<()> {
    let others: Vec<String> = sqlx::query_scalar("select id from server where not is_local and status = 'ready'").fetch_all(&app.db).await?;
    let one = |id: String| async move {
        if let Err(e) = sync_server(app, &id).await {
            tracing::warn!("Proxy sync failed on {id}: {e:#}");
        }
    };
    futures_util::future::join_all(others.into_iter().map(one)).await;
    Ok(())
}

/// Only the dashboard's site, or only the status pages'.
pub async fn sync_own(app: &App, status_pages: bool) -> anyhow::Result<()> {
    let m = app.machine(LOCAL).await?;
    let _turn = turn(LOCAL).await;
    let s = state(app, &m).await?;
    if s.kind == Kind::None {
        return Ok(());
    }
    let (name, content) = if status_pages { ("_status", render::status_pages(app, &s).await?) } else { ("_dashboard", render::dashboard(app, &s).await?) };
    apply(&m, &s, vec![(render::site_file(&m, name, s.kind), content)]).await.map(drop)
}

/// Saves other settings for a server's proxy and applies them. When the proxy refuses, or does not come back,
/// the settings from before are used again.
pub async fn change_settings(app: &App, id: &str, column: &'static str, next: Option<&Value>) -> anyhow::Result<()> {
    let (read, write) = match column {
        "proxy_config" => ("select proxy_config from server where id = $1", "update server set proxy_config = coalesce($2, '{}'::jsonb) where id = $1"),
        "trusted_proxies" => ("select trusted_proxies from server where id = $1", "update server set trusted_proxies = $2 where id = $1"),
        _ => bail!("{column} is not a setting of the proxy"),
    };
    let before: Option<Value> = sqlx::query_scalar(read).bind(id).fetch_one(&app.db).await?;
    sqlx::query(write).bind(id).bind(next).execute(&app.db).await?;
    let applied = async {
        sync_server(app, id).await?;
        let m = app.machine(id).await?;
        let s = state(app, &m).await?;
        if s.stopped || wait_healthy(&m, s.kind, Duration::from_secs(20)).await {
            return Ok(());
        }
        Err(refused("The proxy did not come back healthy with these settings."))
    };
    let Err(error) = applied.await else { return Ok(()) };
    sqlx::query(write).bind(id).bind(before).execute(&app.db).await?;
    if let Err(e) = sync_server(app, id).await {
        tracing::error!("The proxy of {id} with its settings from before: {e:#}");
    }
    Err(error)
}

/// Stops a server's proxy, and it stays stopped; or starts it again.
pub async fn set_stopped(app: &App, id: &str, stopped: bool) -> anyhow::Result<()> {
    let set = "update server set proxy_stopped = $2 where id = $1";
    sqlx::query(set).bind(id).bind(stopped).execute(&app.db).await?;
    let done = if stopped { ensure(app, &*app.machine(id).await?).await } else { sync_server(app, id).await };
    if done.is_err() && !stopped {
        sqlx::query(set).bind(id).bind(true).execute(&app.db).await?;
    }
    done
}

/// Tests the settings that are there and loads them again.
pub async fn reload_now(app: &App, id: &str) -> anyhow::Result<()> {
    let m = app.machine(id).await?;
    let s = state(app, &m).await?;
    reload(&m, &s, &[], None).await
}

/// Every file of a proxy that does not run yet.
pub async fn write_all(app: &App, m: &Machine, s: &State) -> anyhow::Result<()> {
    write_static(app, m, s).await?;
    for (file, content) in all_sites(app, m, s).await? {
        if content.is_some() || m.exists(&file).await? {
            put(m, &file, content).await?;
        }
    }
    Ok(())
}

/// The instance's own directives for every nginx of it. When one refuses, all of them keep what they had.
pub async fn apply_shared(app: &App, text: Option<&str>) -> anyhow::Result<()> {
    let servers: Vec<String> = sqlx::query_scalar(
        "select id from server where owner_organization_id is null and proxy_kind = 'nginx' and (is_local or status = 'ready') order by not is_local, created_at",
    )
    .fetch_all(&app.db)
    .await?;
    let content = shared_directives(text);
    let mut changed: Vec<(Arc<Machine>, State, Option<String>)> = Vec::new();
    let mut failed = None;
    for id in &servers {
        let one = async {
            let m = app.machine(id).await?;
            let _turn = turn(id).await;
            let s = state(app, &m).await?;
            let file = m.path("proxy/sites/custom/custom.conf");
            let before = if m.exists(&file).await? { Some(m.read_text(&file).await?) } else { None };
            if before == content {
                return anyhow::Ok(());
            }
            changed.push((m.clone(), s.clone(), before));
            write_or_remove(&m, &file, content.clone()).await?;
            if running(&m).await? { reload(&m, &s, &[], None).await } else { Ok(()) }
        };
        if let Err(e) = one.await {
            let name = changed.last().map(|(m, ..)| m.row.name.clone()).unwrap_or_default();
            failed = Some(match e.downcast::<Refused>() {
                Ok(Refused(message)) if servers.len() > 1 => refused(format!("{name}: {message}")),
                Ok(e) => e.into(),
                Err(e) => e,
            });
            break;
        }
    }
    let Some(error) = failed else { return Ok(()) };
    for (m, s, before) in changed.into_iter().rev() {
        let _turn = turn(&m.row.id).await;
        let back = async {
            write_or_remove(&m, &m.path("proxy/sites/custom/custom.conf"), before).await?;
            if running(&m).await? { reload(&m, &s, &[], None).await } else { Ok(()) }
        };
        if let Err(e) = back.await {
            tracing::error!("The shared directives of before on {}: {e:#}", m.row.name);
        }
    }
    Err(error)
}

fn shared_directives(text: Option<&str>) -> Option<String> {
    let text = text?.trim();
    (!text.is_empty()).then(|| format!("# Managed by Serve — custom directives from Server → Proxy.\n{text}\n"))
}

async fn running(m: &Machine) -> anyhow::Result<bool> {
    Ok(render::container(m).await?.and_then(|i| i.state?.running) == Some(true))
}

/// The settings that are there, checked by the proxy's own tool: `{ ok, output, state }`.
pub async fn test(app: &App, m: &Machine) -> anyhow::Result<Value> {
    let away = |ok: bool, output: &str| json!({ "ok": ok, "output": output, "state": "unavailable" });
    let answer = |ok: bool, output: &str| json!({ "ok": ok, "output": output, "state": if ok { "ok" } else { "failed" } });
    let s = state(app, m).await?;
    if s.kind == Kind::None {
        return Ok(away(true, "This server runs no Serve proxy."));
    }
    let info = render::container(m).await?;
    let now = info.as_ref().and_then(|i| i.state.as_ref());
    if now.and_then(|s| s.running) != Some(true) {
        let restarting = now.and_then(|s| s.restarting) == Some(true);
        return Ok(away(
            false,
            if s.stopped {
                "The proxy is stopped."
            } else if restarting {
                "The proxy is restarting."
            } else {
                "The proxy is not running."
            },
        ));
    }
    let label = info.as_ref().and_then(|i| i.config.as_ref()?.labels.as_ref()?.get(KIND_LABEL)).map_or("nginx", String::as_str);
    if label != s.kind.id() {
        return Ok(away(false, "The proxy is being replaced."));
    }
    let checked = match s.kind {
        Kind::Traefik => {
            let dir = m.path("proxy/sites");
            let mut wanted = Vec::new();
            for file in m.list(&dir).await?.iter().filter(|f| f.ends_with(".yml") || f.ends_with(".yaml")) {
                wanted.extend(routers(&m.read_text(&format!("{dir}/{file}")).await.unwrap_or_default()));
            }
            check_routers(m, &wanted, Duration::from_secs(3)).await.map(|()| (0, format!("{} routers loaded", wanted.len())))
        }
        Kind::Caddy => in_proxy(m, &["caddy", "validate", "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile"]).await,
        _ => in_proxy(m, &["nginx", "-t"]).await,
    };
    let (ok, output) = match checked {
        Ok((code, output)) => (code == 0, output.trim().to_owned()),
        Err(e) => (false, explain(&e)),
    };
    // What Docker says while a container is replaced is no fault of the settings.
    let lower = output.to_lowercase();
    let passing = ["no such container", "is not running", "oci runtime exec failed", "is restarting", "removal of container", "409", "conflict"];
    Ok(if !ok && passing.iter().any(|w| lower.contains(w)) { away(false, "The proxy is restarting.") } else { answer(ok, &output) })
}

/// The files Serve made for the server's proxy, the newest first: `{ file, kind, serviceId, size, updatedAt }`.
pub async fn site_files(m: &Machine, kind: Kind) -> anyhow::Result<Vec<Value>> {
    if kind == Kind::None {
        return Ok(Vec::new());
    }
    let ext = kind.extension();
    let mut out: Vec<(u8, Value)> = Vec::new();
    let mut add = async |rank: u8, name: String, path: String, what: &str, service: Option<&str>| {
        if let Some(stat) = m.stat(&path).await?.filter(|s| !s.is_dir) {
            let at = stat.modified.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            out.push((rank, json!({ "file": name, "kind": what, "serviceId": service, "size": stat.size, "updatedAt": at })));
        }
        anyhow::Ok(())
    };
    let mains: &[&str] = match kind {
        Kind::Nginx => &["nginx.conf", "proxy_params.conf"],
        Kind::Caddy => &["caddy/Caddyfile"],
        _ => &[],
    };
    for name in mains {
        add(0, format!("main/{name}"), m.path(&format!("proxy/{name}")), "main", None).await?;
    }
    if kind == Kind::Nginx {
        add(3, "custom/custom.conf".into(), m.path("proxy/sites/custom/custom.conf"), "custom", None).await?;
    }
    for f in m.list(&m.path("proxy/sites")).await? {
        let Some(stem) = f.strip_suffix(ext).filter(|_| !f.starts_with(OWN)) else { continue };
        let service = stem.strip_prefix("svc-").filter(|s| !s.is_empty());
        let (rank, what) = match (stem, service) {
            ("_serve", _) => (1, "other"),
            ("_dashboard", _) => (2, "dashboard"),
            (_, Some(_)) => (4, "service"),
            _ => (4, "other"),
        };
        add(rank, f.clone(), m.path(&format!("proxy/sites/{f}")), what, service).await?;
    }
    out.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| y["updatedAt"].as_str().cmp(&x["updatedAt"].as_str())));
    Ok(out.into_iter().map(|(_, v)| v).collect())
}

/// One of those files, by its name in the list.
pub async fn read_site_file(m: &Machine, file: &str) -> anyhow::Result<String> {
    let plain =
        |f: &str| f.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) && [".conf", ".caddy", ".yml", ".yaml"].iter().any(|e| f.len() > e.len() && f.ends_with(e));
    let path = match file.split_once('/') {
        Some(("main", name @ ("nginx.conf" | "proxy_params.conf" | "caddy/Caddyfile"))) => format!("proxy/{name}"),
        Some(("custom", name)) if matches!(name, "custom.conf" | "server.conf" | "extra.caddy") || (name.starts_with(OWN) && plain(name)) => format!("proxy/sites/custom/{name}"),
        None if plain(file) => format!("proxy/sites/{file}"),
        _ => bail!("Invalid file name"),
    };
    m.read_text(&m.path(&path)).await
}

pub async fn restart(app: &App, id: &str) -> anyhow::Result<()> {
    let m = app.machine(id).await?;
    m.docker.restart_container(&m.proxy_container(), Some(RestartContainerOptionsBuilder::default().t(5).build())).await.context("The proxy did not restart")?;
    sync_relay(&m, &state(app, &m).await?).await;
    Ok(())
}

/// Why something failed, for the person who asked: what the proxy said, or what is wrong here.
pub fn explain(e: &anyhow::Error) -> String {
    match (e.downcast_ref::<Refused>(), e.downcast_ref::<bollard::errors::Error>()) {
        (Some(refused), _) => refused.0.clone(),
        (_, Some(e)) => docker::reason(e),
        _ => format!("{e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_files() {
        assert!(is_own_file("a.conf", Kind::Nginx) && is_own_file("a-b_c.1.caddy", Kind::Caddy) && is_own_file("x.yaml", Kind::Traefik));
        assert!(!is_own_file(".conf", Kind::Nginx) && !is_own_file("../a.conf", Kind::Nginx) && !is_own_file("A.conf", Kind::Nginx) && !is_own_file("a.caddy", Kind::Nginx));
    }

    #[test]
    fn routers_of_a_file() {
        let r = routers("# x\n{\"http\":{\"routers\":{\"a\":{\"rule\":\"Host(`x`)\",\"service\":\"s\",\"middlewares\":[\"m\"]}}}}");
        assert_eq!((r[0].name.as_str(), r[0].rule.as_str(), r[0].service.as_str(), r[0].middlewares.as_slice()), ("a", "Host(`x`)", "s", &["m".to_owned()][..]));
        assert_eq!(without_colors("\x1b[90mx\x1b[0m"), "x");
    }
}
