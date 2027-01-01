//! Settings of the instance.

use std::{net::Ipv4Addr, sync::LazyLock, time::Duration};

use regex::Regex;
use serde_json::{Map, Value, json};

use super::{Call, Done, Result, account::is_email, servers::is_domain, sized, told, whole};
use crate::{
    App,
    cloudflare::tunnels::{self, Tunnel},
    common::{activity::Entry, settings},
    domains::{
        certificates,
        dns::{self, Client, Kind, MARK},
    },
    git::github,
    instance,
    machine::LOCAL,
    proxy,
    worker::queue::{Job, enqueue},
};

/// The ones that a proxy has in its files.
const OF_PROXY: [&str; 6] = ["dashboardDomain", "dashboardHttps", "dashboardCertificateId", "dashboardTunnelId", "proxyCustomConfig", "dashboardAllowlist"];

/// The value to save; null for an empty text.
fn checked(key: &str, v: &Value) -> Result<Value> {
    static RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[0-9a-f:.]+(/\d{1,3})?$").expect("the pattern is valid"));
    let wrong = |why: &str| Err(told(format!("{key}: {why}")));
    let text = || v.as_str().map(str::trim).ok_or_else(|| told(format!("{key}: Use text")));
    let number = |min: i64, max: i64| v.as_i64().ok_or_else(|| told(format!("{key}: Use a whole number"))).and_then(|n| whole(n, key, min, max)).map(Value::from);
    Ok(match key {
        "instanceName" => sized(text()?, key, 1, 40, "Enter a name")?.into(),
        "serverIp" => match text()? {
            ip if ip.is_empty() || ip.parse::<Ipv4Addr>().is_ok() => ip.into(),
            _ => return wrong("Enter a valid IPv4 address"),
        },
        "wildcardDomain" | "dashboardDomain" => match text()?.to_lowercase() {
            d if d.is_empty() || is_domain(&d) => d.into(),
            _ => return wrong("Enter a valid domain like example.com"),
        },
        "acmeEmail" => match text()? {
            e if e.is_empty() || is_email(e) => e.into(),
            _ => return wrong("Enter a valid email"),
        },
        "dashboardCertificateId" | "dashboardTunnelId" if v.is_null() || v.is_string() => v.clone(),
        "timezone" => match text()? {
            z if z.parse::<chrono_tz::Tz>().is_ok() => z.into(),
            _ => return wrong("Choose a valid timezone"),
        },
        "proxyCustomConfig" => match v.as_str() {
            Some(t) if t.encode_utf16().count() <= 20_000 => v.clone(),
            _ => return wrong("Use at most 20000 characters"),
        },
        "dashboardAllowlist" => {
            let all: Vec<String> = serde_json::from_value(v.clone()).map_err(|_| told(format!("{key}: Use a list of addresses")))?;
            if all.len() > 100 {
                return wrong("Use at most 100 addresses");
            }
            let all: Vec<&str> = all.iter().map(|a| a.trim()).collect();
            if all.iter().any(|a| !RANGE.is_match(a)) {
                return wrong("Use an IP or CIDR range like 203.0.113.0/24");
            }
            json!(all)
        }
        "apiRateLimit" => number(0, 100_000)?,
        "cleanupIntervalHours" => number(1, 24 * 7)?,
        "cleanupDiskThreshold" => number(50, 99)?,
        "cleanupBuildCacheDays" => number(0, 90)?,
        _ if v.is_boolean() => v.clone(),
        _ => return wrong("Use true or false"),
    })
}

const KNOWN: [&str; 25] = [
    "instanceName",
    "serverIp",
    "wildcardDomain",
    "sslipFallback",
    "dashboardDomain",
    "dashboardHttps",
    "dashboardCertificateId",
    "acmeEmail",
    "acmeStaging",
    "allowOrganizationCreation",
    "domainVerification",
    "dashboardTunnelId",
    "dashboardWantsTunnel",
    "timezone",
    "proxyCustomConfig",
    "dashboardAllowlist",
    "apiEnabled",
    "apiRateLimit",
    "cleanupEnabled",
    "cleanupIntervalHours",
    "cleanupDiskThreshold",
    "cleanupBuildCacheDays",
    "cleanupUnusedImages",
    "cleanupUnusedVolumes",
    "cleanupUnusedNetworks",
];

/// The settings this works with, as they are now.
async fn now(app: &App) -> sqlx::Result<Map<String, Value>> {
    let keys: Vec<String> = OF_PROXY.iter().copied().chain(["acmeEmail", "rootOrganizationId", "onboardingDone"]).map(str::to_owned).collect();
    let mut all = settings::many(&app.db, &keys).await?;
    for (key, default) in [("dashboardHttps", json!(false)), ("proxyCustomConfig", json!("")), ("dashboardAllowlist", json!([]))] {
        all.entry(key).or_insert(default);
    }
    for key in keys {
        all.entry(key).or_insert(Value::Null);
    }
    Ok(all)
}

fn text(all: &Map<String, Value>, key: &str) -> Option<String> {
    all.get(key).and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_owned)
}

pub async fn save(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let app = &call.app;
    let input: Map<String, Value> = call.arg(0)?;
    let mut data = Map::new();
    for key in KNOWN {
        if let Some(v) = input.get(key) {
            data.insert(key.into(), checked(key, v)?);
        }
    }
    let mut patch: Map<String, Value> = data.iter().map(|(k, v)| (k.clone(), if v == "" { Value::Null } else { v.clone() })).collect();
    let before = now(app).await?;
    let root = text(&before, "rootOrganizationId");
    let next = |key: &str| if data.contains_key(key) { text(&data, key) } else { text(&before, key) };
    let domain = next("dashboardDomain");
    let mut tunnel_id = next("dashboardTunnelId");
    // No name, nothing to lead there.
    if tunnel_id.is_some() && domain.is_none() {
        tunnel_id = None;
        patch.insert("dashboardTunnelId".into(), Value::Null);
    }
    if !data.contains_key("dashboardWantsTunnel") && data.contains_key("dashboardTunnelId") {
        patch.insert("dashboardWantsTunnel".into(), tunnel_id.is_some().into());
    }
    if domain.is_none() {
        patch.insert("dashboardWantsTunnel".into(), false.into());
    }
    let changed = |keys: &[&str]| keys.iter().any(|k| data.contains_key(*k));
    if let (Some(id), Some(domain)) = (next("dashboardCertificateId"), &domain)
        && changed(&["dashboardCertificateId", "dashboardDomain"])
    {
        let found: Option<(String, Vec<String>, Option<String>, String)> =
            sqlx::query_as("select name, domains, organization_id, server_id from certificate where id = $1").bind(&id).fetch_optional(call.db()).await?;
        let Some((name, names, ..)) = found.filter(|(_, _, of, server)| *of == root && server == LOCAL) else {
            return Err(told("Choose a certificate of the Root organization on this server."));
        };
        if !proxy::covers(&names, domain) {
            return Err(told(format!("{name} does not cover {domain}.")));
        }
    }
    if domain.is_none() {
        patch.insert("dashboardCertificateId".into(), Value::Null);
    }
    if let (Some(id), Some(domain)) = (&tunnel_id, &domain)
        && changed(&["dashboardTunnelId", "dashboardDomain"])
    {
        let Some(t) = Tunnel::find(app, id).await?.filter(|t| t.server_id == LOCAL && t.service_id.is_none()) else {
            return Err(told("Choose a tunnel on the server the dashboard runs on."));
        };
        // Cloudflare reads what goes through: only Root's own account may.
        if Some(&t.organization_id) != root.as_ref() {
            return Err(told("Choose a tunnel of the Root organization."));
        }
        let c = Client::of_account(app, &t.cloudflare_account_id).await?;
        let Ok(Some(zone)) = c.zone_of(domain).await else { return Err(told(format!("{domain} is not in a zone of the tunnel's Cloudflare account."))) };
        c.point_at_tunnel(&zone, domain, &t.cf_tunnel_id, MARK).await.map_err(|e| told(format!("Could not point {domain} at the tunnel: {e:#}")))?;
        // Cloudflare has the HTTPS, so there is no certificate here.
        patch.insert("dashboardHttps".into(), false.into());
        patch.insert("dashboardCertificateId".into(), Value::Null);
    }
    // How this machine is reached is in its row.
    for (key, column) in [("serverIp", "public_ip"), ("wildcardDomain", "wildcard_domain")] {
        if let Some(v) = patch.remove(key) {
            sqlx::query(sqlx::AssertSqlSafe(format!("update server set {column} = $2 where id = $1"))).bind(LOCAL).bind(v.as_str()).execute(call.db()).await?;
        }
    }
    if let Some(v) = patch.remove("sslipFallback") {
        sqlx::query("update server set sslip_fallback = $2 where id = $1").bind(LOCAL).bind(v == true).execute(call.db()).await?;
    }
    settings::save_all(call.db(), &patch.iter().map(|(k, v)| (k.as_str(), v.clone())).collect::<Vec<_>>()).await?;
    let after = now(app).await?;
    follow(call, &before, &after).await?;
    // The setup guide saves each of its steps.
    if before["onboardingDone"] == true {
        call.log(&me, Entry { action: "server.settings", message: "Updated server settings".into(), ..Entry::default() }).await;
    }
    Ok(Value::Null)
}

/// What a change brings with it elsewhere.
async fn follow(call: &Call, before: &Map<String, Value>, after: &Map<String, Value>) -> Result<()> {
    let app = &call.app;
    let changed = |keys: &[&str]| keys.iter().any(|k| before.get(*k) != after.get(*k));
    let (old_tunnel, old_domain) = (text(before, "dashboardTunnelId"), text(before, "dashboardDomain"));
    let (tunnel, domain) = (text(after, "dashboardTunnelId"), text(after, "dashboardDomain"));
    // The name still leads to a tunnel that does not know it any more: visitors would get a 404 from Cloudflare.
    if let (Some(_), Some(old)) = (&old_tunnel, &old_domain)
        && !(tunnel.is_some() && domain.as_ref() == Some(old))
        && let Err(e) = forget_record(app, old, &text(before, "rootOrganizationId").unwrap_or_default()).await
    {
        tracing::warn!("The DNS record of {old}: {e:#}");
    }
    if old_tunnel != tunnel || old_domain != domain {
        let mut all: Vec<&String> = old_tunnel.iter().chain(&tunnel).collect();
        all.dedup();
        for id in all {
            if let Err(e) = tunnels::sync_routes(app, id).await {
                tracing::warn!("The routes of the tunnel {id}: {e:#}");
            }
        }
    }
    if changed(&["dashboardDomain", "dashboardHttps", "dashboardTunnelId"]) {
        let app = app.clone();
        tokio::spawn(async move {
            if let Err(e) = github::sync_webhooks(&app).await {
                tracing::warn!("The webhooks of the GitHub Apps: {e:#}");
            }
        });
    }
    if changed(&OF_PROXY) {
        enqueue(call.db(), Job { kind: "proxy.sync", payload: json!({}), ..Job::default() }).await?;
    }
    let (Some(domain), Some(root), Some(_)) = (domain, text(after, "rootOrganizationId"), text(after, "acmeEmail")) else { return Ok(()) };
    if after["dashboardHttps"] != true || text(after, "dashboardCertificateId").is_some() || tunnel.is_some() {
        return Ok(());
    }
    // Only the proxy here serves the dashboard.
    let found: Vec<(String, Vec<String>, String, String)> =
        sqlx::query_as("select id, domains, provider, status from certificate where organization_id = $1 and server_id = $2").bind(&root).bind(LOCAL).fetch_all(call.db()).await?;
    let covering: Vec<_> = found.iter().filter(|(_, names, ..)| proxy::covers(names, &domain)).collect();
    if covering.iter().any(|(.., status)| matches!(status.as_str(), "active" | "pending" | "issuing")) {
        return Ok(());
    }
    // One that failed or ran out is asked for again, so that there are not two.
    match covering.iter().find(|(_, _, provider, _)| provider != "custom") {
        Some((id, ..)) => certificates::ask(app, id, 2).await?,
        None => {
            certificates::request(app, &root, LOCAL, &format!("Dashboard ({domain})"), &[domain], "letsencrypt-http", None, 2).await?;
        }
    }
    Ok(())
}

/// Removes the record that led a name to a tunnel, when Serve made it.
async fn forget_record(app: &App, name: &str, organization_id: &str) -> anyhow::Result<()> {
    let Some(account) = dns::account_for(app, &[name.to_owned()], organization_id, Some(Kind::Cloudflare)).await? else { return Ok(()) };
    let c = Client::of_account(app, &account).await?;
    let Some(zone) = c.zone_of(name).await? else { return Ok(()) };
    for r in c.records(&zone, Some(name), Some("CNAME")).await? {
        if r.content.ends_with(".cfargotunnel.com") && r.comment.as_deref() == Some(MARK) {
            c.remove(&zone, &r.id).await?;
        }
    }
    Ok(())
}

/// The address the internet sees this machine at.
pub async fn find_public_ip() -> Option<String> {
    for url in ["https://api.ipify.org", "https://ifconfig.me/ip", "https://icanhazip.com"] {
        let asked = async { instance::http().get(url).header("user-agent", "curl/8").timeout(Duration::from_secs(4)).send().await?.text().await };
        if let Ok(ip) = asked.await
            && let Ok(ip) = ip.trim().parse::<Ipv4Addr>()
        {
            return Some(ip.to_string());
        }
    }
    None
}

pub async fn detect_ip(call: &Call) -> Done {
    call.instance_admin().await?;
    find_public_ip().await.map(Value::from).ok_or_else(|| told("Could not detect the public IP. Enter it manually."))
}

pub async fn check_dns(call: &Call) -> Done {
    call.instance_admin().await?;
    let found = dns::addresses_of(&call.text(0)?).await;
    let own: Option<String> = sqlx::query_scalar("select public_ip from server where id = $1").bind(LOCAL).fetch_optional(call.db()).await?.flatten();
    Ok(json!({ "pointsHere": own.is_some_and(|ip| found.contains(&ip)), "records": found }))
}

pub async fn finish_onboarding(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    settings::save(call.db(), "onboardingDone", Some(&json!(true))).await?;
    // Nobody was asked for one: certificates are the owner's until Settings say another.
    if settings::text(call.db(), "acmeEmail").await?.is_none() {
        settings::save(call.db(), "acmeEmail", Some(&json!(me.user.email))).await?;
    }
    Ok(Value::Null)
}
