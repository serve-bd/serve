//! Traefik's settings. What it starts with are arguments; each site is a file it watches. Traefik gets certificates
//! through its "le" resolver. The files are JSON, which is YAML too.

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Defaults, GENERATED, Host, STAGING, STATIC_FILES, Site, SiteOptions, bytes, literal, paths};
use crate::common::net::component;

const WANTS_HTML: &str = "HeaderRegexp(`Accept`, `(?i)text/html`)";

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Main {
    pub log_level: Option<String>,
    pub access_log: Option<bool>,
    pub metrics: bool,
    pub dashboard: Option<Dashboard>,
    pub acme_challenge: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Dashboard {
    pub enabled: bool,
    pub hostname: String,
    pub username: String,
    pub password_hash: String,
}

impl Main {
    fn dashboard(&self) -> Option<&Dashboard> {
        self.dashboard.as_ref().filter(|d| d.enabled)
    }
}

/// `trusted`: whose headers are believed; `proxy_protocol`: who speaks it. `dns`: the provider for
/// challenges through DNS.
pub fn arguments(cfg: &Main, email: Option<&str>, staging: bool, trusted: &[String], proxy_protocol: &[String], dns: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "--global.checknewversion=false",
        "--global.sendanonymoususage=false",
        "--entrypoints.web.address=:80",
        "--entrypoints.websecure.address=:443",
        "--entrypoints.traefik.address=127.0.0.1:8080",
        "--api=true",
        "--api.insecure=true",
        "--ping=true",
    ]
    .map(str::to_owned)
    .into();
    args.push(format!("--providers.file.directory={}", paths::SITES));
    args.push("--providers.file.watch=true".into());
    args.push(format!("--log.level={}", cfg.log_level.as_deref().unwrap_or("INFO")));
    args.push("--log.nocolor=true".into());
    for (list, name) in [(trusted, "forwardedHeaders"), (proxy_protocol, "proxyProtocol")] {
        if !list.is_empty() {
            args.extend(["web", "websecure"].map(|e| format!("--entrypoints.{e}.{name}.trustedIPs={}", list.join(","))));
        }
    }
    if cfg.access_log != Some(false) {
        args.push("--accesslog=true".into());
        args.push(format!("--accesslog.filepath={}/access.log", paths::LOGS));
        args.extend(
            [
                "--accesslog.format=json",
                "--accesslog.fields.headers.defaultmode=drop",
                "--accesslog.fields.headers.names.User-Agent=keep",
                "--accesslog.fields.headers.names.Referer=keep",
            ]
            .map(str::to_owned),
        );
    }
    if cfg.metrics {
        args.push("--metrics.prometheus=true".into());
        let routed = cfg.dashboard().is_some_and(|d| !d.hostname.is_empty());
        args.push(if routed { "--metrics.prometheus.manualrouting=true" } else { "--metrics.prometheus.entrypoint=traefik" }.into());
    }
    if cfg.dashboard().is_some() {
        args.push("--api.dashboard=true".into());
    }
    if let Some(email) = email.filter(|e| !e.is_empty()) {
        args.push(format!("--certificatesresolvers.le.acme.email={email}"));
        args.push("--certificatesresolvers.le.acme.storage=/data/acme.json".into());
        if staging {
            args.push(format!("--certificatesresolvers.le.acme.caserver={STAGING}"));
        }
        args.push(match (cfg.acme_challenge.as_deref(), dns) {
            (Some("dns-cloudflare"), Some(dns)) => format!("--certificatesresolvers.le.acme.dnschallenge.provider={dns}"),
            (Some("tls"), _) => "--certificatesresolvers.le.acme.tlschallenge=true".into(),
            _ => "--certificatesresolvers.le.acme.httpchallenge.entrypoint=web".into(),
        });
    }
    args
}

fn file(title: &str, doc: &Value) -> String {
    format!("{GENERATED}{title}\n{}", if doc.as_object().is_some_and(|d| !d.is_empty()) { format!("{doc:#}\n") } else { String::new() })
}

/// The routers, middlewares and pages every site shares.
pub fn base(cfg: &Main, pages_url: &str, resolver: bool, d: &Defaults) -> String {
    let mut routers = Map::new();
    let mut middlewares = Map::new();
    let tls = if resolver { json!({ "certResolver": "le" }) } else { json!({}) };
    if d.catch_all {
        for (name, entry, more) in [("serve-catchall-web", "web", None), ("serve-catchall-secure", "websecure", Some(json!({})))] {
            let mut router = json!({ "rule": "PathPrefix(`/`)", "priority": 1, "entryPoints": [entry] });
            if d.unknown_redirect.is_some() {
                router["service"] = json!("noop@internal");
                router["middlewares"] = json!(["serve-unknown-redirect"]);
            } else {
                router["service"] = json!("serve-pages");
            }
            if let Some(tls) = more {
                router["tls"] = tls;
            }
            routers.insert(name.into(), router);
        }
    }
    middlewares.insert("serve-redirect-https".into(), json!({ "redirectScheme": { "scheme": "https", "permanent": true } }));
    if let Some(to) = d.unknown_redirect.as_ref().filter(|_| d.catch_all) {
        middlewares.insert("serve-unknown-redirect".into(), json!({ "redirectRegex": { "regex": "^.*$", "replacement": to, "permanent": false } }));
    }
    if d.unavailable_page {
        middlewares.insert("serve-errors".into(), json!({ "errors": { "status": ["502-504"], "service": "serve-pages", "query": "/__unavailable" } }));
        middlewares.insert("serve-unavailable".into(), json!({ "replacePath": { "path": "/__unavailable" } }));
    }
    if let Some(own) = cfg.dashboard().filter(|o| !o.hostname.is_empty()) {
        let auth = "serve-traefik-dashboard-auth";
        middlewares.insert(auth.into(), json!({ "basicAuth": { "users": [format!("{}:{}", own.username, own.password_hash)], "removeHeader": true } }));
        let host = format!("Host(`{}`)", own.hostname);
        routers.insert("serve-traefik-dashboard".into(), json!({ "rule": host, "entryPoints": ["websecure"], "service": "api@internal", "middlewares": [auth], "tls": tls }));
        routers.insert("serve-traefik-dashboard-http".into(), json!({ "rule": host, "entryPoints": ["web"], "service": "noop@internal", "middlewares": ["serve-redirect-https"] }));
        if cfg.metrics {
            routers.insert(
                "serve-traefik-metrics".into(),
                json!({ "rule": format!("{host} && Path(`/metrics`)"), "entryPoints": ["websecure"], "service": "prometheus@internal", "middlewares": [auth], "tls": tls }),
            );
        }
    }
    let mut http = Map::new();
    if !routers.is_empty() {
        http.insert("routers".into(), Value::Object(routers));
    }
    http.insert("middlewares".into(), Value::Object(middlewares));
    http.insert("services".into(), json!({ "serve-pages": { "loadBalancer": { "servers": [{ "url": pages_url }] } } }));
    file("", &json!({ "http": http }))
}

fn any_of(ranges: &[String]) -> String {
    ranges.iter().map(|r| format!("ClientIP(`{r}`)")).collect::<Vec<_>>().join(" || ")
}

fn rule_of(h: &Host, deny: &[String], tunnel: &[String]) -> String {
    let mut parts = vec![match h.hostname.strip_prefix("*.") {
        Some(rest) => format!("HostRegexp(`^[^.]+\\.{}$`)", rest.replace('.', "\\.")),
        None => format!("Host(`{}`)", h.hostname),
    }];
    if h.tunnel && !tunnel.is_empty() {
        parts.push(format!("({})", any_of(tunnel)));
    }
    if !deny.is_empty() {
        parts.push(format!("!({})", any_of(deny)));
    }
    parts.join(" && ")
}

pub struct Around<'a> {
    /// Traefik gets certificates itself.
    pub resolver: bool,
    pub trusted: &'a [String],
    pub defaults: &'a Defaults,
    pub tunnel_subnets: &'a [String],
    /// Through DNS, so also for names with a wildcard.
    pub dns_challenge: bool,
}

struct Routers<'a> {
    all: Map<String, Value>,
    trusted: &'a [String],
    allow: String,
    allow_direct: String,
    /// The dashboard's rules come before those of every site.
    first: bool,
    /// Middlewares with this start are the owner's own.
    own: String,
}

struct Router<'a> {
    name: String,
    entry: &'a str,
    tls: Option<&'a Value>,
    rule: &'a str,
    service: &'a str,
    chain: &'a [String],
}

impl Routers<'_> {
    fn insert(&mut self, name: &str, rule: &str, r: &Router, chain: &[String], priority: Option<usize>) {
        let mut router = json!({ "rule": rule, "entryPoints": [r.entry], "service": r.service });
        if !chain.is_empty() {
            router["middlewares"] = json!(chain);
        }
        if let Some(p) = priority {
            router["priority"] = json!(p);
        }
        if let Some(tls) = r.tls {
            router["tls"] = tls.clone();
        }
        self.all.insert(name.into(), router);
    }

    fn put(&mut self, name: &str, rule: &str, r: &Router, chain: &[String], ranked: bool) {
        // By the rule it comes from: the parts added here must not change which site wins.
        let length = r.rule.encode_utf16().count();
        let rank = if self.first { 100_000 + length } else { length };
        if !self.trusted.is_empty() && chain.contains(&self.allow) {
            // Behind a trusted proxy the visitor is in the header, else it is who connects.
            let proxies = any_of(self.trusted);
            let direct: Vec<String> = chain.iter().map(|m| if *m == self.allow { self.allow_direct.clone() } else { m.clone() }).collect();
            self.insert(name, &format!("{rule} && !({proxies})"), r, &direct, Some(rank));
            self.insert(&format!("{name}-proxied"), &format!("{rule} && ({proxies})"), r, chain, Some(rank));
            return;
        }
        self.insert(name, rule, r, chain, (ranked || self.first).then_some(rank));
    }

    fn add(&mut self, r: &Router) {
        // Serve's page for apps that do not answer is for people; programs get the plain answer.
        if r.chain.iter().any(|m| m == "serve-errors") && !r.chain.iter().any(|m| m.starts_with(&self.own)) {
            let without: Vec<String> = r.chain.iter().filter(|m| *m != "serve-errors").cloned().collect();
            self.put(&r.name, &format!("{} && !{WANTS_HTML}", r.rule), r, &without, true);
            self.put(&format!("{}-html", r.name), &format!("{} && {WANTS_HTML}", r.rule), r, r.chain, true);
            return;
        }
        self.put(&r.name, r.rule, r, r.chain, false);
    }
}

/// One site's file.
pub fn site(site: &Site, a: &Around) -> String {
    let none = SiteOptions::default();
    let o = site.options.as_ref().unwrap_or(&none);
    let p = &site.name;
    let named = |s: &str| format!("{p}-{s}");
    let mut middlewares = Map::new();
    let mut chain: Vec<String> = if a.defaults.unavailable_page { vec!["serve-errors".into()] } else { Vec::new() };
    let mut allow: Vec<&String> = Vec::new();
    for x in site.hosts.first().map(|h| h.allow.as_slice()).unwrap_or_default().iter().chain(&o.allow) {
        if !allow.contains(&x) {
            allow.push(x);
        }
    }
    if !allow.is_empty() {
        let mut list = json!({ "ipAllowList": { "sourceRange": allow } });
        if !a.trusted.is_empty() {
            middlewares.insert(named("allow-direct"), list.clone());
            list["ipAllowList"]["ipStrategy"] = json!({ "excludedIPs": a.trusted });
        }
        middlewares.insert(named("allow"), list);
        chain.push(named("allow"));
    }
    for (i, r) in o.redirects.iter().enumerate() {
        let to = if r.to.starts_with('/') { format!("${{1}}{}", r.to) } else { r.to.clone() };
        let regex = format!("^(https?://[^/]+){}(\\?.*)?$", literal(&r.from));
        middlewares.insert(named(&format!("redirect-{i}")), json!({ "redirectRegex": { "regex": regex, "replacement": to, "permanent": r.permanent != Some(false) } }));
        chain.insert(0, named(&format!("redirect-{i}")));
    }
    let mut headers = Map::new();
    if !o.headers.is_empty() {
        headers.insert("customResponseHeaders".into(), Value::Object(o.headers.iter().map(|h| (h.name.clone(), json!(h.value))).collect()));
    }
    if o.security_headers {
        headers.insert("contentTypeNosniff".into(), json!(true));
        headers.insert("referrerPolicy".into(), json!("strict-origin-when-cross-origin"));
        headers.insert("customFrameOptionsValue".into(), json!("SAMEORIGIN"));
        headers.insert("stsIncludeSubdomains".into(), json!(true));
    }
    if !o.cors_origins.is_empty() {
        headers.insert("accessControlAllowOriginList".into(), json!(o.cors_origins));
        headers.insert("accessControlAllowMethods".into(), json!(["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"]));
        headers.insert("accessControlAllowHeaders".into(), json!(["Authorization", "Content-Type", "Accept", "Origin", "X-Requested-With"]));
        headers.insert("accessControlMaxAge".into(), json!(86400));
        headers.insert("addVaryHeader".into(), json!(true));
    }
    if o.websockets == Some(false) {
        headers.insert("customRequestHeaders".into(), json!({ "Upgrade": "", "Connection": "" }));
    }
    if !headers.is_empty() {
        middlewares.insert(named("headers"), json!({ "headers": headers }));
        chain.push(named("headers"));
    }
    if let Some(auth) = &o.basic_auth {
        middlewares.insert(named("auth"), json!({ "basicAuth": { "users": [format!("{}:{}", auth.username, auth.password_hash)], "removeHeader": true } }));
        chain.push(named("auth"));
    }
    if let Some(size) = o.max_body_size.as_deref().filter(|s| !s.is_empty()) {
        middlewares.insert(named("body"), json!({ "buffering": { "maxRequestBodyBytes": bytes(size).unwrap_or(104_857_600) } }));
        chain.push(named("body"));
    }
    if o.gzip != Some(false) {
        middlewares.insert(named("compress"), json!({ "compress": {} }));
        chain.push(named("compress"));
    }
    if let Some(own) = o.traefik_middlewares.as_deref().filter(|m| !m.trim().is_empty()) {
        for (name, value) in crate::compose::yaml::parse_any(own).unwrap_or_default() {
            middlewares.insert(named(&format!("x-{name}")), value);
            chain.push(named(&format!("x-{name}")));
        }
    }
    if o.cache_static {
        middlewares.insert(named("static"), json!({ "headers": { "customResponseHeaders": { "Cache-Control": "public, max-age=604800" } } }));
    }

    let filled = |t: Option<i64>| t.filter(|t| *t != 0).map(|t| json!(format!("{t}s")));
    let mut transports = Map::new();
    let mut waits = Map::new();
    if let Some(t) = filled(o.connect_timeout) {
        waits.insert("dialTimeout".into(), t);
    }
    if let Some(t) = filled(o.read_timeout) {
        waits.insert("responseHeaderTimeout".into(), t.clone());
        waits.insert("idleConnTimeout".into(), t);
    }
    if !waits.is_empty() {
        transports.insert(named("transport"), json!({ "forwardingTimeouts": waits }));
    }
    let mut services = Map::new();
    for u in site.upstreams.iter().filter(|u| !u.targets.is_empty()) {
        let servers: Vec<Value> = u
            .targets
            .iter()
            .enumerate()
            .map(|(i, t)| match u.weights.get(i) {
                Some(w) if *w != 1 => json!({ "url": format!("http://{t}"), "weight": w }),
                _ => json!({ "url": format!("http://{t}") }),
            })
            .collect();
        let mut balancer = json!({ "passHostHeader": true, "servers": servers });
        match o.balancing() {
            "least-busy" if u.targets.len() > 1 => balancer["strategy"] = json!("p2c"),
            "sticky" if u.targets.len() > 1 => {
                let name: String = p.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
                balancer["sticky"] = json!({ "cookie": { "name": format!("serve_{name}"), "httpOnly": true, "sameSite": "lax" } });
            }
            _ => {}
        }
        if o.buffering == Some(false) {
            balancer["responseForwarding"] = json!({ "flushInterval": "1ms" });
        }
        if !transports.is_empty() {
            balancer["serversTransport"] = json!(named("transport"));
        }
        services.insert(named(&u.key), json!({ "loadBalancer": balancer }));
    }
    let gate = site.gate.as_ref().zip(site.service_id.as_ref());
    if let Some((url, _)) = gate {
        services.insert(named("gate"), json!({ "loadBalancer": { "passHostHeader": false, "servers": [{ "url": url }] } }));
        middlewares.insert(named("gate-path"), json!({ "replacePath": { "path": "/api/gate/callback" } }));
    }
    if let Some(m) = &site.maintenance {
        let id = site.service_id.as_deref().unwrap_or_default();
        middlewares.insert(named("maintenance"), json!({ "replacePath": { "path": format!("/__maintenance/{id}") } }));
        middlewares
            .insert(named("maintenance-headers"), json!({ "headers": { "customResponseHeaders": { "Retry-After": m.retry_after.to_string(), "Cache-Control": "no-store" } } }));
    }

    let mut routers =
        Routers { all: Map::new(), trusted: a.trusted, allow: named("allow"), allow_direct: named("allow-direct"), first: site.name == "_dashboard", own: named("x-") };
    let mut certificates = Vec::new();
    for (i, h) in site.hosts.iter().enumerate() {
        let base = named(&i.to_string());
        let rule = rule_of(h, &o.deny, a.tunnel_subnets);
        let mut tls = json!({});
        if let Some(t) = &h.tls {
            certificates.push(json!({ "certFile": t.cert, "keyFile": t.key }));
        } else if a.resolver {
            tls["certResolver"] = json!("le");
            if h.hostname.starts_with("*.") && a.dns_challenge {
                tls["domains"] = json!([{ "main": h.hostname }]);
            }
        }
        let up = site.upstreams.iter().find(|u| Some(&u.key) == h.upstream.as_ref());
        let redirects = h.redirect_to.as_deref().filter(|t| !t.is_empty());
        let runs = up.is_some_and(|u| !u.targets.is_empty());
        let (mut service, mut mine): (String, Vec<String>);
        let mut plain_chain = false;
        if let Some(to) = redirects {
            let to = format!("{}${{1}}", to.strip_suffix('/').unwrap_or(to));
            middlewares.insert(format!("{base}-redirect"), json!({ "redirectRegex": { "regex": "^https?://[^/]+(.*)$", "replacement": to, "permanent": true } }));
            (service, mine) = ("noop@internal".into(), vec![format!("{base}-redirect")]);
        } else if let Some(up) = up.filter(|_| runs) {
            (service, mine) = (named(&up.key), chain.clone());
            plain_chain = true;
            if let Some((url, id)) = gate {
                let host = if h.hostname.starts_with("*.") { String::new() } else { format!("&h={}", component(&h.hostname)) };
                let ask = format!("{url}/api/gate/check?s={}{host}", component(id));
                middlewares.insert(format!("{base}-gate"), json!({ "forwardAuth": { "address": ask, "authRequestHeaders": ["Cookie", "X-Serve-Gate"] } }));
                mine.push(format!("{base}-gate"));
            }
            if up.remote {
                let attempts = up.targets.len().clamp(3, 10);
                middlewares.insert(named("retry"), json!({ "retry": { "attempts": attempts, "initialInterval": "50ms" } }));
                mine.push(named("retry"));
                plain_chain = false;
            }
        } else if a.defaults.unavailable_page {
            (service, mine) = ("serve-pages".into(), vec!["serve-unavailable".into()]);
        } else if site.maintenance.is_some() {
            (service, mine) = ("serve-pages".into(), Vec::new());
        } else {
            continue;
        }
        let mut allowed = None;
        if let Some(m) = site.maintenance.as_ref().filter(|_| redirects.is_none()) {
            if !m.allow.is_empty() && service != "serve-pages" {
                allowed = Some((format!("{rule} && ({})", any_of(&m.allow)), service, mine));
            }
            (service, mine) = ("serve-pages".into(), vec![named("maintenance-headers"), named("maintenance")]);
            plain_chain = false;
        }
        let only_https = h.https && h.force_https;
        let both = |routers: &mut Routers, end: &str, rule: &str, service: &str, chain: &[String]| {
            if !only_https {
                routers.add(&Router { name: format!("{base}-web{end}"), entry: "web", tls: None, rule, service, chain });
            }
            if h.https {
                routers.add(&Router { name: format!("{base}-secure{end}"), entry: "websecure", tls: Some(&tls), rule, service, chain });
            }
        };
        if let Some((rule, service, chain)) = &allowed {
            both(&mut routers, "-allowed", rule, service, chain);
        }
        if only_https && a.defaults.https_redirect {
            routers.all.insert(format!("{base}-web"), json!({ "rule": rule, "entryPoints": ["web"], "service": "noop@internal", "middlewares": ["serve-redirect-https"] }));
        }
        both(&mut routers, "", &rule, &service, &mine);
        if gate.is_some() && redirects.is_none() && runs {
            let mut router = json!({ "rule": format!("{rule} && Path(`/__serve/gate`)"), "entryPoints": ["web"], "service": named("gate"), "middlewares": [named("gate-path")] });
            if !only_https {
                routers.all.insert(format!("{base}-web-gate"), router.clone());
            }
            if h.https {
                router["entryPoints"] = json!(["websecure"]);
                router["tls"] = tls.clone();
                routers.all.insert(format!("{base}-secure-gate"), router);
            }
        }
        if o.cache_static && plain_chain {
            let mut chain = mine.clone();
            chain.push(named("static"));
            both(&mut routers, "-static", &format!("{rule} && PathRegexp(`\\.({STATIC_FILES})$`)"), &service, &chain);
        }
    }

    let mut http = Map::new();
    for (name, part) in [("routers", routers.all), ("middlewares", middlewares), ("services", services), ("serversTransports", transports)] {
        if !part.is_empty() {
            http.insert(name.into(), Value::Object(part));
        }
    }
    let mut doc = Map::new();
    if !http.is_empty() {
        doc.insert("http".into(), Value::Object(http));
    }
    if !certificates.is_empty() {
        doc.insert("tls".into(), json!({ "certificates": certificates }));
    }
    file(&format!(" {}.", site.title), &Value::Object(doc))
}
