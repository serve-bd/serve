//! nginx's files, letter for letter as the Node version of Serve wrote them: an update changes none.

use std::sync::LazyLock;

use serde::Deserialize;
use url::Url;

use super::{Defaults, Maintenance, STATIC_FILES, SiteOptions, Tls, Visitor, indented, literal, paths};
use crate::common::net::component;

/// Ports in the container for connections with PROXY protocol; the server's ports lead there. 80 and 443
/// stay plain for tunnels and the proxy's own checks.
pub const PROXY_PROTOCOL_PORTS: (u16, u16) = (81, 444);
pub const PLAIN_PARAMS: &str = "/etc/nginx/serve/sites/params/plain.conf";

pub const PARAMS: &str = "# Managed by Serve.
proxy_set_header Host $host;
proxy_set_header X-Real-IP $remote_addr;
proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
proxy_set_header X-Forwarded-Proto $serve_forwarded_proto;
proxy_set_header X-Forwarded-Host $host;
proxy_set_header X-Forwarded-Port $server_port;
proxy_set_header Upgrade $http_upgrade;
proxy_set_header Connection $connection_upgrade;
";

/// The same without WebSockets.
pub static PARAMS_PLAIN: LazyLock<String> = LazyLock::new(|| PARAMS.split('\n').filter(|l| !l.contains("Upgrade") && !l.contains("Connection")).collect::<Vec<_>>().join("\n"));

/// The settings of the small nginx that shows pages for Traefik, which cannot.
pub const PAGES_SERVER: &str = r#"# Managed by Serve — error pages for Traefik.
server {
    listen 80 default_server;
    server_name _;
    root /usr/share/serve-pages;

    location = /__serve/health {
        access_log off;
        return 200 "ok";
    }
    location = /__unavailable {
        return 503;
    }
    # Maintenance pages of services, by service id (Traefik rewrites the path to this).
    location ~ "^/__maintenance/([A-Za-z0-9_-]+)$" {
        set $serve_mt_page /maintenance-$1.html;
        error_page 503 $serve_mt_page;
        return 503;
    }
    location ~ "^/maintenance-[A-Za-z0-9_-]+\.html$" { internal; }
    location = /not-found.html { internal; }
    location = /unavailable.html { internal; }
    location / {
        return 404;
    }
    error_page 404 /not-found.html;
    error_page 502 503 504 /unavailable.html;
}
"#;

/// Where nginx takes the visitor's address from. Without trusted proxies: from tunnel traffic only.
/// X-Forwarded-For is read from the right, so the visitor is the last address no trusted proxy added.
pub fn real_ip(v: &Visitor) -> Option<String> {
    let from = |list: &[String]| list.iter().map(|s| format!("set_real_ip_from {s};")).collect::<Vec<_>>().join("\n");
    let Some(header) = v.header.as_deref() else {
        return (!v.tunnel.is_empty()).then(|| {
            format!(
                "# Managed by Serve — visitor IPs for Cloudflare Tunnel traffic (only cloudflared shares this network with the proxy).\n{}\nreal_ip_header CF-Connecting-IP;\n",
                from(&v.tunnel)
            )
        });
    };
    let safe = matches!(header, "x-forwarded-for" | "cf-connecting-ip");
    let trusted = if safe { v.all() } else { v.ranges.clone() };
    (!trusted.is_empty()).then(|| {
        format!(
            "# Managed by Serve — visitor IPs from the trusted proxies of this server{}.\n{}\nreal_ip_header {};\n{}",
            if safe { " and Cloudflare Tunnel traffic" } else { "" },
            from(&trusted),
            if v.uses_proxy_protocol() { "proxy_protocol" } else { v.header_name() },
            if header == "x-forwarded-for" { "real_ip_recursive on;\n" } else { "" }
        )
    })
}

/// For names behind a tunnel while trusted proxies are on: they go on believing cloudflared alone. A
/// visitor can send any other header through Cloudflare.
pub fn tunnel_real_ip(v: &Visitor) -> Option<String> {
    v.header.as_ref().filter(|_| !v.tunnel.is_empty())?;
    let mut lines: Vec<String> = v.tunnel.iter().map(|s| format!("    set_real_ip_from {s};")).collect();
    lines.extend(["    real_ip_header CF-Connecting-IP;".into(), "    real_ip_recursive off;".into()]);
    Some(lines.join("\n"))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Main {
    pub max_body_size: String,
    pub worker_connections: Option<i64>,
    pub keepalive_timeout: Option<i64>,
    pub proxy_connect_timeout: Option<i64>,
    pub proxy_read_timeout: Option<i64>,
    pub gzip_level: Option<i64>,
    pub server_tokens: bool,
}

fn listen(https: bool, proxy_protocol: bool, flags: &str, indent: &str) -> String {
    let (port, own, ssl) = if https { (443, PROXY_PROTOCOL_PORTS.1, " ssl") } else { (80, PROXY_PROTOCOL_PORTS.0, "") };
    let mut out = format!("listen {port}{ssl}{flags};");
    if proxy_protocol {
        out += &format!("\n{indent}listen {own}{ssl} proxy_protocol{flags};");
    }
    out
}

/// nginx.conf.
pub fn main(o: &Main, defaults: &Defaults, proxy_protocol: bool) -> String {
    let (acme, pages, logs, sites) = (paths::ACME, paths::PAGES, paths::LOGS, paths::SITES);
    let unknown = defaults.unknown_redirect.as_ref().map_or_else(|| "return 404;".into(), |url| format!("return 302 \"{}\";", url.replace('\\', "\\\\").replace('"', "\\\"")));
    let own_paths = |pad: &str| {
        [
            format!("{pad}location ^~ /.well-known/acme-challenge/ {{"),
            format!("{pad}    root {acme};"),
            format!("{pad}    default_type text/plain;"),
            format!("{pad}}}"),
            String::new(),
            format!("{pad}location = /__serve/health {{"),
            format!("{pad}    access_log off;"),
            format!("{pad}    return 200 \"ok\";"),
            format!("{pad}}}"),
        ]
        .join("\n")
    };
    let pad = "        ";
    let catch_all = if defaults.catch_all {
        format!(
            "    # Fallback for unknown hosts.
    server {{
        {http}
        server_name _;

{own}

        location / {{
            {unknown}
        }}

        error_page 404 /__serve_not_found.html;
        location = /__serve_not_found.html {{
            internal;
            root {pages};
            try_files /not-found.html =404;
        }}
    }}

    server {{
        {https}
        server_name _;
        ssl_reject_handshake on;
    }}

",
            http = listen(false, proxy_protocol, " default_server", pad),
            https = listen(true, proxy_protocol, " default_server", pad),
            own = own_paths(pad),
        )
    } else {
        "    # Unknown hosts: handled by custom files (Serve's 404 page is off).\n\n".into()
    };
    let checks = if defaults.catch_all {
        String::new()
    } else {
        format!(
            "
    # Health check and ACME challenges for Serve (not the default server).
    server {{
        {}
        server_name localhost 127.0.0.1;

{}
    }}
",
            listen(false, proxy_protocol, "", pad),
            own_paths(pad)
        )
    };
    let read = o.proxy_read_timeout.unwrap_or(300);
    format!(
        r#"# Managed by Serve. Changes will be overwritten.
worker_processes auto;
worker_rlimit_nofile 65535;
error_log /dev/stderr warn;
pid /var/run/nginx.pid;

events {{
    worker_connections {connections};
    multi_accept on;
}}

http {{
    include /etc/nginx/mime.types;
    default_type application/octet-stream;

    # Docker's embedded DNS. Lets upstreams follow containers across restarts.
    resolver 127.0.0.11 valid=5s ipv6=off;
    resolver_timeout 3s;

    server_tokens {tokens};
    sendfile on;
    tcp_nopush on;
    tcp_nodelay on;
    keepalive_timeout {keepalive};
    types_hash_max_size 4096;
    server_names_hash_bucket_size 512;
    server_names_hash_max_size 4096;
    client_max_body_size {body};

    log_format serve escape=json '{{"t":"$time_iso8601","h":"$host","m":"$request_method","u":"$request_uri",'
        '"s":$status,"b":$body_bytes_sent,"rt":$request_time,"ip":"$remote_addr","ua":"$http_user_agent","ref":"$http_referer","up":"$upstream_addr"}}';
    access_log {logs}/access.log serve buffer=32k flush=1s;

    gzip on;
    gzip_vary on;
    gzip_proxied any;
    gzip_comp_level {gzip};
    gzip_min_length 1024;
    gzip_types text/plain text/css text/xml application/json application/javascript application/xml
               application/rss+xml application/atom+xml image/svg+xml font/ttf font/otf;

    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_prefer_server_ciphers off;
    ssl_session_cache shared:SSL:20m;
    ssl_session_timeout 1d;
    ssl_session_tickets off;

    map $http_upgrade $connection_upgrade {{
        default upgrade;
        ''      '';
    }}

    map $http_x_forwarded_proto $serve_forwarded_proto {{
        default $scheme;
        https   https;
    }}

    proxy_http_version 1.1;
    proxy_buffering on;
    proxy_buffers 16 16k;
    proxy_buffer_size 16k;
    proxy_connect_timeout {connect}s;
    proxy_send_timeout {read}s;
    proxy_read_timeout {read}s;
    proxy_next_upstream error timeout http_502 http_503;
    proxy_next_upstream_tries 3;

{catch_all}    # Custom directives from Server → Proxy (not globbed by the sites include).
    include {sites}/custom/*.conf;

    include {sites}/*.conf;
{checks}}}
"#,
        connections = o.worker_connections.unwrap_or(8192),
        tokens = if o.server_tokens { "on" } else { "off" },
        keepalive = o.keepalive_timeout.unwrap_or(65),
        body = if o.max_body_size.is_empty() { "100m" } else { &o.max_body_size },
        gzip = o.gzip_level.unwrap_or(5),
        connect = o.proxy_connect_timeout.unwrap_or(10),
    )
}

/* The pages the proxy shows on its own */

pub fn escaped(v: &str) -> String {
    v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// The pages for names without an app and apps that do not answer, by file. `icon`: a data address, as
/// they load nothing else.
pub fn error_pages(product: &str, icon: Option<&str>) -> [(&'static str, String); 2] {
    let brand = escaped(product);
    let page = |title: &str, message: String| {
        let icon = icon.map(|i| format!("<link rel=\"icon\" href=\"{i}\">\n")).unwrap_or_default();
        format!(
            r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
{icon}<style>
  :root {{ color-scheme: light dark; --bg: #fafafa; --fg: #0a0a0a; --muted: #737373; --line: #e5e5e5; }}
  @media (prefers-color-scheme: dark) {{ :root {{ --bg: #0a0a0a; --fg: #fafafa; --muted: #a3a3a3; --line: #262626; }} }}
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; background: var(--bg); color: var(--fg);
         font: 15px/1.6 ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif; padding: 24px; }}
  main {{ max-width: 420px; text-align: center; }}
  .code {{ font: 600 13px ui-monospace, SFMono-Regular, Menlo, monospace; color: var(--muted); letter-spacing: .08em; }}
  h1 {{ font-size: 22px; margin: 10px 0 6px; letter-spacing: -.01em; }}
  p {{ color: var(--muted); margin: 0; }}
  footer {{ margin-top: 28px; padding-top: 16px; border-top: 1px solid var(--line); font-size: 12px; color: var(--muted); }}
</style>
</head>
<body><main>{message}<footer>Served by {brand}</footer></main></body>
</html>
"##
        )
    };
    let missing = format!(r#"<div class="code">404</div><h1>Nothing is deployed here</h1><p>This domain points to a {brand} server, but no app is connected to it yet.</p>"#);
    let down =
        r#"<div class="code">502</div><h1>This app is not running</h1><p>The app behind this domain is stopped, starting, or crashed. Try again in a moment.</p>"#.to_owned();
    [("not-found.html", page("No app here", missing)), ("unavailable.html", page("App unavailable", down))]
}

/* Sites */

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Pool {
    pub name: String,
    pub servers: Vec<String>,
    pub balancing: Option<String>,
    /// Copies on other servers: one that fails is left alone for some seconds.
    pub remote: Vec<Remote>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Remote {
    pub server: String,
    /// Its replicas.
    pub weight: u32,
}

/// The login wall: the pool that leads to Serve, and the service it asks about.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Gate {
    pub upstream: String,
    pub host: String,
    pub tls: bool,
    pub service_id: String,
}

/// One name.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Server {
    pub hostname: String,
    pub upstream: Option<String>,
    pub redirect_to: Option<String>,
    pub tls: Option<Tls>,
    pub force_https: bool,
    /// Where to without a pool, like the dashboard.
    pub direct_target: Option<String>,
    pub allow: Vec<String>,
    pub options: Option<SiteOptions>,
    /// The file with the site's passwords, as nginx sees it.
    pub auth_file: Option<String>,
    pub gate: Option<Gate>,
    /// Serve's page for apps that do not answer; false is off.
    pub error_pages: Option<bool>,
    pub maintenance: Option<Maintenance>,
    /// The variable that is 1 for those who get the app during maintenance.
    pub maintenance_var: Option<String>,
    pub real_ip: Option<String>,
    pub proxy_protocol: bool,
    /// The variable that is 1 for connections from the tunnel; others are refused.
    pub tunnel_var: Option<String>,
}

fn variable(prefix: &str, service_id: &str) -> String {
    format!("{prefix}{}", service_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect::<String>())
}

pub fn tunnel_var(service_id: &str) -> String {
    variable("serve_tn_", service_id)
}

pub fn maintenance_var(service_id: &str) -> String {
    variable("serve_mt_", service_id)
}

/// An address or a range, and nothing that could end its line.
fn is_range(v: &str) -> bool {
    let (ip, prefix) = v.split_once('/').unwrap_or((v, "0"));
    !ip.is_empty() && ip.bytes().all(|b| b.is_ascii_hexdigit() || b == b'.' || b == b':') && (1..=3).contains(&prefix.len()) && prefix.bytes().all(|b| b.is_ascii_digit())
}

fn geo(of: &str, variable: &str, ranges: &[String]) -> String {
    let lines: Vec<String> = ranges.iter().filter(|r| is_range(r)).map(|r| format!("    {r} 1;")).collect();
    format!("geo {of}${variable} {{\n    default 0;\n{}\n}}\n", lines.join("\n"))
}

/// 1 for connections from the tunnel's network. It looks at the address the connection came from, before
/// the visitor's takes its place.
pub fn tunnel_geo(variable: &str, subnets: &[String]) -> String {
    geo("$realip_remote_addr ", variable, subnets)
}

/// 1 for those who get the app during maintenance.
pub fn maintenance_geo(variable: &str, allow: &[String]) -> String {
    geo("", variable, allow)
}

/// Whether nginx looks a name up again through Docker: containers change their address. Addresses and
/// names that are only in /etc/hosts must not be, or nginx complains forever.
fn uses_docker_dns(server: &str) -> bool {
    let host = server.rsplit_once(':').filter(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).map_or(server, |(h, _)| h);
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let is_ipv4 = host.split('.').count() == 4 && host.split('.').all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    !is_ipv4 && !host.contains(':') && !matches!(host, "localhost" | "host.docker.internal" | "gateway.docker.internal")
}

pub fn pool(u: &Pool) -> String {
    let resolve = |s: &str| if uses_docker_dns(s) { " resolve" } else { "" };
    let mut lines: Vec<String> = u.servers.iter().map(|s| format!("    server {s}{} max_fails=0;", resolve(s))).collect();
    lines.extend(u.remote.iter().map(|r| {
        let weight = if r.weight > 1 { format!(" weight={}", r.weight) } else { String::new() };
        format!("    server {}{}{weight} max_fails=1 fail_timeout=10s;", r.server, resolve(&r.server))
    }));
    let method = match u.balancing.as_deref() {
        Some("sticky") if lines.len() > 1 => "    hash $remote_addr consistent;\n",
        Some("least-busy") if lines.len() > 1 => "    least_conn;\n",
        _ => "",
    };
    // Without a container nginx still has to start: requests get the page for apps that do not answer.
    let servers = if lines.is_empty() { "    server 127.0.0.1:1 down;".to_owned() } else { lines.join("\n") };
    format!("upstream {name} {{\n    zone {name} 64k;\n{method}{servers}\n    keepalive 32;\n}}\n", name = u.name)
}

/// The pool a login wall reaches Serve through, with its host name and whether it speaks TLS.
pub fn gate_pool(name: &str, url: &str) -> Option<(String, String, bool)> {
    let url = Url::parse(url).ok()?;
    let tls = url.scheme() == "https";
    let host = url.host_str()?;
    let servers = vec![format!("{host}:{}", url.port().unwrap_or(if tls { 443 } else { 80 }))];
    let named = url.port().map_or_else(|| host.to_owned(), |p| format!("{host}:{p}"));
    Some((pool(&Pool { name: name.into(), servers, ..Pool::default() }), named, tls))
}

/// Headers of the answer. One set in a location hides those set outside it, so all are here.
fn answer_headers(o: Option<&SiteOptions>, tls: bool, more: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(o) = o else { return more.iter().map(|m| (*m).to_owned()).collect() };
    if tls {
        out.push(format!("add_header Strict-Transport-Security \"max-age=31536000{}\" always;", if o.security_headers { "; includeSubDomains" } else { "" }));
    }
    if o.security_headers {
        out.push("add_header X-Content-Type-Options \"nosniff\" always;".into());
        out.push("add_header Referrer-Policy \"strict-origin-when-cross-origin\" always;".into());
        out.push("add_header X-Frame-Options \"SAMEORIGIN\" always;".into());
    }
    if !o.cors_origins.is_empty() {
        out.push("add_header Access-Control-Allow-Origin $serve_cors always;".into());
        out.push("add_header Vary \"Origin\" always;".into());
        out.push("add_header Access-Control-Allow-Methods \"GET, POST, PUT, PATCH, DELETE, OPTIONS\" always;".into());
        out.push("add_header Access-Control-Allow-Headers \"Authorization, Content-Type, Accept, Origin, X-Requested-With\" always;".into());
        out.push("add_header Access-Control-Max-Age \"86400\" always;".into());
    }
    out.extend(o.headers.iter().map(|h| format!("add_header {} \"{}\" always;", h.name, h.value)));
    out.extend(more.iter().map(|m| (*m).to_owned()));
    out
}

fn pass(target: &str, o: Option<&SiteOptions>) -> Vec<String> {
    let plain = o.is_some_and(|o| o.websockets == Some(false));
    let mut out = vec![format!("proxy_pass http://{target};"), format!("include {};", if plain { PLAIN_PARAMS } else { "/etc/nginx/serve/proxy_params.conf" })];
    let Some(o) = o else { return out };
    let filled = |t: Option<i64>| t.filter(|t| *t != 0);
    if let Some(t) = filled(o.connect_timeout) {
        out.push(format!("proxy_connect_timeout {t}s;"));
    }
    if let Some(t) = filled(o.read_timeout) {
        out.extend([format!("proxy_read_timeout {t}s;"), format!("proxy_send_timeout {t}s;")]);
    }
    if o.buffering == Some(false) {
        out.extend(["proxy_buffering off;", "proxy_request_buffering off;", "proxy_cache off;"].map(str::to_owned));
    }
    out
}

const DEEP: &str = "        ";

impl Server {
    fn has_tls(&self) -> bool {
        self.tls.is_some()
    }

    /// The app itself, with everything that guards it.
    fn app(&self, target: &str, error_pages: bool, guard: &[String]) -> String {
        let o = self.options.as_ref();
        let mut access = guard.to_vec();
        let cors = o.map(|o| o.cors_origins.as_slice()).unwrap_or_default();
        if let Some(file) = self.auth_file.as_deref().filter(|f| !f.is_empty()) {
            let auth = ["auth_basic \"Restricted\";".to_owned(), format!("auth_basic_user_file {file};")];
            if cors.is_empty() {
                access.extend(auth);
            } else {
                // A browser asks what it may do before it sends the password.
                access.push("limit_except OPTIONS {".into());
                access.extend(auth.map(|l| format!("    {l}")));
                access.push("}".into());
            }
        }
        if self.gate.is_some() {
            access.extend(["auth_request /__serve_gate_check;".into(), "auth_request_set $serve_gate_to $upstream_http_location;".into()]);
        }
        if !cors.is_empty() {
            if cors.iter().any(|c| c == "*") {
                access.push("set $serve_cors \"*\";".into());
            } else {
                let origins = cors.iter().map(|c| literal(c)).collect::<Vec<_>>().join("|");
                access.push("set $serve_cors \"\";".into());
                access.extend([format!("if ($http_origin ~* \"^({origins})$\") {{"), "    set $serve_cors $http_origin;".into(), "}".into()]);
            }
            access.extend(["if ($request_method = OPTIONS) {".into(), "    return 204;".into(), "}".into()]);
        }
        let tls = self.has_tls();
        let mut inner = access.clone();
        inner.extend(pass(target, o));
        inner.extend(answer_headers(o, tls, &[]));
        if o.is_some_and(|o| o.cache_static) {
            let mut files = access;
            files.extend(pass(target, o));
            files.push("proxy_hide_header Cache-Control;".into());
            files.extend(answer_headers(o, tls, &["add_header Cache-Control \"public, max-age=604800\" always;"]));
            inner.extend([format!("location ~* \\.({STATIC_FILES})$ {{"), indented(&files, "    "), "}".into()]);
        }
        if let Some(own) = o.and_then(|o| o.custom_directives.as_deref()).filter(|c| !c.is_empty()) {
            inner.extend(["# Custom directives".into(), own.to_owned()]);
        }
        let redirects: String = o
            .map(|o| o.redirects.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|r| {
                let mut lines = guard.to_vec();
                lines.push(format!("return {} {};", if r.permanent == Some(false) { 307 } else { 308 }, r.to));
                format!("    location = {} {{\n{}\n    }}\n\n", r.from, indented(&lines, DEEP))
            })
            .collect();
        let gate = self.gate.as_ref().map(|g| format!("\n\n{}", g.locations())).unwrap_or_default();
        let main = format!("{redirects}    location / {{\n{}\n    }}{gate}", indented(&inner, DEEP));
        if !error_pages {
            return main;
        }
        format!(
            "{main}

    error_page 502 503 504 /__serve_unavailable.html;
    location = /__serve_unavailable.html {{
        internal;
        root {};
        try_files /unavailable.html =502;
    }}",
            paths::PAGES
        )
    }

    fn body(&self) -> String {
        if let Some(to) = self.redirect_to.as_deref().filter(|t| !t.is_empty()) {
            return format!("    location / {{\n        return 308 {}$request_uri;\n    }}", to.strip_suffix('/').unwrap_or(to));
        }
        let target = self.upstream.as_deref().or(self.direct_target.as_deref());
        if let Some(m) = &self.maintenance {
            return self.maintenance(m, target);
        }
        match target {
            Some(target) => self.app(target, self.error_pages != Some(false), &[]),
            None if self.error_pages == Some(false) => "    location / {\n        return 503;\n    }".into(),
            None => format!(
                "    location / {{
        return 503;
    }}

    error_page 503 /__serve_unavailable.html;
    location = /__serve_unavailable.html {{
        internal;
        root {};
        try_files /unavailable.html =503;
    }}",
                paths::PAGES
            ),
        }
    }

    /// The service's own page with a 503; those on its list still get the app.
    fn maintenance(&self, m: &Maintenance, target: Option<&str>) -> String {
        let page = format!(
            "    error_page 503 /__serve_maintenance.html;
    location = /__serve_maintenance.html {{
        internal;
        root {};
        add_header Retry-After {} always;
        add_header Cache-Control \"no-store\" always;
        try_files /{} =503;
    }}",
            paths::PAGES,
            m.retry_after,
            m.page
        );
        match (&self.maintenance_var, target) {
            (Some(variable), Some(target)) => {
                let guard = [format!("if (${variable} = 0) {{"), "    return 503;".into(), "}".into()];
                format!("{}\n\n{page}", self.app(target, false, &guard))
            }
            _ => format!("    location / {{\n        return 503;\n    }}\n\n{page}"),
        }
    }

    /// The server blocks of a name: plain HTTP and, with a certificate, HTTPS.
    pub fn blocks(&self) -> String {
        let o = self.options.as_ref();
        let ranges = |list: &[String], word: &str| list.iter().filter(|r| is_range(r)).map(|r| format!("    {word} {r};")).collect::<Vec<_>>();
        let denied = ranges(o.map(|o| o.deny.as_slice()).unwrap_or_default(), "deny");
        let mut allowed = ranges(&self.allow, "allow");
        allowed.extend(ranges(o.map(|o| o.allow.as_slice()).unwrap_or_default(), "allow"));
        if !allowed.is_empty() {
            allowed.push("    deny all;".into());
        }
        let mut rules = [denied, allowed].concat().join("\n");
        let acme = format!(
            "    location ^~ /.well-known/acme-challenge/ {{\n{}        root {};\n        default_type text/plain;\n    }}",
            if rules.is_empty() { "" } else { "        allow all;\n" },
            paths::ACME
        );
        if !rules.is_empty() {
            rules += "\n\n";
        }
        let mut settings = String::new();
        if let Some(variable) = &self.tunnel_var {
            settings += &format!("    if (${variable} = 0) {{\n        return 403;\n    }}\n\n");
        }
        let mut lines = Vec::new();
        if let Some(size) = o.and_then(|o| o.max_body_size.as_deref()).filter(|s| !s.is_empty()) {
            lines.push(format!("    client_max_body_size {size};"));
        }
        if o.is_some_and(|o| o.gzip == Some(false)) {
            lines.push("    gzip off;".into());
        }
        if !lines.is_empty() {
            settings += &format!("{}\n\n", lines.join("\n"));
        }
        let plain = if self.has_tls() && self.force_https { "    location / {\n        return 301 https://$host$request_uri;\n    }".into() } else { self.body() };
        let real_ip = self.real_ip.as_ref().map(|r| format!("{r}\n\n")).unwrap_or_default();
        let name = &self.hostname;
        let http = format!("server {{\n    {}\n    server_name {name};\n\n{real_ip}{settings}{rules}{acme}\n\n{plain}\n}}\n", listen(false, self.proxy_protocol, "", "    "));
        let Some(tls) = &self.tls else { return http };
        // The app's own location sets it, with the site's other headers.
        let in_app = o.is_some() && self.redirect_to.as_deref().is_none_or(str::is_empty) && (self.upstream.is_some() || self.direct_target.is_some());
        let hsts = if in_app { "" } else { "    add_header Strict-Transport-Security \"max-age=31536000\" always;\n" };
        format!(
            "{http}\nserver {{\n    {}\n    http2 on;\n    server_name {name};\n\n    ssl_certificate {};\n    ssl_certificate_key {};\n{hsts}\n{settings}{rules}{acme}\n\n{}\n}}\n",
            listen(true, self.proxy_protocol, "", "    "),
            tls.cert,
            tls.key,
            self.body()
        )
    }
}

impl Gate {
    /// The check and the exchange of the ticket go to Serve. Only the wall's own cookie goes along, not
    /// the app's. The error page stands outside the location, which would lose the server's own.
    fn locations(&self) -> String {
        let host: String = self.host.chars().filter(|c| c.is_ascii_alphanumeric() || ".:[]-".contains(*c)).collect();
        let to = |path: &str, more: &[&str]| {
            let mut out = vec![
                format!("proxy_pass {}://{}{path};", if self.tls { "https" } else { "http" }, self.upstream),
                "proxy_http_version 1.1;".into(),
                format!("proxy_set_header Host \"{host}\";"),
                "proxy_set_header Connection \"\";".into(),
            ];
            out.extend(more.iter().map(|m| (*m).to_owned()));
            if self.tls {
                let name = host.rsplit_once(':').filter(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).map_or(host.as_str(), |(h, _)| h);
                out.push(format!("proxy_ssl_name {name};"));
                out.extend(["proxy_ssl_server_name on;", "proxy_ssl_verify on;", "proxy_ssl_trusted_certificate /etc/ssl/certs/ca-certificates.crt;"].map(str::to_owned));
            }
            indented(&out, DEEP)
        };
        let check = [
            "proxy_pass_request_body off;",
            "proxy_set_header Content-Length \"\";",
            "proxy_set_header X-Serve-Host $host;",
            "proxy_set_header X-Serve-Uri $request_uri;",
            "proxy_set_header Cookie \"__serve_gate=$cookie___serve_gate\";",
        ];
        format!(
            "    error_page 401 = @serve_gate;
    location @serve_gate {{
        add_header Cache-Control \"no-store\" always;
        return 302 $serve_gate_to;
    }}
    location = /__serve_gate_check {{
        internal;
{}
    }}
    location = /__serve/gate {{
{}
    }}",
            to(&format!("/api/gate/check?s={}&r=401", component(&self.service_id)), &check),
            to("/api/gate/callback$is_args$args", &[])
        )
    }
}
