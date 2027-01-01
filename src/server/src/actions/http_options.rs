//! How the proxy serves one service

use std::{collections::HashSet, sync::LazyLock};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ipnet::IpNet;
use md5::{Digest, Md5};
use rand::{Rng, RngCore};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    Call, Done, Result, given, is_email,
    proxy::{is_size, is_user_name, said},
    told, whole,
};
use crate::{
    access::{permissions::Permission, session::Member},
    common::activity::Entry,
    compose::yaml,
    dashboard::Service,
    proxy::{self, Kind},
};

/// Whether every brace that opens also closes: then text stays inside the block it is put in.
pub fn balanced(text: &str) -> bool {
    let mut depth = 0i32;
    for c in text.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    depth == 0
}

const ITOA64: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// A password as `htpasswd -m` hashes it. nginx reads this form on every system; no maintained library makes it.
pub fn apr1(password: &str) -> String {
    let mut rng = rand::rng();
    let salt: String = (0..8).map(|_| char::from(ITOA64[rng.random_range(0..64)])).collect();
    apr1_with(password.as_bytes(), &salt)
}

fn apr1_with(pw: &[u8], salt: &str) -> String {
    let s = salt.as_bytes();
    let md5 = |parts: &[&[u8]]| -> [u8; 16] { parts.iter().fold(Md5::new(), |h, p| h.chain_update(p)).finalize().into() };
    let mut last = md5(&[pw, s, pw]);
    let mut first = Md5::new().chain_update(pw).chain_update("$apr1$").chain_update(s);
    for part in pw.chunks(16) {
        first.update(&last[..part.len()]);
    }
    let mut i = pw.len();
    while i > 0 {
        first.update(if i & 1 == 1 { &[0][..] } else { &pw[..1] });
        i >>= 1;
    }
    last = first.finalize().into();
    for i in 0..1000 {
        let (a, b) = if i % 2 == 1 { (pw, &last[..]) } else { (&last[..], pw) };
        last = md5(&[a, if i % 3 > 0 { s } else { &[] }, if i % 7 > 0 { pw } else { &[] }, b]);
    }
    let mut out = format!("$apr1${salt}$");
    let mut add = |mut v: u32, n: usize| {
        for _ in 0..n {
            out.push(char::from(ITOA64[(v & 0x3f) as usize]));
            v >>= 6;
        }
    };
    for (a, b, c) in [(0, 6, 12), (1, 7, 13), (2, 8, 14), (3, 9, 15), (4, 10, 5)] {
        add(u32::from(last[a]) << 16 | u32::from(last[b]) << 8 | u32::from(last[c]), 4);
    }
    add(last[11].into(), 2);
    out
}

fn strong(password: &str) -> Result<String> {
    // It takes a moment; other requests go on meanwhile.
    tokio::task::block_in_place(|| bcrypt::hash(password, 10)).map_err(|e| anyhow::Error::from(e).into())
}

/// An address, or a range of them.
pub fn is_range(text: &str) -> bool {
    text.parse::<IpNet>().is_ok() || text.parse::<std::net::IpAddr>().is_ok()
}

#[derive(Deserialize)]
struct BasicAuth {
    enabled: bool,
    username: Option<String>,
    password: Option<String>,
}

#[derive(Deserialize)]
struct Guest {
    id: Option<String>,
    email: String,
    password: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct Redirect {
    from: String,
    to: String,
    permanent: Option<bool>,
}

/// What the form sends. A setting that is left out takes its default, or stays as it was.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    max_body_size: Option<String>,
    connect_timeout: Option<i64>,
    read_timeout: Option<i64>,
    websockets: Option<bool>,
    buffering: Option<bool>,
    balancing: Option<String>,
    sticky: Option<bool>,
    basic_auth: Option<BasicAuth>,
    login: Option<bool>,
    guests: Option<Vec<Guest>>,
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
    #[serde(default)]
    headers: Vec<Header>,
    security_headers: Option<bool>,
    #[serde(default)]
    cors_origins: Vec<String>,
    www_redirect: Option<String>,
    gzip: Option<bool>,
    cache_static: Option<bool>,
    redirects: Option<Vec<Redirect>>,
    #[serde(default, deserialize_with = "given")]
    custom_directives: Option<Option<String>>,
    #[serde(default, deserialize_with = "given")]
    caddy_directives: Option<Option<String>>,
    #[serde(default, deserialize_with = "given")]
    traefik_middlewares: Option<Option<String>>,
}

fn at_most(count: usize, most: usize) -> Result<()> {
    if count > most { Err(told(format!("Use at most {most}"))) } else { Ok(()) }
}

/// A header the proxy sets itself.
pub fn is_managed(name: &str) -> bool {
    ["content-length", "transfer-encoding", "connection", "upgrade", "host", "keep-alive"].contains(&name.to_lowercase().as_str())
}

/// `*` or an address without a path.
pub fn is_origin(text: &str) -> bool {
    static ORIGIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?i:https?://[a-z0-9.-]+)(:[0-9]{1,5})?$").expect("the pattern is valid"));
    text == "*" || ORIGIN.is_match(text)
}

/// Paths and addresses of a redirect: no character that means something in a proxy's settings.
static FROM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/[A-Za-z0-9._~%/-]*$").expect("the pattern is valid"));
static TO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(/[A-Za-z0-9._~%/-]*|https?://[A-Za-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~%/-]*)?)$").expect("the pattern is valid"));

impl Input {
    fn check(&mut self) -> Result<()> {
        static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9-]{1,64}$").expect("the pattern is valid"));
        if let Some(size) = &mut self.max_body_size {
            *size = size.trim().to_owned();
            if !is_size(size) {
                return Err(told("Use a size like 10m or 1g"));
            }
        }
        self.connect_timeout.map(|t| whole(t, "", 1, 3600)).transpose()?;
        self.read_timeout.map(|t| whole(t, "", 1, 86_400)).transpose()?;
        if self.balancing.as_ref().is_some_and(|b| !["round-robin", "least-busy", "sticky", "main-first"].contains(&b.as_str())) {
            return Err(told("Choose how visitors are spread."));
        }
        for list in [&mut self.allow, &mut self.deny] {
            at_most(list.len(), 100)?;
            for v in list {
                *v = v.trim().to_owned();
                if !is_range(v) {
                    return Err(told("Use an IP address or CIDR range like 203.0.113.0/24"));
                }
            }
        }
        at_most(self.headers.len(), 30)?;
        let mut seen = HashSet::new();
        for h in &mut self.headers {
            h.name = h.name.trim().to_owned();
            if !NAME.is_match(&h.name) {
                return Err(told("Header names may use letters, digits and dashes"));
            }
            if is_managed(&h.name) {
                return Err(told("This header is managed by the proxy"));
            }
            if h.value.len() > 512 || !h.value.bytes().all(|b| (b' '..=b'~').contains(&b)) {
                return Err(told("Header values must be plain text on one line"));
            }
            if h.value.contains(['"', '\\', '$', '{', '}', '`']) {
                return Err(told("Header values cannot contain \", \\, $, braces or backticks"));
            }
            if !seen.insert(h.name.to_lowercase()) {
                return Err(told(format!("The header {} is listed twice.", h.name)));
            }
        }
        at_most(self.cors_origins.len(), 30)?;
        for o in &mut self.cors_origins {
            *o = o.trim().to_owned();
            if !is_origin(o) {
                return Err(told("Use * or an origin like https://app.example.com"));
            }
        }
        if self.www_redirect.as_ref().is_some_and(|w| !["none", "to-apex", "to-www"].contains(&w.as_str())) {
            return Err(told("Choose where www leads."));
        }
        if let Some(redirects) = &mut self.redirects {
            at_most(redirects.len(), 100)?;
            let mut seen = HashSet::new();
            for r in redirects {
                (r.from, r.to) = (r.from.trim().to_owned(), r.to.trim().to_owned());
                if r.from.len() > 300 || !FROM.is_match(&r.from) {
                    return Err(told("Use a path like /old-page (letters, digits and . _ ~ % - /)"));
                }
                if r.to.len() > 500 || !TO.is_match(&r.to) {
                    return Err(told("Use a path like /new-page or an address like https://example.com/page"));
                }
                if !seen.insert(r.from.clone()) {
                    return Err(told("Each path can have one redirect."));
                }
            }
        }
        for text in [&self.custom_directives, &self.caddy_directives].into_iter().flatten().flatten() {
            at_most(text.len(), 10_000)?;
            if !balanced(text) {
                return Err(told("Braces { } must be balanced"));
            }
        }
        if let Some(Some(text)) = &self.traefik_middlewares {
            at_most(text.len(), 20_000)?;
            let good = yaml::parse_any(text).is_ok_and(|m| m.iter().all(|(name, v)| name.len() <= 40 && NAME.is_match(name) && v.is_object()));
            if !text.trim().is_empty() && !good {
                return Err(told("Use a YAML map of middleware names to Traefik middleware definitions"));
            }
        }
        Ok(())
    }

    fn basic_auth(&self, before: &Value) -> Result<Value> {
        let Some(auth) = &self.basic_auth else { return Ok(Value::Null) };
        let user = auth.username.as_deref().map(str::trim);
        if user.is_some_and(|u| !is_user_name(u)) {
            return Err(told("Use letters, digits, . _ @ or - in the user name"));
        }
        let long = auth.password.as_ref().map(|p| p.encode_utf16().count());
        if long.is_some_and(|n| n < 6) {
            return Err(told("Use at least 6 characters"));
        }
        if long.is_some_and(|n| n > 128) {
            return Err(told("Use at most 128 characters"));
        }
        if !auth.enabled {
            return Ok(Value::Null);
        }
        let user = user.ok_or_else(|| told("Enter a user name for basic auth."))?;
        match &auth.password {
            Some(p) => Ok(json!({ "username": user, "passwordHash": apr1(p), "bcryptHash": strong(p)? })),
            None if before["basicAuth"]["username"] == user => Ok(before["basicAuth"].clone()),
            None => Err(told("Enter a password for basic auth.")),
        }
    }

    fn guests(&self, before: &Value) -> Result<Value> {
        let Some(guests) = &self.guests else { return Ok(before["guests"].as_array().cloned().unwrap_or_default().into()) };
        let empty = Vec::new();
        let saved = before["guests"].as_array().unwrap_or(&empty);
        let mut out: Vec<Value> = Vec::new();
        for g in guests {
            let email = g.email.trim().to_lowercase();
            if !is_email(&email) || email.len() > 254 {
                return Err(told("Enter a valid email address"));
            }
            let password = g.password.as_deref();
            if password.is_some_and(|p| p.encode_utf16().count() < 8) {
                return Err(told("Use at least 8 characters"));
            }
            if password.is_some_and(|p| p.encode_utf16().count() > 128) {
                return Err(told("Use at most 128 characters"));
            }
            let old = saved.iter().find(|s| (g.id.is_some() && s["id"].as_str() == g.id.as_deref()) || s["email"] == email.as_str());
            let hash = match (password, old) {
                (Some(p), _) => json!(strong(p)?),
                (None, Some(old)) => old["hash"].clone(),
                (None, None) => return Err(told(format!("Enter a password for {email}."))),
            };
            if out.iter().any(|g| g["email"] == email.as_str()) {
                return Err(told("Each guest needs a different email address."));
            }
            let id = old.map_or_else(
                || {
                    let mut id = [0; 9];
                    rand::rng().fill_bytes(&mut id);
                    json!(URL_SAFE_NO_PAD.encode(id))
                },
                |o| o["id"].clone(),
            );
            out.push(json!({ "id": id, "email": email, "hash": hash }));
        }
        Ok(out.into())
    }

    /// The settings to save. `before`: those there are, or null.
    fn sealed(self, before: &Value) -> Result<Value> {
        let balancing = self
            .balancing
            .clone()
            .or(self.sticky.map(|s| if s { "sticky" } else { "round-robin" }.into()))
            .unwrap_or_else(|| before["balancing"].as_str().map_or_else(|| if before["sticky"] == true { "sticky" } else { "round-robin" }.to_owned(), str::to_owned));
        let raw = |new: &Option<Option<String>>, key: &str| match new {
            None => before[key].clone(),
            Some(text) => text.as_deref().map(str::trim).filter(|t| !t.is_empty()).map_or(Value::Null, Value::from),
        };
        let redirects = self.redirects.as_ref().map_or_else(
            || before["redirects"].as_array().cloned().unwrap_or_default().into(),
            |all| {
                let one = |r: &Redirect| {
                    let mut v = json!({ "from": r.from, "to": r.to });
                    if let Some(p) = r.permanent {
                        v["permanent"] = json!(p);
                    }
                    v
                };
                all.iter().map(one).collect::<Value>()
            },
        );
        Ok(json!({
            "maxBodySize": self.max_body_size,
            "connectTimeout": self.connect_timeout,
            "readTimeout": self.read_timeout,
            "websockets": self.websockets.unwrap_or(true),
            "buffering": self.buffering.unwrap_or(true),
            "balancing": balancing,
            "basicAuth": self.basic_auth(before)?,
            "login": self.login.or(before["login"].as_bool()).unwrap_or(false),
            "guests": self.guests(before)?,
            "allow": self.allow,
            "deny": self.deny,
            "headers": self.headers.iter().map(|h| json!({ "name": h.name, "value": h.value })).collect::<Vec<_>>(),
            "securityHeaders": self.security_headers.unwrap_or(false),
            "corsOrigins": self.cors_origins,
            "wwwRedirect": self.www_redirect.as_deref().unwrap_or("none"),
            "gzip": self.gzip.unwrap_or(true),
            "cacheStatic": self.cache_static.unwrap_or(false),
            "redirects": redirects,
            "customDirectives": raw(&self.custom_directives, "customDirectives"),
            "caddyDirectives": raw(&self.caddy_directives, "caddyDirectives"),
            "traefikMiddlewares": raw(&self.traefik_middlewares, "traefikMiddlewares"),
        }))
    }
}

/// Why the site of a service was refused, on one line.
fn short(e: &anyhow::Error) -> String {
    static LEVEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[(emerg|error|warn)\] ").expect("the pattern is valid"));
    static FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" in /etc/nginx/serve/sites/[^ ]+$").expect("the pattern is valid"));
    let mut lines: Vec<String> = said(e).iter().map(|l| FILE.replace(&LEVEL.replace(l, ""), "").into_owned()).collect();
    lines.dedup();
    lines.truncate(3);
    if lines.is_empty() { "The proxy rejected the configuration.".into() } else { lines.join(" ") }
}

/// Saves something the site is made from and applies it. When the proxy refuses, what was there comes back.
async fn apply(call: &Call, id: &str, write: &'static str, next: Option<&Value>, before: Option<&Value>) -> anyhow::Result<()> {
    sqlx::query(write).bind(id).bind(next).execute(call.db()).await?;
    let Err(error) = proxy::sync_service(&call.app, id, None).await else { return Ok(()) };
    sqlx::query(write).bind(id).bind(before).execute(call.db()).await?;
    if let Err(e) = proxy::sync_service(&call.app, id, None).await {
        tracing::warn!("The site of {id} as it was: {e:#}");
    }
    Err(error)
}

async fn kind_of(call: &Call, service: &Service) -> Result<Kind> {
    let kind: String = sqlx::query_scalar("select proxy_kind from server where id = $1").bind(&service.server_id).fetch_one(call.db()).await?;
    Ok(Kind::read(&kind))
}

pub async fn update(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DomainsManage).await?;
    if !me.is_admin {
        return Err(told("Only organization admins can change HTTP options."));
    }
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    if service.r#type == "database" {
        return Err(told("Databases are reached over TCP; HTTP options do not apply."));
    }
    let mut input: Input = call.arg(1)?;
    input.check()?;
    let before: Option<Value> = sqlx::query_scalar("select proxy from service where id = $1").bind(&service.id).fetch_one(call.db()).await?;
    let was = before.clone().unwrap_or_default();
    let next = input.sealed(&was)?;
    if !me.is_instance_admin && ["customDirectives", "caddyDirectives", "traefikMiddlewares"].iter().any(|k| !next[*k].is_null() && next[*k] != was[*k]) {
        return Err(told("Only Root organization admins can add custom proxy directives."));
    }
    if let Err(e) = apply(call, &service.id, "update service set proxy = $2 where id = $1", Some(&next), before.as_ref()).await {
        return Err(told(if e.is::<proxy::Refused>() {
            format!("{} rejected these options: {}", kind_of(call, &service).await?.label(), short(&e))
        } else {
            format!("The proxy could not be updated: {}", proxy::explain(&e))
        }));
    }
    call.log_on(&me, &service, "service.proxy", format!("Updated HTTP options of {}", service.name)).await;
    Ok(Value::Null)
}

pub async fn save_custom(call: &Call) -> Done {
    let me = call.member().await?;
    if !me.is_instance_admin {
        return Err(told("Only Root organization admins can change the proxy configuration of a service."));
    }
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    if service.r#type == "database" {
        return Err(told("Databases are reached over TCP; the proxy does not serve them."));
    }
    let kind = kind_of(call, &service).await?;
    if kind == Kind::None {
        return Err(told("This server runs no proxy."));
    }
    let content: Option<String> = call.arg(1)?;
    if content.as_ref().is_some_and(|c| c.trim().is_empty() || c.encode_utf16().count() > 100_000 || c.contains('\0')) {
        return Err(told("Enter the configuration (at most 100,000 characters)."));
    }
    let before: Option<Value> = sqlx::query_scalar("select proxy_custom from service where id = $1").bind(&service.id).fetch_one(call.db()).await?;
    let mut next: Map<String, Value> = before.as_ref().and_then(|b| b.as_object().cloned()).unwrap_or_default();
    let reset = content.is_none();
    match content {
        Some(c) => next.insert(kind.id().into(), json!(c)),
        None => next.shift_remove(kind.id()),
    };
    let next = (!next.is_empty()).then_some(Value::Object(next));
    if let Err(e) = apply(call, &service.id, "update service set proxy_custom = $2 where id = $1", next.as_ref(), before.as_ref()).await {
        return Err(told(if e.is::<proxy::Refused>() {
            format!("{} rejected this configuration. Nothing was changed.\n{}", kind.label(), short(&e))
        } else {
            format!("The proxy could not be updated: {}", proxy::explain(&e))
        }));
    }
    let message = if reset { format!("Reset the proxy configuration of {}", service.name) } else { format!("Set a custom {} configuration for {}", kind.label(), service.name) };
    call.log_on(&me, &service, "service.proxy", message).await;
    Ok(Value::Null)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Maintenance {
    enabled: bool,
    title: Option<String>,
    message: Option<String>,
    allow: Option<Vec<String>>,
    retry_after_minutes: Option<i64>,
}

pub async fn set_maintenance(call: &Call) -> Done {
    let me: Member = call.member_who_can(Permission::ServicesDeploy).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    if service.r#type == "database" {
        return Err(told("Databases have no domains to put in maintenance."));
    }
    let m: Maintenance = call.arg(1)?;
    let (title, message) = (m.title.map(|t| t.trim().to_owned()), m.message.map(|t| t.trim().to_owned()));
    if title.as_ref().is_some_and(|t| t.encode_utf16().count() > 120) || message.as_ref().is_some_and(|t| t.encode_utf16().count() > 2000) {
        return Err(told("The text of the page is too long."));
    }
    let allow: Option<Vec<String>> = m.allow.map(|a| a.iter().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).collect());
    if allow.as_ref().is_some_and(|a| a.len() > 50 || !a.iter().all(|v| is_range(v))) {
        return Err(told("allow: Use IP addresses or CIDR ranges, like 203.0.113.7 or 10.0.0.0/8."));
    }
    let minutes = m.retry_after_minutes.map(|n| whole(n, "retryAfterMinutes", 1, 10_080)).transpose()?;
    let before: Option<Value> = sqlx::query_scalar("select maintenance from service where id = $1").bind(&service.id).fetch_one(call.db()).await?;
    let was = before.clone().unwrap_or_default();
    let or = |new: Option<Value>, key: &str, default: Value| new.unwrap_or_else(|| if was[key].is_null() { default } else { was[key].clone() });
    let was_on = was["enabled"] == true;
    let since = match m.enabled {
        true if was_on && !was["since"].is_null() => was["since"].clone(),
        true => json!(crate::instance::now_iso()),
        false => Value::Null,
    };
    let next = json!({
        "enabled": m.enabled,
        "title": or(title.map(Value::from), "title", json!("We'll be back soon")),
        "message": or(message.map(Value::from), "message", json!("We're doing some planned maintenance. Please check back in a few minutes.")),
        "allow": or(allow.map(Value::from), "allow", json!([])),
        "retryAfterMinutes": or(minutes.map(Value::from), "retryAfterMinutes", json!(10)),
        "since": since,
    });
    apply(call, &service.id, "update service set maintenance = $2 where id = $1", Some(&next), before.as_ref())
        .await
        .map_err(|e| told(format!("The proxy did not accept the maintenance page: {}", proxy::explain(&e))))?;
    if m.enabled != was_on {
        let (action, what) = if m.enabled { ("service.maintenance.on", "on") } else { ("service.maintenance.off", "off") };
        call.log(
            &me,
            Entry {
                project_id: Some(&service.project_id),
                target: Some(("service", &service.id)),
                action,
                message: format!("Turned {what} maintenance mode for {}", service.name),
                ..Entry::default()
            },
        )
        .await;
    }
    Ok(json!({ "enabled": m.enabled }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const APR1: [(&str, &str, &str); 2] =
        [("secret", "abcdefgh", "$apr1$abcdefgh$h9FWgUz3n9YxylKLlR5SQ/"), ("a very long password that has more than 16", "12345678", "$apr1$12345678$zPOCcHIG10DTaCenqhSnB/")];

    #[test]
    fn apr1_like_openssl() {
        // openssl passwd -apr1 -salt <salt> <password>
        for (password, salt, hash) in APR1 {
            assert_eq!(apr1_with(password.as_bytes(), salt), hash);
        }
        assert_ne!(apr1("x"), apr1("x"));
    }

    #[test]
    fn options() {
        let read = |v: Value| -> std::result::Result<Value, String> {
            let mut i: Input = serde_json::from_value(v).unwrap();
            i.check().and_then(|()| i.sealed(&json!({ "sticky": true, "caddyDirectives": "x" }))).map_err(|e| format!("{e:?}"))
        };
        let v = read(json!({ "allow": [" 1.2.3.4 "], "customDirectives": null })).unwrap();
        assert_eq!(
            (&v["allow"][0], &v["balancing"], &v["caddyDirectives"], &v["customDirectives"], &v["gzip"]),
            (&json!("1.2.3.4"), &json!("sticky"), &json!("x"), &Value::Null, &json!(true))
        );
        for bad in [
            json!({ "allow": ["1.2.3.4/33"] }),
            json!({ "headers": [{ "name": "Host", "value": "x" }] }),
            json!({ "headers": [{ "name": "X-A", "value": "a\nb" }] }),
            json!({ "headers": [{ "name": "X-A", "value": "a" }, { "name": "x-a", "value": "b" }] }),
            json!({ "corsOrigins": ["https://a.test/x"] }),
            json!({ "redirects": [{ "from": "/a b", "to": "/" }] }),
            json!({ "redirects": [{ "from": "/a", "to": "javascript:x" }] }),
            json!({ "customDirectives": "} server {" }),
            json!({ "traefikMiddlewares": "- a" }),
            json!({ "basicAuth": { "enabled": true, "username": "u" } }),
        ] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
    }
}
