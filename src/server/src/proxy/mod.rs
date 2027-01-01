//! The reverse proxy of each server: nginx, Caddy or Traefik.

mod apply;
mod caddy;
#[cfg(test)]
pub mod live;
mod nginx;
mod relay;
mod render;
pub mod switch;
mod traefik;

use serde::Deserialize;
use serde_json::Value;

pub use self::{
    apply::{
        Refused, apply_shared, change_settings, cloudflare_ranges, connect, definition, ensure, ensure_tunnel_network, explain, image, is_own_file, log_lines, read_site_file,
        reload_now, remove, remove_service, restart, set_stopped, site_files, state, sync_all, sync_others, sync_own, sync_server, sync_service, test, turn,
    },
    relay::{MOST as MOST_HOST_PORTS, ports as host_ports},
    render::{Copy, balanced, best_certificate, container, covers, dashboard_upstream, has_targets, users_of_certificate},
    switch::{remember, switch},
};

/// The site that Serve makes for a service on a server, for an admin to read.
pub async fn generated_for(app: &crate::App, m: &crate::machine::Machine, service_id: &str) -> anyhow::Result<Option<String>> {
    render::generated(app, m, &state(app, m).await?, service_id).await
}

/* The worker's rounds */

/// Does it on each server that can be reached, side by side. One that fails does not stop the others.
async fn each_server<F: Future<Output = anyhow::Result<()>> + Send>(app: &crate::App, what: impl Fn(String) -> F) -> anyhow::Result<()> {
    let servers = crate::monitoring::reachable(app).await?;
    let done = futures_util::future::join_all(servers.iter().cloned().map(what)).await;
    servers.iter().zip(done).try_for_each(|(id, done)| done.map_err(|e| anyhow::anyhow!("{id}: {e:#}")))
}

/// Docker may start a proxy again on its own, after a crash or a reboot: what leads to the machine's own ports then has to
/// join its new network.
pub async fn sync_relays(app: &crate::App) -> anyhow::Result<()> {
    each_server(app, |id| async move {
        let m = app.machine(&id).await?;
        let s = state(app, &m).await?;
        let has_ports = !host_ports(s.kind, &s.config[s.kind.id()]["files"], s.visitor.uses_proxy_protocol()).is_empty();
        if s.kind == Kind::None || s.stopped || !has_ports { Ok(()) } else { relay::sync(&m, &s).await }
    })
    .await
}

/// Starts a proxy that stopped or is gone, and keeps one that runs in the network of each environment and stack: one that was
/// started by hand after a reboot is in none. Why one cannot run is kept with the server, for the services' issues.
pub async fn mend_all(app: &crate::App) -> anyhow::Result<()> {
    each_server(app, |id| async move {
        let work = async {
            let m = app.machine(&id).await?;
            let runs = container(&m).await?.and_then(|c| c.state?.running) == Some(true);
            if runs { join_all_networks(&m).await } else { ensure(app, &m).await }
        };
        let why = work.await.err().map(|e| explain(&e));
        sqlx::query("update server set proxy_error = $2 where id = $1 and proxy_error is distinct from $2").bind(id).bind(&why).execute(&app.db).await?;
        why.map_or(Ok(()), |e| Err(anyhow::anyhow!(e)))
    })
    .await
}

async fn join_all_networks(m: &crate::machine::Machine) -> anyhow::Result<()> {
    for n in m.docker.list_networks(None).await? {
        let name = n.name.unwrap_or_default();
        let is_ours = n.labels.is_some_and(|l| l.contains_key("serve.environment") || l.contains_key("serve.stack-network"));
        if is_ours || name.starts_with("serve-env-") {
            // One that cannot be joined does not stop the others.
            let _ = connect(m, &name).await;
        }
    }
    Ok(())
}

/// Servers that trust Cloudflare's proxy follow the addresses that it publishes. One that did not take a new list is tried
/// again until it does; a list that cannot be had leaves the last.
pub async fn follow_cloudflare(app: &crate::App) -> anyhow::Result<()> {
    static WAITS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    use std::sync::atomic::Ordering::Relaxed;
    let servers: Vec<String> =
        sqlx::query_scalar("select id from server where trusted_proxies->'cloudflare' = 'true' and (is_local or status = 'ready')").fetch_all(&app.db).await?;
    if servers.is_empty() {
        return Ok(());
    }
    let fetched = fetch_cloudflare(app).await;
    if matches!(fetched, Ok(true)) || WAITS.load(Relaxed) {
        let done = futures_util::future::join_all(servers.iter().map(|id| sync_server(app, id))).await;
        let failed = done.into_iter().find_map(Result::err);
        WAITS.store(failed.is_some(), Relaxed);
        failed.map_or(Ok(()), Err)?;
    }
    fetched.map(drop)
}

/// Whether the published addresses are others than the saved ones. Asked once a day.
async fn fetch_cloudflare(app: &crate::App) -> anyhow::Result<bool> {
    let saved = crate::common::settings::get(&app.db, "cloudflareRanges").await?.unwrap_or_default();
    let at = saved["checkedAt"].as_str().and_then(|t| t.parse::<chrono::DateTime<chrono::Utc>>().ok());
    if at.is_some_and(|t| chrono::Utc::now() - t < chrono::TimeDelta::days(1)) {
        return Ok(false);
    }
    let asked = crate::instance::http().get("https://api.cloudflare.com/client/v4/ips").timeout(std::time::Duration::from_secs(15)).send().await?.error_for_status()?;
    let said: Value = asked.json().await?;
    let list = |key: &str| said["result"][key].as_array().into_iter().flatten().filter_map(|r| r.as_str()).map(str::parse::<ipnet::IpNet>).collect::<Result<Vec<_>, _>>();
    let (v4, v6) = (list("ipv4_cidrs")?, list("ipv6_cidrs")?);
    anyhow::ensure!(said["success"] == true && !v4.is_empty() && !v6.is_empty(), "Cloudflare returned an unexpected list of IP ranges");
    let new: Vec<String> = v4.into_iter().chain(v6).map(|r| r.to_string()).collect();
    let before: std::collections::BTreeSet<String> = cloudflare_ranges(app).await?.into_iter().collect();
    crate::common::settings::save(&app.db, "cloudflareRanges", Some(&serde_json::json!({ "ranges": new, "checkedAt": crate::instance::now_iso() }))).await?;
    Ok(before != new.into_iter().collect())
}

/// Which proxy a server runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Nginx,
    Caddy,
    Traefik,
    /// The server's own, which Serve leaves alone.
    None,
}

impl Kind {
    pub fn read(id: &str) -> Self {
        match id {
            "caddy" => Self::Caddy,
            "traefik" => Self::Traefik,
            "none" => Self::None,
            _ => Self::Nginx,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Nginx => "nginx",
            Self::Caddy => "caddy",
            Self::Traefik => "traefik",
            Self::None => "none",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nginx => "nginx",
            Self::Caddy => "Caddy",
            Self::Traefik => "Traefik",
            Self::None => "No proxy",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Caddy => ".caddy",
            Self::Traefik => ".yml",
            _ => ".conf",
        }
    }
}

/// A server's proxy as it is set now.
#[derive(Debug, Clone)]
pub struct State {
    pub kind: Kind,
    /// The settings of every kind, so switching back brings them back.
    pub config: Value,
    /// Stopped by an admin.
    pub stopped: bool,
    pub visitor: Visitor,
    pub defaults: Defaults,
    /// A proxy of the machine stands in front: the ports answer it alone.
    only_here: bool,
}

impl State {
    /// The same server with another proxy.
    fn as_kind(&self, kind: Kind) -> Self {
        Self { kind, defaults: Defaults::of(&self.config, kind), ..self.clone() }
    }
}

/// Where the proxies see their files.
pub mod paths {
    pub const SITES: &str = "/etc/nginx/serve/sites";
    pub const PAGES: &str = "/etc/nginx/serve/pages";
    pub const ACME: &str = "/var/www/acme";
    pub const LETSENCRYPT: &str = "/etc/letsencrypt";
    pub const CERTS: &str = "/etc/serve/certs";
    pub const LOGS: &str = "/var/log/serve";
}

/// Files a browser may keep for a week.
const STATIC_FILES: &str = "css|js|mjs|map|png|jpe?g|gif|webp|avif|svg|ico|woff2?|ttf|otf|eot|mp4|webm|mp3|wasm";
const GENERATED: &str = "# Generated by Serve — changes are overwritten.";
const STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

/// Where a proxy takes a visitor's address from.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Visitor {
    /// The network only cloudflared shares with the proxy.
    pub tunnel: Vec<String>,
    /// The server's trusted proxies.
    pub ranges: Vec<String>,
    /// The header they send, or proxy-protocol. None: no trusted proxies.
    pub header: Option<String>,
}

impl Visitor {
    fn uses_proxy_protocol(&self) -> bool {
        self.header.as_deref() == Some("proxy-protocol")
    }

    /// Trusted ranges and the tunnel's.
    fn all(&self) -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        for r in self.tunnel.iter().chain(&self.ranges) {
            if !all.contains(r) {
                all.push(r.clone());
            }
        }
        all
    }

    /// Those whose forwarded headers are believed.
    fn header_trusted(&self) -> Vec<String> {
        if self.uses_proxy_protocol() { self.tunnel.clone() } else { self.all() }
    }

    fn header_name(&self) -> &'static str {
        match self.header.as_deref() {
            Some("cf-connecting-ip") => "CF-Connecting-IP",
            Some("x-real-ip") => "X-Real-IP",
            Some("true-client-ip") => "True-Client-IP",
            _ => "X-Forwarded-For",
        }
    }
}

/// What Serve answers on its own; all of it can be turned off for files of one's own.
#[derive(Debug, Clone, PartialEq)]
pub struct Defaults {
    /// The page for names nobody uses.
    pub catch_all: bool,
    /// A redirect in its place.
    pub unknown_redirect: Option<String>,
    /// The page for apps that do not answer.
    pub unavailable_page: bool,
    pub https_redirect: bool,
}

impl Defaults {
    pub fn read(v: &Value) -> Self {
        let on = |key: &str| v[key] != false;
        Self {
            catch_all: on("catchAll"),
            unknown_redirect: v["unknownRedirect"].as_str().and_then(safe_redirect),
            unavailable_page: on("unavailablePage"),
            https_redirect: on("httpsRedirect"),
        }
    }
}

/// Why an address cannot be the redirect for unknown names, or None. It is written into the settings of a
/// proxy, so nothing in it may end a quoted text or start a variable.
pub fn redirect_problem(value: &str) -> Option<&'static str> {
    let good = |b: u8| b.is_ascii_alphanumeric() || b"-._~:/?#[]@!&()*+,=%".contains(&b);
    let lower = value.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));
    let url = url::Url::parse(value).ok();
    match rest {
        _ if value.is_empty() => Some("Enter a URL"),
        _ if value.len() > 2048 => Some("Use at most 2048 characters"),
        None => Some("Use an http:// or https:// URL"),
        Some(rest) if !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[') || !rest.bytes().all(good) => {
            Some("Remove spaces, quotes and the characters \\ { } $ ; < > ` ^ |")
        }
        Some(_) if url.as_ref().is_none_or(|u| u.host_str().is_none_or(str::is_empty)) => Some("Enter a valid URL, like https://example.com"),
        Some(_) if url.is_some_and(|u| !u.username().is_empty() || u.password().is_some()) => Some("Remove the user name and password from the URL"),
        Some(_) => None,
    }
}

fn safe_redirect(value: &str) -> Option<String> {
    redirect_problem(value).is_none().then(|| value.to_owned())
}

/// Files on the proxy's side.
#[derive(Debug, Clone, Deserialize)]
pub struct Tls {
    pub cert: String,
    pub key: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Host {
    pub hostname: String,
    /// Which of the site's upstreams; None for redirects and stopped services.
    pub upstream: Option<String>,
    pub redirect_to: Option<String>,
    /// It wants HTTPS, and the proxy ends it.
    pub https: bool,
    pub force_https: bool,
    /// Through a Cloudflare Tunnel: Cloudflare ends the HTTPS.
    pub tunnel: bool,
    /// A certificate Serve looks after.
    pub tls: Option<Tls>,
    /// Who may visit, beside the site's own list.
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Upstream {
    pub key: String,
    pub targets: Vec<String>,
    /// One for each target, when they differ.
    pub weights: Vec<u32>,
    /// Some are on other servers.
    pub remote: bool,
}

/// The page during maintenance, and who still gets the app.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Maintenance {
    pub page: String,
    pub retry_after: i64,
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Header {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Redirect {
    pub from: String,
    pub to: String,
    pub permanent: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BasicAuth {
    pub username: String,
    pub password_hash: String,
    pub bcrypt_hash: Option<String>,
}

/// A service's own settings for its site.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteOptions {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub redirects: Vec<Redirect>,
    pub headers: Vec<Header>,
    pub cors_origins: Vec<String>,
    pub security_headers: bool,
    pub basic_auth: Option<BasicAuth>,
    pub max_body_size: Option<String>,
    pub gzip: Option<bool>,
    pub websockets: Option<bool>,
    pub buffering: Option<bool>,
    pub cache_static: bool,
    pub connect_timeout: Option<i64>,
    pub read_timeout: Option<i64>,
    pub www_redirect: Option<String>,
    pub balancing: Option<String>,
    pub sticky: Option<bool>,
    pub custom_directives: Option<String>,
    pub caddy_directives: Option<String>,
    pub traefik_middlewares: Option<String>,
}

impl SiteOptions {
    /// How visitors are spread: round-robin, least-busy, sticky or main-first.
    fn balancing(&self) -> &str {
        match self.balancing.as_deref() {
            Some(b) => b,
            None if self.sticky == Some(true) => "sticky",
            None => "round-robin",
        }
    }
}

/// A service with domains, or the dashboard: what Caddy and Traefik are written from.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Site {
    /// svc-<id>, _dashboard or _status.
    pub name: String,
    pub title: String,
    pub service_id: Option<String>,
    pub stopped: bool,
    pub upstreams: Vec<Upstream>,
    pub hosts: Vec<Host>,
    pub options: Option<SiteOptions>,
    pub maintenance: Option<Maintenance>,
    /// Where this proxy asks Serve who may come in, when only people who sign in may.
    pub gate: Option<String>,
}

/// "10m" or "1g" in bytes.
fn bytes(size: &str) -> Option<u64> {
    let size = size.trim().to_lowercase();
    let (number, times) = match size.strip_suffix(['k', 'm', 'g']) {
        Some(n) => (
            n,
            if size.ends_with('k') {
                1 << 10
            } else if size.ends_with('m') {
                1 << 20
            } else {
                1 << 30
            },
        ),
        None => (size.as_str(), 1),
    };
    number.parse::<u64>().ok().map(|n| n * times)
}

/// Text as it is, for a pattern.
fn literal(v: &str) -> String {
    let mut out = String::new();
    for c in v.chars() {
        if ".*+?^${}()|[]\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Each line further in; empty ones stay empty.
fn indented(lines: &[String], pad: &str) -> String {
    lines.join("\n").split('\n').map(|l| if l.is_empty() { String::new() } else { format!("{pad}{l}") }).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;

    use super::*;

    fn read<T: DeserializeOwned>(v: &Value) -> T {
        serde_json::from_value(v.clone()).unwrap()
    }

    fn text(v: &Value) -> Option<&str> {
        v.as_str()
    }

    /// Where two texts part, with some of what is around it.
    fn same(got: &str, wanted: &str, about: &Value) {
        if got != wanted {
            let at = got.bytes().zip(wanted.bytes()).take_while(|(a, b)| a == b).count();
            let cut = |s: &str| String::from_utf8_lossy(&s.as_bytes()[at.saturating_sub(200)..s.len().min(at + 200)]).into_owned();
            panic!("{about}\n--- ours\n{}\n--- wanted\n{}", cut(got), cut(wanted));
        }
    }

    /// What the Node version of Serve made from the same input.
    #[test]
    fn the_same_files_as_node() {
        let f: Value = serde_json::from_str(include_str!("../../tests/proxy.json")).unwrap();
        let cases = |key: &str| f[key].as_array().unwrap().clone();
        for c in cases("nginxMain") {
            same(&nginx::main(&read(&c["options"]), &Defaults::read(&c["defaults"]), c["proxyProtocol"] == true), text(&c["out"]).unwrap(), &c["options"]);
        }
        for c in cases("visitor") {
            let v: Visitor = read(&c["visitor"]);
            assert_eq!((nginx::real_ip(&v).as_deref(), nginx::tunnel_real_ip(&v).as_deref()), (text(&c["realIp"]), text(&c["tunnel"])), "{v:?}");
        }
        for c in cases("nginxSites") {
            same(&read::<nginx::Server>(&c["site"]).blocks(), text(&c["out"]).unwrap(), &c["site"]);
        }
        for c in cases("nginxParts") {
            let got = match text(&c["part"]).unwrap() {
                "pool" => nginx::pool(&read(&c["in"])),
                "tunnelGeo" => nginx::tunnel_geo(&nginx::tunnel_var("a-b"), &read::<Vec<String>>(&c["in"])),
                "maintenanceGeo" => nginx::maintenance_geo(&nginx::maintenance_var("a-b"), &read::<Vec<String>>(&c["in"])),
                "gate" => nginx::gate_pool("g", text(&c["in"]).unwrap()).map(|(b, h, t)| format!("{b}{h} {t}")).unwrap(),
                "params" => nginx::PARAMS.to_owned(),
                "plain" => nginx::PARAMS_PLAIN.clone(),
                "pagesServer" => nginx::PAGES_SERVER.to_owned(),
                part => {
                    let icon = text(&c["in"]["icon"]);
                    nginx::error_pages(text(&c["in"]["name"]).unwrap(), icon).into_iter().find(|(name, _)| *name == part).unwrap().1
                }
            };
            same(&got, text(&c["out"]).unwrap(), &c["part"]);
        }
        for c in cases("caddyMain") {
            let got = caddy::main(&read(&c["options"]), text(&c["email"]), c["staging"] == true, &read(&c["visitor"]), &Defaults::read(&c["defaults"]), c["log"] == true);
            same(&got, text(&c["out"]).unwrap(), &c["options"]);
        }
        for c in cases("sites") {
            let (site, defaults): (Site, _) = (read(&c["site"]), Defaults::read(&c["defaults"]));
            let list = |key: &str| read::<Vec<String>>(&c[key]);
            let (ranges, subnets, trusted) = (list("tunnelRanges"), list("tunnelSubnets"), list("trusted"));
            let around = caddy::Around { defaults: &defaults, real_ip: c["realIp"] == true, tunnel_ranges: &ranges, tunnel_subnets: &subnets };
            same(&caddy::site(&site, &around), text(&c["caddy"]).unwrap(), &c["site"]);
            let around = traefik::Around { resolver: c["resolver"] == true, trusted: &trusted, defaults: &defaults, tunnel_subnets: &subnets, dns_challenge: c["dns"] == true };
            let got = traefik::site(&site, &around);
            let (first, rest) = got.split_once('\n').unwrap();
            assert_eq!(first, text(&c["traefikTitle"]).unwrap());
            assert_eq!(serde_json::from_str::<Value>(if rest.is_empty() { "null" } else { rest }).unwrap(), c["traefik"], "{}", c["site"]);
        }
        for c in cases("traefikMain") {
            let (o, d): (traefik::Main, _) = (read(&c["options"]), Defaults::read(&c["defaults"]));
            let list = |key: &str| read::<Vec<String>>(&c[key]);
            assert_eq!(json!(traefik::arguments(&o, text(&c["email"]), c["staging"] == true, &list("trusted"), &list("proxyProtocol"), text(&c["dns"]))), c["arguments"]);
            let got = traefik::base(&o, "http://pages:80", c["resolver"] == true, &d);
            assert_eq!(serde_json::from_str::<Value>(got.split_once('\n').unwrap().1).unwrap(), c["base"]);
        }
        for c in cases("redirects") {
            assert_eq!(redirect_problem(text(&c["in"]).unwrap()), text(&c["out"]), "{}", c["in"]);
        }
        for c in cases("caddyVersions") {
            assert_eq!(caddy::logs_upstream(text(&c["in"]).unwrap()), c["out"] == true, "{}", c["in"]);
        }
    }

    use serde_json::json;
}
