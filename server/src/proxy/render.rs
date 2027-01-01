//! The proxy's files from what is saved.

use std::collections::{HashMap, HashSet};

use anyhow::Context;
use bollard::query_parameters::{InspectContainerOptions, ListContainersOptionsBuilder};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{Defaults, Host, Kind, Maintenance, Site, SiteOptions, State, Tls, Upstream, caddy, nginx, paths, traefik};
use crate::{
    App,
    common::{crypto::sha256_hex, settings},
    dashboard::{prefer_https, service_servers},
    docker::{self, label},
    machine::{LOCAL, Machine},
    mesh::Mesh,
    variables::vars::compose_alias,
};

/// Seconds a proxy waits for a copy on another server before it tries the next.
const COPY_WAIT: i64 = 2;

#[derive(FromRow)]
struct Service {
    id: String,
    organization_id: String,
    name: String,
    slug: String,
    kind: String,
    status: String,
    server_id: String,
    current_deployment_id: Option<String>,
    runtime: Value,
    distribution: Option<Value>,
    balance: Option<Value>,
    proxy: Option<Value>,
    maintenance: Option<Value>,
}

#[derive(FromRow)]
struct Domain {
    hostname: String,
    port: Option<i32>,
    compose_service: Option<String>,
    redirect_to: Option<String>,
    https: bool,
    force_https: bool,
    certificate_id: Option<String>,
    tunnel_id: Option<String>,
}

#[derive(FromRow)]
pub struct Certificate {
    id: String,
    provider: String,
    domains: Vec<String>,
    status: String,
    cert_path: Option<String>,
    key_path: Option<String>,
    expires_at: Option<DateTime<Utc>>,
}

/// Whether one of a certificate's names, or a wildcard one level up, is this one.
pub fn covers(names: &[String], hostname: &str) -> bool {
    let host = hostname.to_lowercase();
    names.iter().any(|n| {
        let name = n.to_lowercase();
        name == host || name.strip_prefix('*').is_some_and(|rest| host.strip_suffix(rest).is_some_and(|label| !label.is_empty() && !label.contains('.')))
    })
}

/// The certificate for a name: the one chosen for it, else the best that covers it. One browsers trust goes
/// before one only Cloudflare trusts, the name itself before a wildcard, then the one that lasts longest.
fn certificate<'a>(all: &'a [Certificate], hostname: &str, chosen: Option<&str>) -> Option<&'a Certificate> {
    let usable = || all.iter().filter(|c| c.status == "active" && c.cert_path.is_some() && c.key_path.is_some());
    usable().find(|c| Some(c.id.as_str()) == chosen).or_else(|| {
        usable()
            .filter(|c| covers(&c.domains, hostname))
            .max_by_key(|c| (c.provider != "cloudflare-origin", c.domains.iter().any(|d| d.eq_ignore_ascii_case(hostname)), c.expires_at, std::cmp::Reverse(c.id.clone())))
    })
}

fn tls(c: Option<&Certificate>) -> Option<Tls> {
    let c = c?;
    Some(Tls { cert: c.cert_path.clone()?, key: c.key_path.clone()? })
}

/// Lines that name the certificates of a site and how long they last. A renewed one has the same file, so
/// without them the site would look unchanged and the proxy would keep the old one.
fn stamps(all: &[Certificate], used: &[Option<Tls>]) -> Vec<String> {
    let used: HashSet<&str> = used.iter().flatten().map(|t| t.cert.as_str()).collect();
    all.iter()
        .filter(|c| c.cert_path.as_deref().is_some_and(|p| used.contains(p)))
        .map(|c| format!("# Certificate {} valid until {}.", c.id, c.expires_at.map_or_else(|| "unknown".into(), |t| t.to_rfc3339_opts(SecondsFormat::Millis, true))))
        .collect()
}

async fn certificates(app: &App, organization_id: &str, server_id: &str) -> sqlx::Result<Vec<Certificate>> {
    sqlx::query_as("select id, provider, domains, status, cert_path, key_path, expires_at from certificate where organization_id = $1 and server_id = $2 order by id")
        .bind(organization_id)
        .bind(server_id)
        .fetch_all(&app.db)
        .await
}

/// The certificate that a name is served with: its id, and who gave it.
pub async fn best_certificate(app: &App, organization_id: &str, server_id: &str, hostname: &str, chosen: Option<&str>) -> sqlx::Result<Option<(String, String)>> {
    let all = certificates(app, organization_id, server_id).await?;
    Ok(certificate(&all, hostname, chosen).map(|c| (c.id.clone(), c.provider.clone())))
}

/// The containers of an app that take visitors on a server.
async fn containers(m: &Machine, s: &Service) -> anyhow::Result<Vec<String>> {
    let Some(current) = &s.current_deployment_id else { return Ok(Vec::new()) };
    let filters = HashMap::from([("label", vec![format!("{}={}", label::SERVICE, s.id)])]);
    let list = m.docker.list_containers(Some(ListContainersOptionsBuilder::default().filters(&filters).build())).await?;
    let has = |c: &bollard::models::ContainerSummary, key: &str| c.labels.as_ref().and_then(|l| l.get(key).cloned());
    let all: Vec<_> = list.into_iter().filter(|c| has(c, label::KIND).as_deref() != Some("predeploy")).collect();
    let now = |c: &&bollard::models::ContainerSummary| has(c, "serve.deployment").as_ref() == Some(current);
    // Another server may still run the version before.
    let any = !all.iter().any(|c| now(&c)) && m.row.id != s.server_id;
    let mut names: Vec<String> = all.iter().filter(|c| any || now(c)).filter_map(|c| Some(c.names.as_ref()?.first()?.trim_start_matches('/').to_owned())).collect();
    names.sort();
    Ok(names)
}

/// A replica of an app on one of its other servers.
#[derive(Debug, Clone)]
pub struct Copy {
    /// "<server>:<replica>", as in the service's `balance`.
    pub id: String,
    /// The link container here that leads to it. None: it has no private address yet.
    pub host: Option<String>,
    /// The app's version of now runs there, or is on its way: the one before still answers then.
    pub deployed: bool,
    /// Its server shares a private network with the app's own one.
    pub linked: bool,
}

/// None for an app that is not balanced over more servers.
async fn all_copies(app: &App, s: &Service) -> anyhow::Result<Vec<Copy>> {
    let servers = service_servers(&s.server_id, s.distribution.as_ref());
    if s.kind != "app" || s.distribution.as_ref().is_none_or(|d| d["loadBalance"] != true) || servers.len() < 2 {
        return Ok(Vec::new());
    }
    let replicas = s.runtime["replicas"].as_u64().unwrap_or(1).max(1);
    let keys: Vec<String> = servers[1..].iter().flat_map(|x| (1..=replicas).map(move |n| format!("lb:{}:{x}:{n}", s.id))).collect();
    let addresses: Vec<(String, String, String)> = sqlx::query_as("select server_id, key, ip from mesh_address where key = any($1)").bind(keys).fetch_all(&app.db).await?;
    let deployment: Option<(String, Option<Value>)> =
        sqlx::query_as("select status, targets from deployment where id = $1 and service_id = $2").bind(&s.current_deployment_id).bind(&s.id).fetch_optional(&app.db).await?;
    let mesh = Mesh::load(&app.db).await?;
    let mut all = Vec::new();
    for x in &servers[1..] {
        let deployed = deployment.as_ref().is_some_and(|(status, targets)| {
            let on = targets.as_ref().and_then(|t| t.as_array()?.iter().find(|t| t["serverId"] == x.as_str())?["status"].as_str());
            // While it is being deployed the version before still answers there.
            let on_its_way = matches!(status.as_str(), "queued" | "building" | "deploying");
            on == Some("success") || (on_its_way && matches!(on, Some("pending" | "deploying")))
        });
        let linked = mesh.connected(&s.server_id, x);
        for n in 1..=replicas {
            let key = format!("lb:{}:{x}:{n}", s.id);
            let host = addresses.iter().find(|(server, k, _)| server == x && *k == key).map(|(.., ip)| format!("serve-link-{}", ip.replace('.', "-")));
            all.push(Copy { id: format!("{x}:{n}"), host, deployed, linked });
        }
    }
    Ok(all)
}

/// The app's copies on other servers that this server's proxy sends visitors to, by the names of the link
/// containers that lead there.
async fn copies(app: &App, s: &Service, options: Option<&SiteOptions>, here: &str, local: usize) -> anyhow::Result<Vec<String>> {
    let main_ok = s.balance.as_ref().is_none_or(|b| b["main"]["ok"] != false);
    let main_first = options.is_some_and(|o| o.balancing() == "main-first");
    if here != s.server_id || (local > 0 && main_first && main_ok) {
        return Ok(Vec::new());
    }
    let up = |c: &Copy| s.balance.as_ref().is_none_or(|b| b["copies"][&c.id]["ok"] != false);
    let usable: Vec<(String, bool)> = all_copies(app, s).await?.into_iter().filter(|c| c.deployed && c.linked).filter_map(|c| Some((c.host.clone()?, up(&c)))).collect();
    // With nothing else left, those that seem down are tried: a check can be wrong.
    let all = local == 0 && !usable.iter().any(|(_, up)| *up);
    Ok(usable.into_iter().filter(|(_, up)| all || *up).map(|(host, _)| host).collect())
}

/// What the checks of a balanced app need.
pub struct Balanced {
    pub name: String,
    pub is_stopped: bool,
    pub copies: Vec<Copy>,
    /// Its own containers, for "main server first": only then it matters whether they answer.
    pub own: Option<Vec<String>>,
    pub runtime: Value,
    pub state: Value,
}

/// None: it went to another server meanwhile.
pub async fn balanced(app: &App, m: &Machine, service_id: &str) -> anyhow::Result<Option<Balanced>> {
    let row: Option<Service> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{SERVICE} where s.id = $1"))).bind(service_id).fetch_optional(&app.db).await?;
    let Some(s) = row.filter(|s| s.server_id == m.row.id) else { return Ok(None) };
    let options: Option<SiteOptions> = s.proxy.clone().and_then(|p| serde_json::from_value(p).ok());
    let is_stopped = s.status == "stopped";
    let own = match options.filter(|o| o.balancing() == "main-first") {
        Some(_) if is_stopped => Some(Vec::new()),
        Some(_) => Some(containers(m, &s).await?),
        None => None,
    };
    Ok(Some(Balanced { copies: all_copies(app, &s).await?, name: s.name, is_stopped, own, runtime: s.runtime, state: s.balance.unwrap_or_default() }))
}

const SERVICE: &str =
    "select s.id, p.organization_id, s.name, s.slug, s.type as kind, s.status, s.server_id, s.current_deployment_id, s.runtime, s.distribution, s.balance, s.proxy,
  s.maintenance from service s join project p on p.id = s.project_id";

/// What is needed for a service's site on one server.
struct Loaded {
    service: Service,
    domains: Vec<Domain>,
    certificates: Vec<Certificate>,
    options: Option<SiteOptions>,
    containers: Vec<String>,
    maintenance: Option<Maintenance>,
    /// Where the login wall asks.
    gate: Option<String>,
}

/// The app's port, or the stack's service and port, a domain leads to.
fn suffix(kind: &str, runtime: &Value, port: Option<i32>, compose_service: Option<&str>) -> Option<(String, i64)> {
    let port = port.map(i64::from).or(runtime["port"].as_i64()).unwrap_or(80);
    match (kind, compose_service.filter(|c| !c.is_empty())) {
        ("app", _) => Some((port.to_string(), port)),
        ("compose", Some(name)) => Some((format!("{name}_{port}"), port)),
        _ => None,
    }
}

pub fn maintenance_of(service_id: &str, saved: Option<&Value>) -> Option<Maintenance> {
    let m = saved.filter(|m| m["enabled"] == true)?;
    let minutes = m["retryAfterMinutes"].as_f64().filter(|n| *n != 0.0).unwrap_or(10.0);
    let is_range = |v: &&str| v.parse::<ipnet::IpNet>().is_ok() || v.parse::<std::net::IpAddr>().is_ok();
    let allow = m["allow"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(is_range).map(str::to_owned).collect();
    #[allow(clippy::cast_possible_truncation)]
    let retry_after = ((minutes * 60.0).round() as i64).max(60);
    Some(Maintenance { page: format!("maintenance-{service_id}.html"), retry_after, allow })
}

/// The page visitors see during maintenance.
pub fn maintenance_page(saved: &Value) -> String {
    let text = |key: &str, default: &str| {
        let own = saved[key].as_str().unwrap_or_default().trim();
        if own.is_empty() { default.to_owned() } else { own.to_owned() }
    };
    let escaped = nginx::escaped;
    let title = escaped(&text("title", "We'll be back soon"));
    let message = text("message", "We're doing some planned maintenance. Please check back in a few minutes.");
    static GAP: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\n{2,}").expect("the pattern is valid"));
    let paragraphs = GAP.split(&message).map(|p| format!("<p>{}</p>", escaped(p).replace('\n', "<br>"))).collect::<Vec<_>>().join("\n    ");
    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>{title}</title>
<style>
  :root {{ color-scheme: light dark; --bg: #fafafa; --fg: #0a0a0a; --muted: #6b6b6b; --line: #e5e5e5; --dot: #f59e0b; }}
  @media (prefers-color-scheme: dark) {{ :root {{ --bg: #0a0a0a; --fg: #fafafa; --muted: #a3a3a3; --line: #262626; }} }}
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; background: var(--bg); color: var(--fg);
         font: 16px/1.6 ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif; padding: 24px; }}
  main {{ max-width: 460px; text-align: center; }}
  .badge {{ display: inline-flex; align-items: center; gap: 8px; font-size: 13px; color: var(--muted); border: 1px solid var(--line);
           border-radius: 999px; padding: 4px 12px; }}
  .badge i {{ width: 7px; height: 7px; border-radius: 50%; background: var(--dot); }}
  h1 {{ font-size: 28px; line-height: 1.2; margin: 18px 0 10px; letter-spacing: -.02em; }}
  p {{ color: var(--muted); margin: 0 0 10px; }}
</style>
</head>
<body>
  <main>
    <span class="badge"><i></i>Maintenance</span>
    <h1>{title}</h1>
    {paragraphs}
  </main>
</body>
</html>
"##
    )
}

/// Where the dashboard answers, from the proxy next to it.
pub fn dashboard_upstream() -> String {
    std::env::var("SERVE_DASHBOARD_UPSTREAM").unwrap_or_else(|_| "serve:3000".into())
}

/// Where a proxy reaches Serve: the container next to it here, the public address elsewhere.
async fn gate_upstream(app: &App, server_id: &str) -> anyhow::Result<String> {
    if server_id == LOCAL { Ok(format!("http://{}", dashboard_upstream())) } else { Ok(prefer_https(settings::public_base_url(&app.db).await?).await) }
}

async fn load(app: &App, m: &Machine, id: &str) -> anyhow::Result<Option<Loaded>> {
    let service: Option<Service> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{SERVICE} where s.id = $1"))).bind(id).fetch_optional(&app.db).await?;
    let Some(service) = service.filter(|s| s.kind != "database") else { return Ok(None) };
    let domains: Vec<Domain> = sqlx::query_as(
        "select hostname, port, compose_service, redirect_to, https, force_https, certificate_id, tunnel_id from domain where service_id = $1 order by created_at, id",
    )
    .bind(id)
    .fetch_all(&app.db)
    .await?;
    if domains.is_empty() {
        return Ok(None);
    }
    let saved = service.proxy.as_ref().filter(|p| !p.is_null());
    let gated = saved.is_some_and(|p| p["login"] == true || p["guests"].as_array().is_some_and(|g| !g.is_empty()));
    Ok(Some(Loaded {
        certificates: certificates(app, &service.organization_id, &m.row.id).await?,
        options: saved.map(|p| serde_json::from_value(without_nulls(p.clone()))).transpose().context("The service's HTTP options cannot be read")?,
        containers: if service.kind == "app" && service.status != "stopped" { containers(m, &service).await? } else { Vec::new() },
        maintenance: maintenance_of(&service.id, service.maintenance.as_ref()),
        gate: if gated { Some(gate_upstream(app, &m.row.id).await?) } else { None },
        service,
        domains,
    }))
}

/// A setting that is null counts as not given.
fn without_nulls(mut v: Value) -> Value {
    if let Some(map) = v.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    v
}

impl Loaded {
    fn stopped(&self) -> bool {
        self.service.status == "stopped"
    }

    /// www to the plain name or back, when both are its domains.
    fn www_target(&self, hostname: &str) -> Option<String> {
        let bare = hostname.strip_prefix("www.");
        let other = match self.options.as_ref()?.www_redirect.as_deref()? {
            "to-apex" => bare?.to_owned(),
            "none" => return None,
            _ => bare.is_none().then(|| format!("www.{hostname}"))?,
        };
        let target = self.domains.iter().find(|d| d.hostname == other)?;
        Some(format!("{}://{other}", if target.https || target.tunnel_id.is_some() { "https" } else { "http" }))
    }

    fn redirect(&self, d: &Domain) -> Option<String> {
        d.redirect_to.clone().or_else(|| self.www_target(&d.hostname))
    }

    /// Its own containers that take visitors beside `remote` copies.
    fn local(&self, remote: usize) -> &[String] {
        let main_down = self.service.balance.as_ref().is_some_and(|b| b["main"]["ok"] == false);
        let first = self.options.as_ref().is_some_and(|o| o.balancing() == "main-first");
        if remote > 0 && first && main_down { &[] } else { &self.containers }
    }
}

/// Names of nginx's pools. They are shared by all sites: two that would get the same one are told apart by a
/// short hash.
struct Pools(HashMap<String, HashSet<String>>);

impl Pools {
    fn plain(slug: &str, suffix: &str) -> String {
        format!("svc_{slug}_{suffix}").chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect()
    }

    async fn load(app: &App, server_id: &str) -> sqlx::Result<Self> {
        let rows: Vec<(String, String, Value, Option<i32>, Option<String>)> = sqlx::query_as(
            "select s.slug, s.type, s.runtime, d.port, d.compose_service from domain d join service s on s.id = d.service_id
             where s.type in ('app', 'compose') and (s.server_id = $1 or coalesce(s.distribution->'extraServerIds', '[]') @> jsonb_build_array($1::text))",
        )
        .bind(server_id)
        .fetch_all(&app.db)
        .await?;
        let mut names: HashMap<String, HashSet<String>> = HashMap::new();
        for (slug, kind, runtime, port, service) in rows {
            if let Some((suffix, _)) = suffix(&kind, &runtime, port, service.as_deref()) {
                names.entry(Self::plain(&slug, &suffix)).or_default().insert(json!([slug, suffix]).to_string());
            }
        }
        Ok(Self(names))
    }

    fn name(&self, slug: &str, suffix: &str) -> String {
        let (name, raw) = (Self::plain(slug, suffix), json!([slug, suffix]).to_string());
        let shared = self.0.get(&name).is_some_and(|all| all.iter().any(|k| *k != raw));
        if shared { format!("{name}_{}", &sha256_hex(&raw)[..8]) } else { name }
    }
}

async fn nginx_site(app: &App, m: &Machine, state: &State, l: &Loaded) -> anyhow::Result<String> {
    let s = &l.service;
    let pools = Pools::load(app, &m.row.id).await?;
    let (mut used, mut servers): (Vec<nginx::Pool>, Vec<nginx::Server>) = (Vec::new(), Vec::new());
    let visitor = &state.visitor;
    let tunnel_ip = nginx::tunnel_real_ip(visitor);
    let safe_id: String = s.id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    let wall = l.gate.as_ref().and_then(|url| nginx::gate_pool(&format!("serve_gate_{safe_id}"), url));
    let gate = wall.as_ref().map(|(_, host, tls)| nginx::Gate { upstream: format!("serve_gate_{safe_id}"), host: host.clone(), tls: *tls, service_id: s.id.clone() });
    let auth_file = l.options.as_ref().and_then(|o| o.basic_auth.as_ref()).map(|_| format!("{}/auth/{}.htpasswd", paths::SITES, s.id));
    for d in &l.domains {
        let mut upstream = None;
        if let Some((suffix, port)) = suffix(&s.kind, &s.runtime, d.port, d.compose_service.as_deref()).filter(|_| d.redirect_to.is_none() && !l.stopped()) {
            let name = pools.name(&s.slug, &suffix);
            if !used.iter().any(|p| p.name == name) {
                used.push(if s.kind == "app" {
                    let remote = copies(app, s, l.options.as_ref(), &m.row.id, l.containers.len()).await?;
                    nginx::Pool {
                        name: name.clone(),
                        servers: l.local(remote.len()).iter().map(|c| format!("{c}:{port}")).collect(),
                        balancing: Some(l.options.as_ref().map_or("round-robin", SiteOptions::balancing).to_owned()),
                        remote: remote.into_iter().map(|h| nginx::Remote { server: format!("{h}:{port}"), weight: 1 }).collect(),
                    }
                } else {
                    let alias = compose_alias(&s.slug, d.compose_service.as_deref().unwrap_or_default());
                    nginx::Pool { name: name.clone(), servers: vec![format!("{alias}:{port}")], ..nginx::Pool::default() }
                });
            }
            upstream = Some(name);
        }
        let tunnel = d.tunnel_id.is_some();
        servers.push(nginx::Server {
            hostname: d.hostname.clone(),
            upstream,
            redirect_to: l.redirect(d),
            force_https: d.force_https,
            tls: d.https.then(|| tls(certificate(&l.certificates, &d.hostname, d.certificate_id.as_deref()))).flatten(),
            options: l.options.clone(),
            auth_file: auth_file.clone(),
            gate: gate.clone(),
            error_pages: Some(state.defaults.unavailable_page),
            maintenance: l.maintenance.clone(),
            maintenance_var: l.maintenance.as_ref().filter(|m| !m.allow.is_empty()).map(|_| nginx::maintenance_var(&s.id)),
            real_ip: tunnel_ip.clone().filter(|_| tunnel),
            tunnel_var: (tunnel && !visitor.tunnel.is_empty()).then(|| nginx::tunnel_var(&s.id)),
            proxy_protocol: visitor.uses_proxy_protocol(),
            ..nginx::Server::default()
        });
    }
    // The next copy is tried soon when one on another server does not answer.
    if used.iter().any(|p| !p.remote.is_empty()) {
        for server in servers.iter_mut().filter(|s| s.upstream.is_some()) {
            let options = server.options.get_or_insert_default();
            options.connect_timeout = options.connect_timeout.filter(|t| *t != 0).or(Some(COPY_WAIT));
        }
    }
    let mut out = vec![format!("# Managed by Serve — service \"{}\" ({}).", s.name, s.id)];
    out.extend(stamps(&l.certificates, &servers.iter().map(|s| s.tls.clone()).collect::<Vec<_>>()));
    if let Some(maintenance) = l.maintenance.as_ref().filter(|m| !m.allow.is_empty()) {
        out.push(nginx::maintenance_geo(&nginx::maintenance_var(&s.id), &maintenance.allow));
    }
    if servers.iter().any(|s| s.tunnel_var.is_some()) {
        out.push(nginx::tunnel_geo(&nginx::tunnel_var(&s.id), &visitor.tunnel));
    }
    out.extend(used.iter().map(nginx::pool));
    out.extend(wall.map(|(pool, ..)| pool));
    out.extend(servers.iter().map(nginx::Server::blocks));
    Ok(out.join("\n"))
}

/// The site for Caddy and Traefik, with its certificates' lines.
async fn model(app: &App, m: &Machine, l: &Loaded) -> anyhow::Result<(Site, Vec<String>)> {
    let s = &l.service;
    let mut upstreams: Vec<Upstream> = Vec::new();
    let mut hosts = Vec::new();
    for d in &l.domains {
        let mut upstream = None;
        if let Some((_, port)) = suffix(&s.kind, &s.runtime, d.port, d.compose_service.as_deref()).filter(|_| d.redirect_to.is_none() && !l.stopped()) {
            let service = d.compose_service.as_deref().unwrap_or_default();
            let key: String = if s.kind == "app" {
                format!("app-{port}")
            } else {
                format!("{service}-{port}").chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect()
            };
            if !upstreams.iter().any(|u| u.key == key) {
                upstreams.push(if s.kind == "app" {
                    let remote = copies(app, s, l.options.as_ref(), &m.row.id, l.containers.len()).await?;
                    let targets: Vec<String> = l.local(remote.len()).iter().chain(&remote).map(|c| format!("{c}:{port}")).collect();
                    Upstream { key: key.clone(), weights: if remote.is_empty() { Vec::new() } else { vec![1; targets.len()] }, targets, remote: !remote.is_empty() }
                } else {
                    Upstream { key: key.clone(), targets: vec![format!("{}:{port}", compose_alias(&s.slug, service))], ..Upstream::default() }
                });
            }
            upstream = Some(key);
        }
        let https = d.https && d.tunnel_id.is_none();
        hosts.push(Host {
            hostname: d.hostname.clone(),
            upstream,
            redirect_to: l.redirect(d),
            https,
            force_https: d.force_https,
            tunnel: d.tunnel_id.is_some(),
            tls: https.then(|| tls(certificate(&l.certificates, &d.hostname, d.certificate_id.as_deref()))).flatten(),
            allow: Vec::new(),
        });
    }
    let mut options = l.options.clone();
    if upstreams.iter().any(|u| u.remote) {
        let options = options.get_or_insert_default();
        options.connect_timeout = options.connect_timeout.filter(|t| *t != 0).or(Some(COPY_WAIT));
    }
    let lines = stamps(&l.certificates, &hosts.iter().map(|h| h.tls.clone()).collect::<Vec<_>>());
    let site = Site {
        name: format!("svc-{}", s.id),
        title: format!("service \"{}\" ({})", s.name, s.id),
        service_id: Some(s.id.clone()),
        stopped: l.stopped(),
        upstreams,
        hosts,
        options,
        maintenance: l.maintenance.clone(),
        gate: l.gate.clone(),
    };
    Ok((site, lines))
}

async fn render(app: &App, state: &State, site: &Site, lines: &[String]) -> anyhow::Result<String> {
    let head: String = lines.iter().map(|l| format!("{l}\n")).collect();
    let v = &state.visitor;
    if state.kind == Kind::Caddy {
        let own = site.name.starts_with('_');
        let ranges: &[String] = if v.header.is_some() { caddy::tunnel_trust(v) } else { &[] };
        let around = caddy::Around { defaults: &state.defaults, real_ip: v.header.is_some() || own, tunnel_ranges: ranges, tunnel_subnets: &v.tunnel };
        return Ok(head + &caddy::site(site, &around));
    }
    let traefik = &state.config["traefik"];
    let around = traefik::Around {
        resolver: settings::text(&app.db, "acmeEmail").await?.is_some(),
        trusted: &v.header_trusted(),
        defaults: &state.defaults,
        tunnel_subnets: &v.tunnel,
        dns_challenge: traefik["acmeChallenge"] == "dns-cloudflare" && traefik["cloudflareAccountId"].as_str().is_some_and(|i| !i.is_empty()),
    };
    Ok(head + &traefik::site(site, &around))
}

/// The site Serve makes for a service on a server; None without domains.
pub async fn generated(app: &App, m: &Machine, state: &State, service_id: &str) -> anyhow::Result<Option<String>> {
    let Some(l) = load(app, m, service_id).await? else { return Ok(None) };
    if state.kind == Kind::Nginx {
        return nginx_site(app, m, state, &l).await.map(Some);
    }
    let (site, lines) = model(app, m, &l).await?;
    render(app, state, &site, &lines).await.map(Some)
}

/// The files of one service, by path: its site (or the one written by hand), its page during maintenance
/// and its passwords. None: the file goes.
pub async fn service_files(app: &App, m: &Machine, state: &State, service_id: &str) -> anyhow::Result<Vec<(String, Option<String>)>> {
    let row: Option<(Option<Value>, Option<Value>, Option<Value>)> =
        sqlx::query_as("select proxy_custom, maintenance, proxy from service where id = $1").bind(service_id).fetch_optional(&app.db).await?;
    let (custom, maintenance, proxy) = row.unwrap_or_default();
    let own = custom.as_ref().and_then(|c| c[state.kind.id()].as_str()).filter(|c| !c.trim().is_empty());
    let site = match own {
        Some(own) => Some(if own.ends_with('\n') { own.to_owned() } else { format!("{own}\n") }),
        None => generated(app, m, state, service_id).await?,
    };
    let page = maintenance.filter(|x| x["enabled"] == true && site.is_some()).map(|x| maintenance_page(&x));
    let mut files = vec![(site_file(m, &format!("svc-{service_id}"), state.kind), site.clone()), (maintenance_file(m, service_id), page)];
    if state.kind == Kind::Nginx {
        let auth = proxy.as_ref().map(|p| &p["basicAuth"]).filter(|a| a.is_object() && site.is_some());
        files.push((auth_file(m, service_id), auth.map(|a| format!("{}:{}\n", a["username"].as_str().unwrap_or_default(), a["passwordHash"].as_str().unwrap_or_default()))));
    }
    Ok(files)
}

pub fn site_file(m: &Machine, name: &str, kind: Kind) -> String {
    m.path(&format!("proxy/sites/{name}{}", kind.extension()))
}

pub fn maintenance_file(m: &Machine, service_id: &str) -> String {
    m.path(&format!("proxy/pages/maintenance-{service_id}.html"))
}

pub fn auth_file(m: &Machine, service_id: &str) -> String {
    m.path(&format!("proxy/sites/auth/{service_id}.htpasswd"))
}

/// The dashboard's site, for the proxy of this machine.
pub async fn dashboard(app: &App, state: &State) -> anyhow::Result<Option<String>> {
    let keys = ["dashboardDomain", "dashboardHttps", "dashboardTunnelId", "dashboardCertificateId", "dashboardAllowlist", "rootOrganizationId"];
    let s = settings::many(&app.db, &keys.map(str::to_owned)).await?;
    let text = |key: &str| s.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
    let Some(domain) = text("dashboardDomain") else { return Ok(None) };
    let certificates = if let Some(root) = text("rootOrganizationId") { certificates(app, root, LOCAL).await? } else { Vec::new() };
    let tunnel = text("dashboardTunnelId").is_some();
    let https = s.get("dashboardHttps") != Some(&Value::Bool(false));
    let allow: Vec<String> = s.get("dashboardAllowlist").cloned().map(serde_json::from_value).transpose()?.unwrap_or_default();
    let found = tls(certificate(&certificates, domain, text("dashboardCertificateId")));
    let v = &state.visitor;
    if state.kind == Kind::Nginx {
        let tls = found.filter(|_| https);
        let variable = (tunnel && !v.tunnel.is_empty()).then(|| nginx::tunnel_var("dashboard"));
        let pool = nginx::Pool { name: "serve_dashboard".into(), servers: vec![dashboard_upstream()], ..nginx::Pool::default() };
        let mut out = vec!["# Managed by Serve — dashboard.".to_owned()];
        out.extend(stamps(&certificates, std::slice::from_ref(&tls)));
        out.extend(variable.as_ref().map(|name| nginx::tunnel_geo(name, &v.tunnel)));
        out.push(nginx::pool(&pool));
        let server = nginx::Server {
            hostname: domain.into(),
            upstream: Some(pool.name),
            force_https: true,
            tls,
            allow,
            real_ip: nginx::tunnel_real_ip(v).filter(|_| tunnel),
            tunnel_var: variable,
            proxy_protocol: v.uses_proxy_protocol(),
            ..nginx::Server::default()
        };
        out.push(server.blocks());
        return Ok(Some(out.join("\n")));
    }
    let https = https && !tunnel;
    let host = Host { hostname: domain.into(), upstream: Some("dashboard".into()), https, force_https: true, tunnel, tls: found.filter(|_| https), allow, redirect_to: None };
    let lines = stamps(&certificates, std::slice::from_ref(&host.tls));
    let upstreams = vec![Upstream { key: "dashboard".into(), targets: vec![dashboard_upstream()], ..Upstream::default() }];
    let site = Site { name: "_dashboard".into(), title: "dashboard".into(), upstreams, hosts: vec![host], ..Site::default() };
    render(app, state, &site, &lines).await.map(Some)
}

/// The site of status pages with a domain of their own: the dashboard answers for them.
pub async fn status_pages(app: &App, state: &State) -> anyhow::Result<Option<String>> {
    #[derive(FromRow)]
    struct Page {
        domain: String,
        https: bool,
        certificate_id: Option<String>,
        tunnel_id: Option<String>,
        organization_id: String,
    }
    let mut pages: Vec<Page> =
        sqlx::query_as("select domain, https, certificate_id, tunnel_id, organization_id from status_page where domain is not null").fetch_all(&app.db).await?;
    if pages.is_empty() {
        return Ok(None);
    }
    pages.sort_by(|a, b| crate::api::org::by_name(&a.domain, &b.domain));
    let mut all: Vec<Certificate> = Vec::new();
    let mut seen = HashSet::new();
    for p in &pages {
        if seen.insert(&p.organization_id) {
            all.extend(certificates(app, &p.organization_id, LOCAL).await?);
        }
    }
    let found: Vec<Option<Tls>> =
        pages.iter().map(|p| (p.https && p.tunnel_id.is_none()).then(|| tls(certificate(&all, &p.domain, p.certificate_id.as_deref()))).flatten()).collect();
    let lines = stamps(&all, &found);
    if state.kind == Kind::Nginx {
        let pool = nginx::Pool { name: "serve_status".into(), servers: vec![dashboard_upstream()], ..nginx::Pool::default() };
        let mut out = vec!["# Managed by Serve — status pages.".to_owned()];
        out.extend(lines);
        out.push(nginx::pool(&pool));
        out.extend(pages.iter().zip(found).map(|(p, tls)| {
            let proxy_protocol = state.visitor.uses_proxy_protocol();
            nginx::Server { hostname: p.domain.clone(), upstream: Some(pool.name.clone()), force_https: true, tls, proxy_protocol, ..nginx::Server::default() }.blocks()
        }));
        return Ok(Some(out.join("\n")));
    }
    let hosts = pages
        .iter()
        .zip(found)
        .map(|(p, tls)| Host {
            hostname: p.domain.clone(),
            upstream: Some("status".into()),
            https: p.https && p.tunnel_id.is_none(),
            force_https: true,
            tunnel: p.tunnel_id.is_some(),
            tls,
            ..Host::default()
        })
        .collect();
    let upstreams = vec![Upstream { key: "status".into(), targets: vec![dashboard_upstream()], ..Upstream::default() }];
    let site = Site { name: "_status".into(), title: "status pages".into(), upstreams, hosts, ..Site::default() };
    render(app, state, &site, &lines).await.map(Some)
}

/// The services on a server whose domains a certificate covers or is chosen for.
pub async fn users_of_certificate(app: &App, organization_id: &str, server_id: &str, id: &str, names: &[String]) -> sqlx::Result<Vec<String>> {
    let domains: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "select d.service_id, d.hostname, d.certificate_id from domain d join service s on s.id = d.service_id join project p on p.id = s.project_id
         where p.organization_id = $1 and (s.server_id = $2 or coalesce(s.distribution->'extraServerIds', '[]') @> jsonb_build_array($2::text)) order by d.created_at, d.id",
    )
    .bind(organization_id)
    .bind(server_id)
    .fetch_all(&app.db)
    .await?;
    let mut out: Vec<String> = Vec::new();
    for (service, hostname, chosen) in domains {
        if (chosen.as_deref() == Some(id) || covers(names, &hostname)) && !out.contains(&service) {
            out.push(service);
        }
    }
    Ok(out)
}

/// Whether an app has a container on a server that takes visitors.
pub async fn has_targets(app: &App, service_id: &str, server_id: &str) -> anyhow::Result<bool> {
    let service: Option<Service> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{SERVICE} where s.id = $1"))).bind(service_id).fetch_optional(&app.db).await?;
    let Some(service) = service.filter(|s| s.status != "stopped") else { return Ok(false) };
    Ok(!containers(&*app.machine(server_id).await?, &service).await?.is_empty())
}

/// The proxy's container, if it is there.
pub async fn container(m: &Machine) -> Result<Option<bollard::models::ContainerInspectResponse>, bollard::errors::Error> {
    docker::found(m.docker.inspect_container(&m.proxy_container(), None::<InspectContainerOptions>).await)
}

impl Defaults {
    pub fn of(config: &Value, kind: Kind) -> Self {
        Self::read(&config[kind.id()]["defaults"])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_for_names() {
        let list = |n: &[&str]| n.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(covers(&list(&["*.a.test"]), "X.a.test") && covers(&list(&["a.test"]), "A.test"));
        assert!(!covers(&list(&["*.a.test"]), "a.test") && !covers(&list(&["*.a.test"]), "x.y.a.test") && !covers(&list(&["*.a.test"]), "xa.test"));
        let c = |id: &str, provider: &str, names: &[&str], until: i64| Certificate {
            id: id.into(),
            provider: provider.into(),
            domains: list(names),
            status: "active".into(),
            cert_path: Some(format!("/{id}")),
            key_path: Some("/k".into()),
            expires_at: DateTime::from_timestamp(until, 0),
        };
        let all = [
            c("origin", "cloudflare-origin", &["x.a.test"], 99),
            c("wild", "letsencrypt", &["*.a.test"], 50),
            c("own", "letsencrypt", &["x.a.test"], 10),
            c("later", "letsencrypt", &["x.a.test"], 20),
        ];
        let best = |chosen| certificate(&all, "x.a.test", chosen).map(|c| c.id.clone());
        assert_eq!((best(None).as_deref(), best(Some("wild")).as_deref()), (Some("later"), Some("wild")));
        assert_eq!(certificate(&all, "y.a.test", None).unwrap().id, "wild");
        assert!(certificate(&all, "b.test", None).is_none());
        assert_eq!(stamps(&all[2..3], &[tls(Some(&all[2]))]), ["# Certificate own valid until 1970-01-01T00:00:10.000Z."]);
    }

    #[test]
    fn maintenance() {
        assert!(maintenance_of("s", Some(&json!({ "enabled": false }))).is_none());
        let m = maintenance_of("s", Some(&json!({ "enabled": true, "retryAfterMinutes": 0.5, "allow": ["1.2.3.4", "x", "::/0"] }))).unwrap();
        assert_eq!((m.page.as_str(), m.retry_after, m.allow), ("maintenance-s.html", 60, vec!["1.2.3.4".into(), "::/0".into()]));
        assert!(maintenance_page(&json!({ "title": "<b>", "message": "a\nb\n\n\nc" })).contains("<h1>&lt;b&gt;</h1>\n    <p>a<br>b</p>\n    <p>c</p>\n"));
    }
}
