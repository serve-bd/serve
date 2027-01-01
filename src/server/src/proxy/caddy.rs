//! Caddy's files. Caddy gets and renews certificates by itself; one Serve looks after is used where there is one.

use serde::Deserialize;

use super::{Defaults, GENERATED, Host, STAGING, STATIC_FILES, Site, SiteOptions, Upstream, Visitor, bytes, indented, literal, paths};
use crate::common::net::component;

fn tab(lines: &[String]) -> String {
    indented(lines, "\t")
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Main {
    pub email: Option<String>,
    pub log_level: Option<String>,
    pub http3: bool,
    pub read_timeout: Option<i64>,
    pub write_timeout: Option<i64>,
    pub idle_timeout: Option<i64>,
    pub raw_global: Option<String>,
}

/// Whether this Caddy can write the server that answered in its log. Older ones refuse all settings over
/// that line, and one without a version in its name counts as older.
pub fn logs_upstream(image: &str) -> bool {
    let version = image.split(':').skip(1).find_map(|t| {
        let mut parts = t.trim_start_matches('v').split('.');
        let minor = |p: &str| p.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u32>().ok();
        Some((parts.next()?.parse::<u32>().ok()?, minor(parts.next()?)?))
    });
    version.is_some_and(|(major, minor)| major > 2 || (major == 2 && minor >= 8))
}

/// The headers that are safe to believe from the tunnel too.
fn tunnel_safe(v: &Visitor) -> bool {
    matches!(v.header.as_deref(), None | Some("x-forwarded-for" | "cf-connecting-ip" | "proxy-protocol"))
}

/// The tunnel's network when Caddy's own setting leaves it out: names behind a tunnel then read
/// CF-Connecting-IP themselves.
pub fn tunnel_trust(v: &Visitor) -> &[String] {
    if tunnel_safe(v) { &[] } else { &v.tunnel }
}

fn client_ip(v: &Visitor) -> Vec<String> {
    let Some(header) = v.header.as_deref().filter(|_| !v.uses_proxy_protocol()) else {
        if v.tunnel.is_empty() {
            return Vec::new();
        }
        return vec![format!("trusted_proxies static {}", v.tunnel.join(" ")), "client_ip_headers CF-Connecting-IP X-Forwarded-For".into()];
    };
    let trusted = if tunnel_safe(v) { v.all() } else { v.ranges.clone() };
    if trusted.is_empty() {
        return Vec::new();
    }
    let mut out = vec![format!("trusted_proxies static {}", trusted.join(" ")), format!("client_ip_headers {}", v.header_name())];
    if header == "x-forwarded-for" {
        out.push("trusted_proxies_strict".into());
    }
    out
}

/// The Caddyfile.
pub fn main(cfg: &Main, email: Option<&str>, staging: bool, visitor: &Visitor, d: &Defaults, log_upstream: bool) -> String {
    let filled = |t: Option<i64>| t.filter(|t| *t != 0);
    let mut global: Vec<String> = vec!["admin localhost:2019".into(), "grace_period 10s".into()];
    if !d.https_redirect {
        global.push("auto_https disable_redirects".into());
    }
    if let Some(email) = cfg.email.as_deref().filter(|e| !e.is_empty()).or(email.filter(|e| !e.is_empty())) {
        global.push(format!("email {email}"));
    }
    if staging {
        global.push(format!("acme_ca {STAGING}"));
    }
    global.extend(["log {".into(), format!("\tlevel {}", cfg.log_level.as_deref().unwrap_or("INFO")), "}".into()]);
    let mut servers = vec![format!("protocols h1 h2{}", if cfg.http3 { " h3" } else { "" })];
    servers.extend(client_ip(visitor));
    if visitor.uses_proxy_protocol() && !visitor.ranges.is_empty() {
        let inner = ["proxy_protocol {".into(), tab(&[format!("allow {}", visitor.ranges.join(" "))]), "}".into(), "tls".into()];
        servers.extend(["listener_wrappers {".into(), tab(&inner), "}".into()]);
    }
    let timeouts: Vec<String> = [("read_body", cfg.read_timeout), ("write", cfg.write_timeout), ("idle", cfg.idle_timeout)]
        .into_iter()
        .filter_map(|(n, t)| filled(t).map(|t| format!("{n} {t}s")))
        .collect();
    if !timeouts.is_empty() {
        servers.extend(["timeouts {".into(), tab(&timeouts), "}".into()]);
    }
    global.extend(["servers {".into(), tab(&servers), "}".into()]);
    if let Some(raw) = cfg.raw_global.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        global.extend(["# Custom global options".into(), raw.to_owned()]);
    }
    let pages = paths::PAGES;
    let errors = if d.unavailable_page {
        format!(
            "\thandle_errors {{
\t\troot * {pages}
\t\t@notfound expression {{err.status_code}} == 404
\t\thandle @notfound {{
\t\t\trewrite * /not-found.html
\t\t\tfile_server
\t\t}}
\t\thandle {{
\t\t\trewrite * /unavailable.html
\t\t\tfile_server
\t\t}}
\t}}"
        )
    } else {
        format!(
            "\t# Serve's error pages are off: custom files handle errors.
\thandle_errors 404 {{
\t\troot * {pages}
\t\trewrite * /not-found.html
\t\tfile_server
\t}}"
        )
    };
    let catch_all = if d.catch_all {
        let unknown = d.unknown_redirect.as_ref().map_or_else(|| "error 404".into(), |u| format!("redir \"{}\" 302", u.replace('\\', "\\\\").replace('"', "\\\"")));
        format!(
            "# Unknown hosts.
:80 {{
\thandle /__serve/health {{
\t\trespond \"ok\" 200
\t}}
\thandle {{
\t\t{unknown}
\t}}
\timport serve_errors
}}
"
        )
    } else {
        "# Serve's catch-all is off: only the health check answers here.
http://localhost:80, http://127.0.0.1:80 {
\trespond /__serve/health \"ok\" 200
}
"
        .into()
    };
    format!(
        "{GENERATED}
{{
{global}
}}

(serve_log) {{
\tlog {{
\t\toutput file {logs}/access.log {{
\t\t\troll_disabled
\t\t}}
\t\tformat json
\t}}{append}
}}

(serve_errors) {{
{errors}
}}

{catch_all}
import {sites}/*.caddy
import {sites}/custom/*.caddy
",
        sites = paths::SITES,
        global = tab(&global),
        logs = paths::LOGS,
        append = if log_upstream { "\n\tlog_append upstream {http.reverse_proxy.upstream.hostport}" } else { "" },
    )
}

fn header_lines(o: Option<&SiteOptions>, tls: bool) -> Vec<String> {
    let mut out = Vec::new();
    let strict = o.is_some_and(|o| o.security_headers);
    if tls {
        out.push(format!(">Strict-Transport-Security \"max-age=31536000{}\"", if strict { "; includeSubDomains" } else { "" }));
    }
    if strict {
        out.extend([">X-Content-Type-Options \"nosniff\"", ">Referrer-Policy \"strict-origin-when-cross-origin\"", ">X-Frame-Options \"SAMEORIGIN\""].map(str::to_owned));
    }
    out.extend(o.map(|o| o.headers.as_slice()).unwrap_or_default().iter().map(|h| format!(">{} \"{}\"", h.name, h.value)));
    out
}

/// What a site's own settings add for every name.
pub struct Around<'a> {
    pub defaults: &'a Defaults,
    /// Apps get the visitor in X-Real-IP: with trusted proxies, and always for the dashboard.
    pub real_ip: bool,
    /// See `tunnel_trust`.
    pub tunnel_ranges: &'a [String],
    /// Names behind a tunnel answer these only.
    pub tunnel_subnets: &'a [String],
}

fn route(site: &Site, h: &Host, up: Option<&Upstream>, a: &Around) -> Vec<String> {
    let o = site.options.as_ref();
    let list = |f: fn(&SiteOptions) -> &Vec<String>| o.map(|o| f(o).as_slice()).unwrap_or_default();
    let targets = up.map(|u| u.targets.as_slice()).filter(|t| !t.is_empty());
    let mut out: Vec<String> = Vec::new();
    let mut add = |lines: &[String]| out.extend_from_slice(lines);
    let via_tunnel = a.real_ip && h.tunnel && !a.tunnel_ranges.is_empty();
    if via_tunnel {
        let ranges = a.tunnel_ranges.join(" ");
        add(&[
            format!("@serve_via_tunnel remote_ip {ranges}"),
            format!("@serve_not_tunnel not remote_ip {ranges}"),
            "request_header @serve_via_tunnel X-Real-IP {http.request.header.CF-Connecting-IP}".into(),
            "request_header @serve_not_tunnel X-Real-IP {client_ip}".into(),
        ]);
    }
    let deny = list(|o| &o.deny);
    if !deny.is_empty() {
        add(&[format!("@serve_denied client_ip {}", deny.join(" ")), "respond @serve_denied 403".into()]);
    }
    let allow = [h.allow.as_slice(), list(|o| &o.allow)].concat();
    if !allow.is_empty() {
        add(&[format!("@serve_blocked not client_ip {}", allow.join(" ")), "respond @serve_blocked 403".into()]);
    }
    if let Some(m) = &site.maintenance {
        let who = if targets.is_some() && !m.allow.is_empty() { format!("not client_ip {}", m.allow.join(" ")) } else { "path *".into() };
        let page = [
            format!("header Retry-After \"{}\"", m.retry_after),
            "header Cache-Control \"no-store\"".into(),
            format!("root * {}", paths::PAGES),
            format!("rewrite * /{}", m.page),
            "file_server {".into(),
            "\tstatus 503".into(),
            "}".into(),
        ];
        add(&[format!("@serve_maintenance {who}"), "handle @serve_maintenance {".into(), tab(&page), "}".into()]);
    }
    if targets.is_some() {
        for r in o.map(|o| o.redirects.as_slice()).unwrap_or_default() {
            add(&[format!("redir {} {} {}", r.from, r.to, if r.permanent == Some(false) { 307 } else { 308 })]);
        }
    }
    if let Some(size) = o.and_then(|o| o.max_body_size.as_deref()).filter(|s| !s.is_empty()) {
        add(&["request_body {".into(), format!("\tmax_size {}", bytes(size).map_or_else(|| size.to_owned(), |b| b.to_string())), "}".into()]);
    }
    if o.is_none_or(|o| o.gzip != Some(false)) {
        add(&["encode zstd gzip".into()]);
    }
    let headers = header_lines(o, h.https);
    if !headers.is_empty() {
        add(&["header {".into(), tab(&headers), "}".into()]);
    }
    let cors = list(|o| &o.cors_origins);
    if !cors.is_empty() {
        let any = cors.iter().any(|c| c == "*");
        let mut lines = vec![format!(">Access-Control-Allow-Origin \"{}\"", if any { "*" } else { "{http.request.header.Origin}" })];
        lines.extend(
            [
                ">Access-Control-Allow-Methods \"GET, POST, PUT, PATCH, DELETE, OPTIONS\"",
                ">Access-Control-Allow-Headers \"Authorization, Content-Type, Accept, Origin, X-Requested-With\"",
                ">Access-Control-Max-Age \"86400\"",
                ">Vary \"Origin\"",
            ]
            .map(str::to_owned),
        );
        if any {
            add(&["header {".into(), tab(&lines), "}".into()]);
        } else {
            let origins = cors.iter().map(|c| literal(c)).collect::<Vec<_>>().join("|");
            add(&[format!("@serve_cors header_regexp Origin ^({origins})$"), "header @serve_cors {".into(), tab(&lines), "}".into()]);
        }
        add(&["@serve_preflight method OPTIONS".into(), "respond @serve_preflight 204".into()]);
    }
    if let Some(auth) = o.and_then(|o| o.basic_auth.as_ref()) {
        match auth.bcrypt_hash.as_deref().filter(|b| !b.is_empty()) {
            Some(hash) => add(&["basic_auth {".into(), format!("\t{} {hash}", auth.username), "}".into()]),
            // Never open because of it.
            None => add(&["respond \"Password protection must be saved again in Serve for Caddy.\" 503".into()]),
        }
    }
    if let (Some(gate), Some(id), Some(_)) = (&site.gate, &site.service_id, targets) {
        let callback = ["rewrite * /api/gate/callback?{query}".into(), format!("reverse_proxy {gate} {{"), tab(&["header_up Host {upstream_hostport}".into()]), "}".into()];
        let check = [
            format!("uri /api/gate/check?s={}", component(id)),
            "header_up Host {upstream_hostport}".into(),
            "header_up X-Serve-Host {host}".into(),
            "header_up X-Serve-Uri {uri}".into(),
            "header_up Cookie \"__serve_gate={http.request.cookie.__serve_gate}\"".into(),
        ];
        add(&["handle /__serve/gate {".into(), tab(&callback), "}".into(), format!("forward_auth {gate} {{"), tab(&check), "}".into()]);
    }
    if o.is_some_and(|o| o.cache_static) {
        add(&[format!("@serve_static path_regexp \\.({STATIC_FILES})$"), "header @serve_static >Cache-Control \"public, max-age=604800\"".into()]);
    }
    if let Some(own) = o.and_then(|o| o.caddy_directives.as_deref()).map(str::trim).filter(|c| !c.is_empty()) {
        add(&["# Custom directives".into(), own.to_owned()]);
    }
    let (Some(targets), Some(up)) = (targets, up) else {
        add(&[if site.stopped { "error 503" } else { "error 502" }.into()]);
        return out;
    };
    let weighted = up.weights.len() == targets.len() && up.weights.iter().any(|w| *w != 1);
    let policy = match o.map_or("round-robin", SiteOptions::balancing) {
        "sticky" if targets.len() > 1 => "client_ip_hash".into(),
        "least-busy" if targets.len() > 1 => "least_conn".into(),
        _ if weighted => format!("weighted_round_robin {}", up.weights.iter().map(u32::to_string).collect::<Vec<_>>().join(" ")),
        _ => "round_robin".into(),
    };
    let mut proxy: Vec<String> = vec![format!("lb_policy {policy}"), "lb_try_duration 5s".into()];
    if up.remote {
        proxy.extend(["fail_duration 10s".into(), "max_fails 1".into()]);
    }
    let filled = |t: Option<i64>| t.filter(|t| *t != 0);
    let mut transport: Vec<String> = filled(o.and_then(|o| o.connect_timeout)).map(|t| format!("dial_timeout {t}s")).into_iter().collect();
    if let Some(t) = filled(o.and_then(|o| o.read_timeout)) {
        transport.extend([format!("read_timeout {t}s"), format!("write_timeout {t}s")]);
    }
    if !transport.is_empty() {
        proxy.extend(["transport http {".into(), tab(&transport), "}".into()]);
    }
    if o.is_some_and(|o| o.buffering == Some(false)) {
        proxy.push("flush_interval -1".into());
    }
    if o.is_some_and(|o| o.websockets == Some(false)) {
        proxy.extend(["header_up -Upgrade".into(), "header_up -Connection".into()]);
    }
    if !via_tunnel {
        proxy.push("header_up X-Real-IP {client_ip}".into());
    }
    add(&[format!("reverse_proxy {} {{", targets.join(" ")), tab(&proxy), "}".into()]);
    out
}

/// One site's file.
pub fn site(site: &Site, a: &Around) -> String {
    let mut blocks = vec![format!("{GENERATED} {}.", site.title)];
    for h in &site.hosts {
        let mut inner: Vec<String> = vec!["import serve_log".into(), "import serve_errors".into()];
        if let Some(tls) = &h.tls {
            inner.push(format!("tls {} {}", tls.cert, tls.key));
        }
        let mut lines: Vec<String> = Vec::new();
        if h.tunnel && !a.tunnel_subnets.is_empty() {
            lines.extend([format!("@serve_outside not remote_ip {}", a.tunnel_subnets.join(" ")), "respond @serve_outside 403".into()]);
        }
        match h.redirect_to.as_deref().filter(|t| !t.is_empty()) {
            Some(to) => lines.push(format!("redir {}{{uri}} 308", to.strip_suffix('/').unwrap_or(to))),
            None => lines.extend(route(site, h, site.upstreams.iter().find(|u| Some(&u.key) == h.upstream.as_ref()), a)),
        }
        inner.extend(["route {".into(), tab(&lines), "}".into()]);
        let name = &h.hostname;
        let addresses = match (h.https, h.force_https) {
            (false, _) => format!("http://{name}"),
            (true, false) => format!("https://{name}, http://{name}"),
            (true, true) => format!("https://{name}"),
        };
        blocks.push(format!("{addresses} {{\n{}\n}}", tab(&inner)));
        if h.https && h.force_https && a.defaults.https_redirect {
            blocks.push(format!("http://{name} {{\n{}\n}}", tab(&["import serve_log".into(), "redir https://{host}{uri} 308".into()])));
        }
    }
    format!("{}\n", blocks.join("\n\n"))
}
