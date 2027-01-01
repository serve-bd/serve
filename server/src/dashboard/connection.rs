//! The whole way of a request to the dashboard, from its name to this process, and what to do where it stops.

use std::{net::SocketAddr, time::Duration};

use anyhow::bail;
use serde_json::{Value, json};

use crate::{
    App,
    cloudflare::tunnels::{self, Tunnel},
    common::settings,
    docker,
    domains::dns::{self, Client, MARK},
    instance::now_iso,
    machine::{LOCAL, Machine},
    proxy::{self, Kind, covers},
};

fn step(id: &str, title: &str, state: &str, summary: impl Into<String>) -> Value {
    json!({ "id": id, "title": title, "state": state, "summary": summary.into() })
}

/// The same step with one more of `detail`, `records`, `command`, `fix` and `link`.
fn with(mut step: Value, key: &str, value: impl Into<Value>) -> Value {
    step[key] = value.into();
    step
}

fn fix(action: &str, label: &str) -> Value {
    json!({ "action": action, "label": label })
}

fn link(href: &str, label: &str) -> Value {
    json!({ "href": href, "label": label })
}

struct Dashboard {
    domain: String,
    https: bool,
    organization_id: Option<String>,
    tunnel: Option<Tunnel>,
    /// It is meant to go through a tunnel, and there is none.
    waits: bool,
}

impl Dashboard {
    async fn load(app: &App) -> anyhow::Result<Self> {
        let s = settings::many(&app.db, &["dashboardDomain", "dashboardTunnelId", "dashboardWantsTunnel", "dashboardHttps", "rootOrganizationId"].map(str::to_owned)).await?;
        let text = |key: &str| s.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
        let id = text("dashboardTunnelId");
        let tunnel = match id {
            Some(id) => Tunnel::find(app, id).await?,
            None => None,
        };
        Ok(Self {
            domain: text("dashboardDomain").unwrap_or_default().into(),
            https: s.get("dashboardHttps").is_none_or(|v| v != false),
            organization_id: text("rootOrganizationId").map(str::to_owned),
            waits: tunnel.is_none() && (id.is_some() || s.get("dashboardWantsTunnel").is_some_and(|v| v == true)),
            tunnel,
        })
    }

    async fn dns(&self, app: &App, ip: Option<&str>) -> Value {
        const TITLE: &str = "DNS";
        let Some(t) = &self.tunnel else { return self.dns_of_address(app, ip).await };
        let name = &self.domain;
        let target = format!("{}.cfargotunnel.com", t.cf_tunnel_id);
        let asked = async {
            let client = Client::of_account(app, &t.cloudflare_account_id).await?;
            let Some(zone) = client.zone_of(name).await? else { return anyhow::Ok(None) };
            let records = client.records(&zone, Some(name), None).await?;
            Ok(Some((zone, records)))
        };
        let (zone, records) = match asked.await {
            Err(e) => return with(step("dns", TITLE, "warn", "Could not read DNS from Cloudflare"), "detail", format!("{e:#}")),
            Ok(None) => {
                let s = step("dns", TITLE, "fail", format!("{name} is not in a zone of the tunnel's Cloudflare account"));
                return with(s, "detail", "Move the domain's DNS to that Cloudflare account, or pick a domain it manages.");
            }
            Ok(Some(found)) => found,
        };
        let leading: Vec<_> = records.iter().filter(|r| matches!(r.kind.as_str(), "A" | "AAAA" | "CNAME")).collect();
        let wanted = json!([{ "type": "CNAME", "name": name, "value": target }]);
        let own = leading.iter().find(|r| r.kind == "CNAME" && r.content == target);
        let s = match (own, leading.first()) {
            (Some(r), _) if r.proxied => return step("dns", TITLE, "ok", format!("CNAME points at the tunnel ({})", zone.name)),
            (Some(_), _) => with(step("dns", TITLE, "fail", "The CNAME is not proxied (grey cloud)"), "detail", "Tunnel records only work when Cloudflare proxies them."),
            (None, Some(r)) => {
                let s = step("dns", TITLE, "fail", format!("{name} has a {} record to {}", r.kind, r.content));
                let why = format!("It must be a proxied CNAME to {target}. Fix DNS replaces records Serve created; remove other records in Cloudflare first.");
                with(with(s, "detail", why), "records", wanted)
            }
            (None, None) => with(step("dns", TITLE, "fail", "No DNS record yet"), "records", wanted),
        };
        with(s, "fix", fix("dns", "Fix DNS"))
    }

    async fn dns_of_address(&self, app: &App, ip: Option<&str>) -> Value {
        const TITLE: &str = "DNS";
        let found = dns::status(app, &self.domain, ip, dns::Expected { organization_id: self.organization_id.as_deref(), ..dns::Expected::default() }).await;
        let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        let (records, origin) = (list(&found["records"]), list(&found["origin"]));
        let hidden = !found["origin"].is_null();
        let wanted = ip.map(|ip| json!([{ "type": "A", "name": self.domain, "value": ip }]));
        let add = |s: Value| match &wanted {
            Some(w) => with(s, "records", w.clone()),
            None => s,
        };
        match found["status"].as_str().unwrap_or_default() {
            "ok" if !origin.is_empty() => step("dns", TITLE, "ok", format!("Proxied by Cloudflare to {origin}")),
            "ok" if !records.is_empty() => step("dns", TITLE, "ok", format!("Points to {records}")),
            "ok" => step("dns", TITLE, "ok", "Resolves"),
            "missing" => add(with(step("dns", TITLE, "fail", "No A record found"), "detail", "Add this record at your DNS provider. Changes can take a few minutes to show.")),
            "proxied" => with(
                step("dns", TITLE, "warn", "Proxied by Cloudflare (orange cloud)"),
                "detail",
                format!(
                    "{records} are Cloudflare addresses, so the real target is hidden. It works when Cloudflare forwards to {} and its SSL mode is Full. Choose Cloudflare Tunnel above for a setup without an open port.",
                    ip.unwrap_or("this server")
                ),
            ),
            "wrong" => {
                let (what, place) = if hidden { ("Cloudflare forwards to", " in Cloudflare") } else { ("Points to", "") };
                add(with(step("dns", TITLE, "fail", format!("{what} {records}")), "detail", format!("Expected {}. Update the A record{place}.", ip.unwrap_or("this server"))))
            }
            _ => {
                let s = with(step("dns", TITLE, "warn", format!("Resolves to {records}")), "detail", "Set this server's public IP in Settings → General so Serve can compare.");
                with(s, "link", link("/servers/local", "Server settings"))
            }
        }
    }

    async fn tunnel(&self, app: &App, t: &Tunnel) -> Value {
        const TITLE: &str = "Cloudflare Tunnel";
        let open = link("/integrations/cloudflare", "Open tunnels");
        let asked = async {
            let status = tunnels::refresh(app, t).await?;
            let said = Tunnel::find(app, &t.id).await?.and_then(|t| t.status_message);
            if status != "healthy" {
                let summary = if matches!(status.as_str(), "down" | "pending") { "The connector is not connected".into() } else { format!("Tunnel is {status}") };
                let s = step("tunnel", TITLE, if status == "degraded" { "warn" } else { "fail" }, summary);
                let detail = said.unwrap_or_else(|| "Serve restarts the connector container automatically. Check its logs if this stays red.".into());
                return anyhow::Ok(with(with(s, "detail", detail), "link", open.clone()));
            }
            let expected = format!("http://{}:80", app.machine(LOCAL).await?.proxy_container());
            let routes = tunnels::routes(app, t).await?;
            let own = routes.iter().find(|r| r["hostname"] == *self.domain).and_then(|r| r["service"].as_str());
            Ok(match own {
                Some(to) if to == expected => step("tunnel", TITLE, "ok", said.unwrap_or_else(|| "Connected and routed to the proxy".into())),
                Some(to) => with(with(step("tunnel", TITLE, "fail", format!("Routes to {to}")), "detail", format!("Expected {expected}.")), "fix", fix("ingress", "Sync routes")),
                None => {
                    let s = step("tunnel", TITLE, "fail", format!("Connected, but {} is not routed", self.domain));
                    with(with(s, "detail", "The tunnel has no route for this domain yet."), "fix", fix("ingress", "Sync routes"))
                }
            })
        };
        asked.await.unwrap_or_else(|e| with(with(step("tunnel", TITLE, "warn", "Could not read the tunnel from Cloudflare"), "detail", format!("{e:#}")), "link", open.clone()))
    }

    /// The name itself, as a visitor asks for it.
    async fn answer(&self, app: &App, m: &Machine) -> anyhow::Result<Value> {
        let secure = self.tunnel.is_some() || self.https;
        let (title, scheme) = if secure { ("HTTPS", "https") } else { ("HTTP", "http") };
        let base = format!("{scheme}://{}", self.domain);
        let missing = self.certificate(app, title).await?;
        let started = std::time::Instant::now();
        let asked = crate::instance::http_direct().get(format!("{base}/api/health")).timeout(Duration::from_secs(8)).send().await;
        let why = match asked {
            Ok(r) if r.status().is_success() => return Ok(step("https", title, "ok", format!("{base} answers in {} ms", started.elapsed().as_millis()))),
            Ok(r) if r.status().is_redirection() => {
                let to = r.headers().get("location").and_then(|l| l.to_str().ok()).unwrap_or("another address").to_owned();
                return Ok(step("https", title, "warn", format!("Redirects ({}) to {to}", r.status().as_u16())));
            }
            Ok(r) => {
                let code = r.status().as_u16();
                let s = step("https", title, "fail", format!("{base} returned HTTP {code}"));
                let hint = match code {
                    502 | 504 => "The proxy could not reach the dashboard. See the step above.",
                    530 | 1033 => "Cloudflare cannot reach the tunnel connector.",
                    404 => "The request reached a server that does not know this domain.",
                    _ => return Ok(missing.unwrap_or(s)),
                };
                return Ok(missing.unwrap_or_else(|| with(s, "detail", hint)));
            }
            Err(e) => e,
        };
        // A server may not reach itself through its public address.
        if self.tunnel.is_none() && missing.is_none() && (why.is_timeout() || why.is_connect()) && through_proxy(&self.domain, secure, m).await {
            let s = step("https", title, "ok", format!("{base} answers through the proxy"));
            return Ok(with(
                s,
                "detail",
                "This server cannot reach its own public address, which is common with cloud hosts, so Serve asked its proxy directly. Visitors from outside are not affected.",
            ));
        }
        let mut deepest: &dyn std::error::Error = &why;
        while let Some(source) = deepest.source() {
            deepest = source;
        }
        let said = deepest.to_string();
        let lower = said.to_lowercase();
        let summary = if why.is_timeout() {
            "No answer within 8 seconds".into()
        } else if lower.contains("certificate") || lower.contains("tls") || lower.contains("handshake") {
            format!("TLS error: {said}")
        } else if lower.contains("lookup") || lower.contains("resolve") || lower.contains("name or service") || lower.contains("no address") {
            "The domain does not resolve yet".into()
        } else if lower.contains("refused") {
            "Connection refused".into()
        } else {
            format!("Request failed ({said})")
        };
        Ok(missing.unwrap_or_else(|| with(step("https", title, "fail", summary), "detail", format!("Requested {base}/api/health."))))
    }

    /// What is wrong with its certificate. This server's proxy serves the dashboard with those of the Root
    /// organization.
    async fn certificate(&self, app: &App, title: &str) -> anyhow::Result<Option<Value>> {
        let Some(organization) = self.organization_id.as_ref().filter(|_| self.tunnel.is_none() && self.https) else { return Ok(None) };
        let all: Vec<(Vec<String>, String, Option<String>)> =
            sqlx::query_as("select domains, status, last_error from certificate where organization_id = $1 and server_id = $2 order by created_at, id")
                .bind(organization)
                .bind(LOCAL)
                .fetch_all(&app.db)
                .await?;
        let s = match all.into_iter().find(|(names, ..)| covers(names, &self.domain)) {
            None => with(step("https", title, "fail", "No certificate yet"), "detail", "Save the domain with HTTPS on and set a Let's Encrypt email below."),
            Some((_, status, why)) if status == "failed" => with(step("https", title, "fail", "Certificate request failed"), "detail", why),
            Some((_, status, _)) if status != "active" => {
                with(step("https", title, "warn", format!("Certificate is {status}")), "detail", "Let's Encrypt usually takes under a minute.")
            }
            Some(_) => return Ok(None),
        };
        Ok(Some(with(s, "link", link("/certificates", "Certificates"))))
    }
}

/// The dashboard's own check asked of the proxy on this machine, under the domain's name and with its certificate
/// checked for that name.
pub async fn through_proxy(domain: &str, secure: bool, m: &Machine) -> bool {
    let (http, https) = m.proxy_ports();
    let port = if secure { 443 } else { 80 };
    // Its container, or its port on this machine when Serve does not run in Docker.
    let mut targets: Vec<SocketAddr> = tokio::net::lookup_host((m.proxy_container(), port)).await.map(Iterator::collect).unwrap_or_default();
    targets.push(([127, 0, 0, 1], if secure { https } else { http }).into());
    for at in targets {
        let Ok(client) = reqwest::Client::builder().resolve(domain, at).redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(4)).build() else { continue };
        let url = format!("{}://{domain}:{}/api/health", if secure { "https" } else { "http" }, at.port());
        if client.get(url).header("host", domain).send().await.is_ok_and(|r| r.status().is_success()) {
            return true;
        }
    }
    false
}

/// The proxy's step, and whether it runs.
async fn of_proxy(app: &App, m: &Machine) -> anyhow::Result<(Value, bool)> {
    const TITLE: &str = "Proxy";
    let open = link("/servers/local/proxy", "Open proxy");
    let fail = |summary: String, detail: &str| with(with(step("proxy", TITLE, "fail", summary), "detail", detail), "link", open.clone());
    let s = proxy::state(app, m).await?;
    if s.kind == Kind::None {
        return Ok((fail("This server has no proxy".into(), "A dashboard domain needs a proxy. Choose nginx, Caddy or Traefik on the Proxy page."), false));
    }
    let label = s.kind.label();
    let runs = proxy::container(m).await?.and_then(|c| c.state?.running) == Some(true);
    if s.stopped || !runs {
        return Ok((fail(if s.stopped { format!("{label} is stopped") } else { format!("{label} is not running") }, "Start it on the Proxy page."), false));
    }
    if !proxy::site_files(m, s.kind).await.unwrap_or_default().iter().any(|f| f["kind"] == "dashboard") {
        let s = step("proxy", TITLE, "fail", format!("{label} has no route for the dashboard"));
        return Ok((with(with(s, "fix", fix("proxy", "Write route")), "link", open), true));
    }
    Ok((step("proxy", TITLE, "ok", format!("{label} is running and routes the domain")), true))
}

/// Whether the proxy reaches this process.
async fn upstream(m: &Machine) -> Value {
    const TITLE: &str = "Dashboard reachable from the proxy";
    const SECONDS: u64 = 4;
    let to = proxy::dashboard_upstream();
    let (host, port) = to.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).unwrap_or((&to, "80"));
    let (url, proxy) = (format!("http://{to}/api/health"), m.proxy_container());
    let seconds = SECONDS.to_string();
    let command = ["wget", "-q", "-T", &seconds, "-O", "/dev/null", &url];
    let asked = tokio::time::timeout(Duration::from_secs(SECONDS + 3), docker::exec(&m.docker, &proxy, &command, &[])).await;
    let (code, said) = match asked {
        Ok(Ok((0, _))) => return step("upstream", TITLE, "ok", format!("The proxy reaches {to}")),
        Ok(Ok((code, said))) => (code, said),
        Ok(Err(e)) => (-1, format!("{e:#}")),
        Err(_) => (-2, "timed out".into()),
    };
    let said = said.trim().lines().last().unwrap_or_default().to_owned();
    let lower = said.to_lowercase();
    let on_host = matches!(host, "host.docker.internal" | "localhost" | "127.0.0.1" | "gateway.docker.internal") || host.parse::<std::net::Ipv4Addr>().is_ok();
    let fail = |summary: String, detail: String| with(step("upstream", TITLE, "fail", summary), "detail", detail);
    if lower.contains("timed out") && on_host {
        let network = docker::found(m.docker.inspect_network(&m.network(), None).await).ok().flatten();
        let subnet = network.and_then(|n| n.ipam?.config?.into_iter().next()?.subnet).unwrap_or_else(|| "<docker network subnet>".into());
        let s = fail(
            format!("Connection to {to} timed out"),
            "The dashboard runs on the host here, and the host firewall blocks Docker containers from reaching it. Allow the proxy's network on the dashboard port once:".into(),
        );
        return with(s, "command", format!("sudo ufw allow from {subnet} to any port {port} proto tcp"));
    }
    if lower.contains("bad address") || lower.contains("resolve") {
        return fail(
            format!("The proxy cannot find {host}"),
            format!("The Serve container must be on the \"{}\" Docker network, or set SERVE_DASHBOARD_UPSTREAM to an address the proxy can reach.", m.network()),
        );
    }
    if lower.contains("refused") {
        return fail(format!("{to} refused the connection"), format!("Nothing listens on port {port}, or it listens only on 127.0.0.1. Serve must listen on all interfaces."));
    }
    if (lower.contains("not found") || lower.contains("exec")) && matches!(code, -1 | 126 | 127) {
        return step("upstream", TITLE, "skip", "This proxy image cannot run the test");
    }
    let s = step("upstream", TITLE, "fail", format!("Could not reach {to}"));
    if said.is_empty() { s } else { with(s, "detail", said) }
}

/// Every step of the way.
pub async fn report(app: &App) -> anyhow::Result<Value> {
    let d = Dashboard::load(app).await?;
    let is_tunnel = d.waits || d.tunnel.is_some();
    let mut out = json!({ "domain": Some(&d.domain).filter(|n| !n.is_empty()), "route": if is_tunnel { "tunnel" } else { "ip" }, "checkedAt": now_iso(), "steps": [] });
    if d.domain.is_empty() {
        return Ok(out);
    }
    let m = app.machine(LOCAL).await?;
    let ip: Option<String> = sqlx::query_scalar("select public_ip from server where id = $1").bind(LOCAL).fetch_optional(&app.db).await?.flatten();
    let ip = match ip.filter(|ip| !ip.is_empty()) {
        Some(ip) => Some(ip),
        None => settings::text(&app.db, "serverIp").await?.filter(|ip| !ip.is_empty()),
    };
    let tunnel = async {
        match &d.tunnel {
            Some(t) => Some(d.tunnel(app, t).await),
            None => None,
        }
    };
    let (name, tunnel, proxy) = tokio::join!(d.dns(app, ip.as_deref()), tunnel, of_proxy(app, &m));
    let (proxy, runs) = proxy?;
    let up = if runs { upstream(&m).await } else { step("upstream", "Dashboard reachable from the proxy", "skip", "Waiting for the proxy") };
    let steps: Vec<Value> = if d.waits {
        let s = step("tunnel", "Cloudflare Tunnel", "fail", "Waiting for a tunnel");
        let why = "The dashboard domain is set to use a Cloudflare Tunnel, but this server has none. Create one in Integrations → Cloudflare and Serve reconnects the domain automatically, or switch the route to Server IP above.";
        vec![with(s, "detail", why), proxy, up]
    } else {
        [Some(name), tunnel, Some(proxy), Some(up), Some(d.answer(app, &m).await?)].into_iter().flatten().collect()
    };
    out["steps"] = steps.into();
    Ok(out)
}

/// The fixes that the steps offer.
pub async fn mend(app: &App, what: &str) -> anyhow::Result<()> {
    let d = Dashboard::load(app).await?;
    if d.domain.is_empty() {
        bail!("Save a dashboard domain first.");
    }
    if what == "proxy" {
        return proxy::sync_own(app, false).await;
    }
    let Some(t) = &d.tunnel else { bail!("The dashboard is not routed through a tunnel.") };
    if what == "ingress" {
        return tunnels::sync_routes(app, &t.id).await;
    }
    let client = Client::of_account(app, &t.cloudflare_account_id).await?;
    let Some(zone) = client.zone_of(&d.domain).await? else { bail!("{} is not in a zone of the tunnel's Cloudflare account.", d.domain) };
    client.point_at_tunnel(&zone, &d.domain, &t.cf_tunnel_id, MARK).await.map(drop)
}
