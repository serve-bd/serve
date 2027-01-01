//! A server's proxy

use std::{collections::HashMap, sync::LazyLock};

use chrono::{DateTime, Utc};
use ipnet::IpNet;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    Call, Done, Failure, Result,
    http_options::{apr1, balanced},
    is_email, told, whole,
};
use crate::{
    access::session::Member,
    common::{activity::Entry, settings},
    compose::yaml,
    proxy::{self, Kind},
    servers::{self, Row},
    worker::queue::{self as jobs, Job},
};

/// What the proxy said, in lines a person can use: without its own name, the time and the process.
pub fn said(e: &anyhow::Error) -> Vec<String> {
    static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:nginx: )?(?:\d{4}/\d\d/\d\d [\d:]+ )?(?:(\[\w+\]) \d+#\d+: )?").expect("the pattern is valid"));
    let mut lines: Vec<String> = Vec::new();
    for line in proxy::explain(e).lines() {
        let line = HEAD.replace(line, |c: &regex::Captures<'_>| c.get(1).map_or_else(String::new, |l| format!("{} ", l.as_str())));
        let line = line.trim();
        let noise = line.is_empty()
            || line.contains("test failed")
            || line.contains("syntax is ok")
            || ["info", "warn", "debug"].iter().any(|l| line.starts_with(&format!("{{\"level\":\"{l}\"")));
        if !noise && !lines.iter().any(|l| l == line) {
            lines.push(line.to_owned());
        }
    }
    lines.truncate(6);
    lines
}

/// What the person reads when the proxy refused; anything else is an error of ours.
fn refused(e: anyhow::Error, what: &str) -> Failure {
    if e.is::<proxy::Refused>() { told(format!("{what}\n{}", said(&e).join("\n"))) } else { e.into() }
}

/// The server, for those who manage it.
async fn managed(call: &Call) -> Result<(Member, Row, String)> {
    let id = call.text(0)?;
    let (me, row) = servers::managed(&call.app, &call.headers, &id).await?;
    Ok((me, row, id))
}

/// The same, once the server can take changes.
async fn ready(call: &Call) -> Result<(Member, Row, String)> {
    let (me, row, id) = managed(call).await?;
    if !row.is_local && row.status != "ready" {
        return Err(told(format!("{} is not ready. Validate it first.", row.name)));
    }
    Ok((me, row, id))
}

async fn note(call: &Call, me: &Member, action: &'static str, message: String) -> Done {
    call.log(me, Entry { action, message, ..Entry::default() }).await;
    Ok(Value::Null)
}

pub async fn save_shared(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let text = call.text(0)?;
    if text.chars().count() > 20_000 {
        return Err(told("Keep custom configuration under 20,000 characters"));
    }
    proxy::apply_shared(&call.app, Some(&text)).await.map_err(|e| refused(e, "nginx rejected the configuration. Nothing was changed."))?;
    let value = (!text.trim().is_empty()).then(|| json!(text));
    settings::save(call.db(), "proxyCustomConfig", value.as_ref()).await?;
    note(call, &me, "server.proxy.config", "Updated custom proxy configuration".into()).await
}

pub async fn reload(call: &Call) -> Done {
    let (me, row, id) = managed(call).await?;
    proxy::reload_now(&call.app, &id).await.map_err(|e| refused(e, "The proxy rejected the configuration."))?;
    note(call, &me, "server.proxy.reload", format!("Reloaded the proxy on {}", row.name)).await
}

pub async fn restart(call: &Call) -> Done {
    let (me, row, id) = managed(call).await?;
    proxy::restart(&call.app, &id).await?;
    note(call, &me, "server.proxy.restart", format!("Restarted the proxy container on {}", row.name)).await
}

pub async fn rebuild(call: &Call) -> Done {
    let (me, row, id) = managed(call).await?;
    proxy::sync_server(&call.app, &id).await.map_err(|e| refused(e, "The proxy rejected the configuration."))?;
    note(call, &me, "server.proxy.rebuild", format!("Rebuilt the proxy configuration on {}", row.name)).await
}

pub async fn test(call: &Call) -> Done {
    let (.., id) = managed(call).await?;
    Ok(proxy::test(&call.app, &*call.app.machine(&id).await?).await?)
}

pub async fn site_file(call: &Call) -> Done {
    let (.., id) = managed(call).await?;
    let m = call.app.machine(&id).await?;
    proxy::read_site_file(&m, &call.text(1)?).await.map(Value::from).map_err(|_| told("This file no longer exists."))
}

pub async fn logs(call: &Call) -> Done {
    let (.., id) = managed(call).await?;
    let lines = proxy::log_lines(&*call.app.machine(&id).await?, 300, 0).await?;
    Ok(lines.into_iter().map(|(time, text)| if time.is_empty() { json!({ "text": text }) } else { json!({ "time": time, "text": text }) }).collect())
}

pub async fn stop(call: &Call) -> Done {
    let (me, row, id) = managed(call).await?;
    proxy::set_stopped(&call.app, &id, true).await?;
    note(call, &me, "server.proxy.stop", format!("Stopped the proxy on {}", row.name)).await
}

pub async fn start(call: &Call) -> Done {
    let (me, row, id) = managed(call).await?;
    proxy::set_stopped(&call.app, &id, false).await.map_err(|e| told(proxy::explain(&e)))?;
    note(call, &me, "server.proxy.start", format!("Started the proxy on {}", row.name)).await
}

/* Trusted proxies */

/// A range as it is written everywhere: its network, with the length; one so wide that anyone could claim any
/// address is refused.
/// `wide`: any length is fine.
pub fn trusted_range(text: &str, wide: bool) -> std::result::Result<String, String> {
    let text = text.trim();
    let wrong = || format!("{text} is not an IP address or CIDR range (like 203.0.113.0/24 or 2001:db8::/32).");
    let net: IpNet = text.parse().or_else(|_| text.parse::<std::net::IpAddr>().map(IpNet::from)).map_err(|_| wrong())?;
    // An IPv4 range written as IPv6.
    let net = match net {
        IpNet::V6(v6) if v6.prefix_len() >= 96 => v6.addr().to_ipv4_mapped().map_or(net, |v4| IpNet::new(v4.into(), v6.prefix_len() - 96).expect("the length is at most 32")),
        net => net,
    };
    let least = if net.addr().is_ipv4() { 8 } else { 16 };
    if !wide && net.prefix_len() < least {
        return Err(format!("{text} is too wide. Visitors could fake their IP. Use a range of /{least} or narrower."));
    }
    Ok(net.trunc().to_string())
}

#[derive(Deserialize)]
struct Trusted {
    ranges: Vec<String>,
    header: String,
    cloudflare: bool,
    #[serde(default)]
    machine: bool,
}

impl Trusted {
    fn checked(self) -> Result<Self> {
        if !["x-forwarded-for", "x-real-ip", "cf-connecting-ip", "true-client-ip", "proxy-protocol"].contains(&self.header.as_str()) {
            return Err(told("Choose the header your proxy sends."));
        }
        let mut ranges: Vec<String> = Vec::new();
        for r in self.ranges.iter().filter(|r| !r.trim().is_empty()) {
            let r = trusted_range(r, false).map_err(told)?;
            if !ranges.contains(&r) {
                ranges.push(r);
            }
        }
        if ranges.len() > 100 {
            return Err(told("List at most 100 ranges."));
        }
        if self.header == "proxy-protocol" && self.cloudflare {
            return Err(told("Cloudflare's proxy does not send PROXY protocol. Choose a header for Cloudflare."));
        }
        if ranges.is_empty() && !self.cloudflare && !self.machine {
            return Err(told("Add the IP ranges of your proxy, or choose Cloudflare or a proxy on this machine."));
        }
        Ok(Self { ranges, ..self })
    }

    fn said(&self) -> String {
        let count = self.ranges.len();
        let mut parts = vec![format!("{count} range{}", if count == 1 { "" } else { "s" })];
        if self.cloudflare {
            parts.push("Cloudflare".into());
        }
        if self.machine {
            parts.push("this machine".into());
        }
        let header = match self.header.as_str() {
            "x-forwarded-for" => "X-Forwarded-For",
            "x-real-ip" => "X-Real-IP",
            "cf-connecting-ip" => "CF-Connecting-IP",
            "true-client-ip" => "True-Client-IP",
            _ => "PROXY protocol",
        };
        format!("{}, {header}", parts.join(" and "))
    }
}

pub async fn save_trusted(call: &Call) -> Done {
    let (me, row, id) = managed(call).await?;
    let next = call.arg::<Option<Trusted>>(1)?.map(Trusted::checked).transpose()?;
    if !row.is_local && row.status != "ready" {
        return Err(told(format!("{} is not ready. Validate it first.", row.name)));
    }
    let m = call.app.machine(&id).await?;
    let (http, https) = m.proxy_ports();
    if next.as_ref().is_some_and(|n| n.machine) && (http == 80 || https == 443) {
        return Err(told(
            "The proxy uses ports 80 and 443, so no other proxy on this machine is in front of it. Move it to other ports in Proxy ports first, and let the proxy in front own 80 and 443.",
        ));
    }
    let value = next.as_ref().map(|n| {
        let mut v = json!({ "ranges": n.ranges, "header": n.header, "cloudflare": n.cloudflare });
        if n.machine {
            v["machine"] = json!(true);
        }
        v
    });
    let _turn = proxy::turn(&format!("settings:{id}")).await;
    proxy::change_settings(&call.app, &id, "trusted_proxies", value.as_ref()).await.map_err(|e| {
        if e.is::<proxy::Refused>() {
            told(format!("The proxy rejected these settings. Nothing was changed.\n{}", said(&e).join("\n")))
        } else {
            told(format!("The change could not be applied: {}", proxy::explain(&e)))
        }
    })?;
    let message = next.map_or_else(|| format!("Turned off trusted proxies on {}", row.name), |n| format!("Trusted proxies on {}: {}", row.name, n.said()));
    note(call, &me, "server.proxy.trusted", message).await
}

/* Another kind, and the settings of each */

pub async fn set_kind(call: &Call) -> Done {
    let (me, row, id) = managed(call).await?;
    let wanted = call.text(1)?;
    let kind = Kind::read(&wanted);
    if kind.id() != wanted {
        return Err(told("Unknown proxy."));
    }
    ready(call).await?;
    let state: Option<Value> = sqlx::query_scalar("select proxy_switch from server where id = $1").bind(&id).fetch_one(call.db()).await?;
    let began = |s: &Value| s["startedAt"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok());
    if state.is_some_and(|s| s["state"] == "running" && began(&s).is_some_and(|t| Utc::now() - t < chrono::Duration::minutes(10))) {
        return Err(told("A proxy switch is already running on this server."));
    }
    let queued = json!({ "state": "running", "from": row.proxy_kind, "to": wanted, "startedAt": crate::instance::now_iso(), "log": "Queued\n" });
    sqlx::query("update server set proxy_switch = $2 where id = $1").bind(&id).bind(queued).execute(call.db()).await?;
    let key = format!("proxy:{id}");
    jobs::enqueue(call.db(), Job { kind: "proxy.switch", payload: json!({ "serverId": id, "to": wanted }), key: Some(&key), ..Job::default() }).await?;
    note(call, &me, "server.proxy.switch", format!("Switching {} to {}", row.name, kind.label())).await
}

pub async fn switch_state(call: &Call) -> Done {
    let (.., id) = managed(call).await?;
    let (kind, state): (String, Option<Value>) = sqlx::query_as("select proxy_kind, proxy_switch from server where id = $1").bind(&id).fetch_one(call.db()).await?;
    Ok(json!({ "kind": kind, "switch": state }))
}

/// One change of the settings: who makes it, and what they are now. No other change runs until it is done.
struct Change<'a> {
    call: &'a Call,
    me: Member,
    row: Row,
    kind: Kind,
    before: Value,
    _turn: tokio::sync::OwnedMutexGuard<()>,
}

impl<'a> Change<'a> {
    async fn begin(call: &'a Call, kind: Option<Kind>) -> Result<Self> {
        let (_, _, id) = managed(call).await?;
        let turn = proxy::turn(&format!("settings:{id}")).await;
        let (me, row, _) = ready(call).await?;
        let kind = kind.unwrap_or_else(|| Kind::read(&row.proxy_kind));
        Ok(Self { call, me, kind, before: row.proxy_config.clone(), row, _turn: turn })
    }

    /// The second argument names the kind.
    async fn of_kind(call: &'a Call) -> Result<Self> {
        let wanted = call.text(1)?;
        let kind = Kind::read(&wanted);
        let change = Self::begin(call, Some(kind)).await?;
        if kind == Kind::None && wanted == "none" {
            return Err(told("This server runs no proxy."));
        }
        if kind.id() == wanted { Ok(change) } else { Err(told("Unknown proxy.")) }
    }

    fn own(&self) -> Map<String, Value> {
        self.before[self.kind.id()].as_object().cloned().unwrap_or_default()
    }

    /// The settings with these for this kind.
    fn with(&self, own: Map<String, Value>) -> Value {
        let mut next = self.before.as_object().cloned().unwrap_or_default();
        next.insert(self.kind.id().into(), Value::Object(own));
        Value::Object(next)
    }

    /// Files may name only so many ports of the machine.
    async fn check_ports(&self, files: &Value) -> Result<()> {
        let protocol = self.row.trusted_proxies.as_ref().is_some_and(|t| t["header"] == "proxy-protocol");
        if proxy::host_ports(self.kind, files, protocol).len() > proxy::MOST_HOST_PORTS {
            return Err(told(format!("Custom files can reach at most {} ports of this machine.", proxy::MOST_HOST_PORTS)));
        }
        Ok(())
    }

    /// Traefik asks for certificates with an account of the server's owner only.
    async fn check_dns(&self, next: &Value) -> Result<()> {
        let own = &next["traefik"];
        let Some(id) = own["cloudflareAccountId"].as_str().filter(|i| !i.is_empty() && own["acmeChallenge"] == "dns-cloudflare") else { return Ok(()) };
        let owner = match &self.row.owner_organization_id {
            Some(owner) => Some(owner.clone()),
            None => settings::root_organization(self.call.db()).await?,
        };
        let kind: Option<String> =
            sqlx::query_scalar("select c.auth_type from cloudflare_account a join cloudflare_credential c on c.id = a.credential_id where a.id = $1 and a.organization_id = $2")
                .bind(id)
                .bind(owner)
                .fetch_optional(self.call.db())
                .await?;
        match kind.as_deref() {
            Some("token") => Ok(()),
            Some(_) => Err(told("Traefik needs a Cloudflare account connected with an API token. An account connected with Cloudflare sign-in has a token that expires.")),
            None => Err(told("DNS account not found.")),
        }
    }

    /// Applies and saves the new settings. `what` they are, for the person when the proxy refuses them.
    async fn apply(self, next: &Value, what: &str, note: &str, message: Option<String>) -> Done {
        let id = &self.row.id;
        proxy::change_settings(&self.call.app, id, "proxy_config", Some(next)).await.map_err(|e| {
            let said = said(&e).join("\n");
            told(if e.is::<proxy::Refused>() {
                format!("{} rejected {what}. Nothing was changed.\n{said}", self.kind.label())
            } else {
                format!("The change could not be applied: {said}")
            })
        })?;
        if let Err(e) = proxy::remember(self.call.db(), id, &self.before, next, note, &self.me.user.id).await {
            tracing::error!("The history of the proxy settings: {e}");
        }
        self.call.log(&self.me, Entry { action: "server.proxy.config", message: message.unwrap_or_else(|| note.to_owned()), ..Entry::default() }).await;
        Ok(Value::Null)
    }
}

/// Checks one setting by its name. None: it is not one of this kind's.
fn setting(kind: Kind, key: &str, v: &Value) -> Result<Option<Value>> {
    let number = |min: i64, max: i64| {
        if v.is_null() { Ok(Value::Null) } else { whole(v.as_i64().ok_or_else(|| told(format!("{key}: Use a whole number")))?, "", min, max).map(Value::from) }
    };
    let flag = || v.as_bool().map(Value::from).ok_or_else(|| told(format!("{key}: Turn it on or off")));
    let one_of = |all: &[&str]| v.as_str().filter(|v| all.contains(v)).map(Value::from).ok_or_else(|| told(format!("{key}: Choose one of {}", all.join(", "))));
    let levels = ["DEBUG", "INFO", "WARN", "ERROR"];
    let text = v.as_str().unwrap_or_default();
    Ok(Some(match (kind, key) {
        (_, "defaults") => defaults(v)?,
        (Kind::Nginx, "workerConnections") => number(256, 262_144)?,
        (Kind::Nginx, "maxBodySize") => {
            let text = text.trim();
            if v.is_null() {
                Value::Null
            } else if is_size(text) {
                json!(text)
            } else {
                return Err(told("Use a size like 100m"));
            }
        }
        (Kind::Nginx, "keepaliveTimeout" | "proxyConnectTimeout") => number(1, 3600)?,
        (Kind::Nginx, "proxyReadTimeout") | (Kind::Caddy, "readTimeout" | "writeTimeout" | "idleTimeout") => number(1, 86_400)?,
        (Kind::Nginx, "gzipLevel") => number(1, 9)?,
        (Kind::Nginx, "serverTokens") | (Kind::Caddy, "http3") | (Kind::Traefik, "accessLog" | "metrics") => flag()?,
        (Kind::Caddy | Kind::Traefik, "logLevel") => one_of(&levels)?,
        (Kind::Caddy, "email") => {
            if text.is_empty() {
                Value::Null
            } else if is_email(text) {
                json!(text)
            } else {
                return Err(told("Enter a valid email"));
            }
        }
        (Kind::Caddy, "rawGlobal") => {
            if text.contains('\0') || text.len() > 20_000 {
                return Err(told("Invalid settings."));
            }
            if !balanced(text) {
                return Err(told("Braces { } must be balanced"));
            }
            if text.trim().is_empty() { Value::Null } else { json!(text.trim()) }
        }
        (Kind::Traefik, "acmeChallenge") => one_of(&["http", "tls", "dns-cloudflare"])?,
        (Kind::Traefik, "cloudflareAccountId") if v.is_null() || v.is_string() => v.clone(),
        _ => return Ok(None),
    }))
}

pub fn is_size(text: &str) -> bool {
    static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{1,6}[kmgKMG]?$").expect("the pattern is valid"));
    SIZE.is_match(text)
}

fn defaults(v: &Value) -> Result<Value> {
    let mut out = Map::new();
    for key in ["catchAll", "unknownRedirect", "unavailablePage", "httpsRedirect"] {
        let v = &v[key];
        if key == "unknownRedirect" {
            let text = v.as_str().unwrap_or_default().trim();
            if let Some(problem) = Some(text).filter(|t| !t.is_empty()).and_then(proxy::redirect_problem) {
                return Err(told(problem));
            }
            out.insert(key.into(), if text.is_empty() { Value::Null } else { json!(text) });
        } else if let Some(on) = v.as_bool() {
            out.insert(key.into(), json!(on));
        }
    }
    Ok(Value::Object(out))
}

#[derive(Deserialize)]
struct Dashboard {
    enabled: bool,
    hostname: Option<String>,
    username: Option<String>,
    password: Option<String>,
}

impl Dashboard {
    /// The saved form, with the password from before when none was typed.
    fn sealed(self, saved: &Value) -> Result<Value> {
        static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$").expect("the pattern is valid"));
        let host = self.hostname.map(|h| h.trim().to_lowercase());
        let user = self.username.map(|u| u.trim().to_owned());
        if host.as_ref().is_some_and(|h| !HOST.is_match(h)) {
            return Err(told("Enter a hostname like traefik.example.com"));
        }
        if user.as_ref().is_some_and(|u| !is_user_name(u)) {
            return Err(told("Use letters, digits, . _ @ or -"));
        }
        let password = self.password.as_deref();
        if password.is_some_and(|p| p.encode_utf16().count() < 8) {
            return Err(told("Use at least 8 characters"));
        }
        if password.is_some_and(|p| p.encode_utf16().count() > 128) {
            return Err(told("Use at most 128 characters"));
        }
        if !self.enabled {
            let mut saved = saved.clone();
            if saved.is_object() {
                saved["enabled"] = json!(false);
            }
            return Ok(saved);
        }
        let (Some(host), Some(user)) = (host, user) else { return Err(told("Enter a hostname and user name for the Traefik dashboard.")) };
        let hash = match password {
            Some(p) => json!(apr1(p)),
            None if saved["username"] == user.as_str() => saved["passwordHash"].clone(),
            None => return Err(told("Enter a password for the Traefik dashboard.")),
        };
        Ok(json!({ "enabled": true, "hostname": host, "username": user, "passwordHash": hash }))
    }
}

pub fn is_user_name(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._@-".contains(&b))
}

pub async fn save_settings(call: &Call) -> Done {
    let change = Change::of_kind(call).await?;
    let input: Map<String, Value> = call.arg(2)?;
    let mut own = change.own();
    if change.kind == Kind::Traefik {
        let saved = own.get("dashboard").cloned().unwrap_or_default();
        let dashboard = match input.get("dashboard").filter(|d| !d.is_null()) {
            Some(d) => serde_json::from_value::<Dashboard>(d.clone()).map_err(|_| told("Invalid settings."))?.sealed(&saved)?,
            None => saved,
        };
        own.insert("dashboard".into(), dashboard);
    }
    for (key, value) in &input {
        if let Some(value) = setting(change.kind, key, value)? {
            own.insert(key.clone(), value);
        }
    }
    let next = change.with(own);
    if change.kind == Kind::Traefik {
        change.check_dns(&next).await?;
    }
    let note = format!("Updated {} settings", change.kind.label());
    change.apply(&next, "these settings", &note, None).await
}

pub async fn save_defaults(call: &Call) -> Done {
    let change = Change::of_kind(call).await?;
    let given = defaults(&call.arg(2)?)?;
    let on = |key: &str| given[key] != false;
    let redirect = if on("catchAll") { given["unknownRedirect"].clone() } else { Value::Null };
    let mut own = change.own();
    own.insert(
        "defaults".into(),
        json!({ "catchAll": on("catchAll"), "unknownRedirect": redirect, "unavailablePage": on("unavailablePage"), "httpsRedirect": on("httpsRedirect") }),
    );
    let note = format!("Updated {} built-in defaults", change.kind.label());
    let next = change.with(own);
    change.apply(&next, "the change", &note, None).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    original_name: Option<String>,
    name: String,
    content: String,
}

pub async fn save_file(call: &Call) -> Done {
    let change = Change::of_kind(call).await?;
    let file: File = call.arg(2)?;
    let name = file.name.trim().to_lowercase();
    if file.content.contains('\0') {
        return Err(told("The file contains invalid characters"));
    }
    if file.content.encode_utf16().count() > 100_000 {
        return Err(told("Use at most 100000 characters"));
    }
    if !proxy::is_own_file(&name, change.kind) {
        let hint = match change.kind {
            Kind::Caddy => "Use a name like my-site.caddy.",
            Kind::Traefik => "Use a name like my-routes.yaml.",
            _ => "Use a name like my-rules.conf.",
        };
        return Err(told(format!("Invalid file name. {hint} Lowercase letters, digits, dots, dashes and underscores only.")));
    }
    if change.kind == Kind::Traefik {
        yaml::parse_any(&file.content).map_err(|_| told("The YAML is not valid: The file must be a YAML map (for example http: routers: …)."))?;
    }
    let mut own = change.own();
    let mut files: Vec<Value> = own.get("files").and_then(Value::as_array).cloned().unwrap_or_default();
    let original = file.original_name.filter(|n| !n.is_empty());
    if files.iter().any(|f| f["name"] == name.as_str() && f["name"].as_str() != original.as_deref()) {
        return Err(told(format!("A file named {name} already exists.")));
    }
    let saved = json!({ "name": name, "content": file.content });
    match files.iter().position(|f| original.is_some() && f["name"].as_str() == original.as_deref()) {
        Some(i) => files[i] = saved,
        None => files.push(saved),
    }
    if files.len() > 50 {
        return Err(told("Keep at most 50 custom files."));
    }
    let files = Value::Array(files);
    change.check_ports(&files).await?;
    own.insert("files".into(), files);
    let note = format!("Saved {} file {name}", change.kind.label());
    let next = change.with(own);
    change.apply(&next, &format!("the file {name}"), &note, None).await
}

pub async fn delete_file(call: &Call) -> Done {
    let change = Change::of_kind(call).await?;
    let name = call.text(2)?;
    let mut own = change.own();
    let files: Vec<Value> = own.get("files").and_then(Value::as_array).into_iter().flatten().filter(|f| f["name"] != name.as_str()).cloned().collect();
    own.insert("files".into(), json!(files));
    let note = format!("Deleted {} file {name}", change.kind.label());
    let next = change.with(own);
    change.apply(&next, "the change", &note, None).await
}

#[derive(Deserialize)]
struct Variable {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct Container {
    image: Option<String>,
    args: Option<Vec<String>>,
    env: Option<Vec<Variable>>,
    volumes: Option<Vec<String>>,
    ports: Option<Vec<String>>,
}

impl Container {
    /// The saved form. A variable without a value keeps its saved one.
    fn sealed(self, call: &Call, saved: &Value) -> Result<Value> {
        static IMAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._/:@-]{0,200}$").expect("the pattern is valid"));
        static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,63}$").expect("the pattern is valid"));
        static VOLUME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^:\s]+:/[^:\s]*(:(ro|rw))?$").expect("the pattern is valid"));
        static PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]{1,3}(\.[0-9]{1,3}){3}:)?[0-9]{1,5}:([0-9]{1,5})(/(tcp|udp))?$").expect("the pattern is valid"));
        let trimmed = |list: Option<Vec<String>>| list.unwrap_or_default().into_iter().map(|v| v.trim().to_owned()).collect::<Vec<_>>();
        let image = self.image.map(|i| i.trim().to_owned());
        if image.as_ref().is_some_and(|i| !IMAGE.is_match(i)) {
            return Err(told("Use an image like caddy:2.10-alpine"));
        }
        let args = self.args.unwrap_or_default();
        if args.iter().any(|a| a.contains(['\n', '\r', '\0']) || a.len() > 500) {
            return Err(told("One argument per line"));
        }
        let given = self.env.unwrap_or_default();
        let (volumes, ports) = (trimmed(self.volumes), trimmed(self.ports));
        if args.len() > 50 || given.len() > 50 || volumes.len() > 20 || ports.len() > 20 {
            return Err(told("Invalid container settings."));
        }
        if given.iter().any(|v| !NAME.is_match(v.name.trim())) {
            return Err(told("Variable names use letters, digits and _"));
        }
        if volumes.iter().any(|v| !VOLUME.is_match(v)) {
            return Err(told("Use host-or-volume:/container/path[:ro]"));
        }
        if ports.iter().any(|p| !PORT.is_match(p)) {
            return Err(told("Use host:container[/udp], like 8404:8404"));
        }
        let before: HashMap<&str, &Value> = saved["env"].as_array().into_iter().flatten().filter_map(|e| Some((e["name"].as_str()?, &e["value"]))).collect();
        let mut env: Vec<Value> = Vec::new();
        for v in given {
            let name = v.name.trim();
            if env.iter().any(|e| e["name"] == name) {
                return Err(told(format!("The variable {name} is listed twice.")));
            }
            let value = if v.value.is_empty() {
                before.get(name).map(|v| (*v).clone()).ok_or_else(|| told(format!("Enter a value for {name}.")))?
            } else {
                json!(call.app.cipher.encrypt(&v.value))
            };
            env.push(json!({ "name": name, "value": value }));
        }
        for p in ports.iter().filter(|p| !p.ends_with("/udp")) {
            let inside = &PORT.captures(p).expect("it was checked above")[3];
            if inside == "80" || inside == "443" {
                return Err(told(format!("Container port {inside} is already published. Change the proxy ports on the Domains page instead.")));
            }
        }
        let args: Vec<String> = args.into_iter().filter(|a| !a.is_empty()).collect();
        Ok(json!({ "image": image.filter(|i| !i.is_empty()), "args": args, "env": env, "volumes": volumes, "ports": ports }))
    }
}

pub async fn save_container(call: &Call) -> Done {
    let change = Change::of_kind(call).await?;
    let mut own = change.own();
    let input: Option<Container> = call.arg(2)?;
    let label = change.kind.label();
    let note = if input.is_none() { format!("Reset the {label} container") } else { format!("Updated the {label} container") };
    match input {
        Some(c) => {
            let sealed = c.sealed(call, own.get("container").unwrap_or(&Value::Null))?;
            own.insert("container".into(), sealed);
        }
        None => {
            own.remove("container");
        }
    }
    let next = change.with(own);
    change.apply(&next, "the container settings", &note, None).await
}

pub async fn restore(call: &Call) -> Done {
    let change = Change::begin(call, None).await?;
    let row: Option<(String, Value)> =
        sqlx::query_as("select note, config from proxy_history where id = $1 and server_id = $2").bind(call.text(1)?).bind(&change.row.id).fetch_optional(call.db()).await?;
    let (before, config) = row.ok_or_else(|| told("This change is no longer in the history."))?;
    if change.kind == Kind::None {
        return Err(told("Unknown proxy."));
    }
    change.check_ports(&config[change.kind.id()]["files"]).await?;
    change.check_dns(&config).await?;
    let note = if before.starts_with("Went back") { "Undid going back".to_owned() } else { format!("Went back to before \"{before}\"") };
    let message = format!("Proxy settings of {}: {note}", change.row.name);
    change.apply(&config, "the earlier settings", &note, Some(message)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let r = |t: &str| trusted_range(t, false).unwrap_or_else(|e| e);
        assert_eq!(r(" 203.0.113.9/24 "), "203.0.113.0/24");
        assert_eq!((r("192.0.2.1").as_str(), r("::ffff:192.0.2.1").as_str(), r("2001:DB8::1/32").as_str()), ("192.0.2.1/32", "192.0.2.1/32", "2001:db8::/32"));
        assert!(r("10.0.0.0/7").contains("too wide") && r("::/0").contains("/16 or narrower") && r("x").contains("is not an IP address"));
    }

    #[test]
    fn what_nginx_said() {
        let text = "2027/01/01 10:00:00 [emerg] 33#33: unknown directive \"x\" in /etc/nginx/a.conf:1\nnginx: configuration file /etc/nginx/nginx.conf test failed\nnginx: [emerg] unknown directive \"x\" in /etc/nginx/a.conf:1";
        assert_eq!(said(&proxy::Refused(text.into()).into()), ["[emerg] unknown directive \"x\" in /etc/nginx/a.conf:1"]);
    }
}
