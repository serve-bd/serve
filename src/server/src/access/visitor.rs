//! The address a visitor comes from.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::http::HeaderMap;
use ipnet::IpNet;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::{App, common::settings};

/// Cloudflare's proxy ranges when this release was made; the worker saves the current ones daily.
pub const CLOUDFLARE: [&str; 22] = [
    "173.245.48.0/20",
    "103.21.244.0/22",
    "103.22.200.0/22",
    "103.31.4.0/22",
    "141.101.64.0/18",
    "108.162.192.0/18",
    "190.93.240.0/20",
    "188.114.96.0/20",
    "197.234.240.0/22",
    "198.41.128.0/17",
    "162.158.0.0/15",
    "104.16.0.0/13",
    "104.24.0.0/14",
    "172.64.0.0/13",
    "131.0.72.0/22",
    "2400:cb00::/32",
    "2606:4700::/32",
    "2803:f800::/32",
    "2405:b500::/32",
    "2405:8100::/32",
    "2a06:98c0::/29",
    "2c0f:f248::/32",
];

/// How to read the visitor of the dashboard's proxy.
#[derive(Default)]
struct Trust {
    /// Proxies that vouch for the address before their own.
    ranges: Vec<IpNet>,
    /// Trusted proxies are on with another header than X-Forwarded-For: the proxy then passes the visitor's
    /// own X-Forwarded-For on, and says who it is in X-Real-IP.
    real_ip: bool,
}

/// Read on every sign-in: kept for a minute.
#[derive(Default)]
pub struct Visitors(Mutex<Option<(Instant, Arc<Trust>)>>);

impl Visitors {
    async fn trust(&self, app: &App) -> Arc<Trust> {
        let mut kept = self.0.lock().await;
        if let Some((at, trust)) = kept.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(60)) {
            let _ = at;
            return trust.clone();
        }
        // An unknown network trusts nobody: then the last address counts, which the proxy itself added.
        let trust = Arc::new(read(app).await.unwrap_or_default());
        *kept = Some((Instant::now(), trust.clone()));
        trust
    }
}

async fn read(app: &App) -> anyhow::Result<Trust> {
    let (kind, trusted): (String, Option<Value>) = sqlx::query_as("select proxy_kind, trusted_proxies from server where id = 'local'").fetch_one(&app.db).await?;
    let network = std::env::var("SERVE_NETWORK").unwrap_or_else(|_| "serve".into());
    // The network the proxy shares only with cloudflared.
    let mut ranges = addresses(app, &format!("{network}-tunnel"), |c| c.subnet).await?;
    let Some(t) = trusted.filter(|t| !t.is_null()) else { return Ok(Trust { ranges, real_ip: false }) };
    let header = t["header"].as_str().unwrap_or("x-forwarded-for");
    // With PROXY protocol the trusted ranges vouch for the connection, not for headers.
    if header != "proxy-protocol" {
        let parse = |list: &Value| list.as_array().into_iter().flatten().filter_map(|r| r.as_str()?.parse().ok()).collect::<Vec<IpNet>>();
        ranges.extend(parse(&t["ranges"]));
        if t["cloudflare"] == true {
            let saved = settings::get(&app.db, "cloudflareRanges").await?.map(|s| parse(&s["ranges"])).filter(|r| !r.is_empty());
            ranges.extend(saved.unwrap_or_else(|| CLOUDFLARE.iter().filter_map(|r| r.parse().ok()).collect()));
        }
        if t["machine"] == true {
            ranges.extend(addresses(app, &network, |c| c.gateway).await?);
        }
    }
    Ok(Trust { ranges, real_ip: header != "x-forwarded-for" && (kind == "nginx" || kind == "caddy") })
}

/// Addresses of a Docker network on this machine; none when it is not there.
async fn addresses(app: &App, network: &str, pick: impl Fn(bollard::models::IpamConfig) -> Option<String>) -> anyhow::Result<Vec<IpNet>> {
    let info = match app.docker.get()?.inspect_network(network, None).await {
        Ok(info) => info,
        Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let list = info.ipam.and_then(|i| i.config).unwrap_or_default();
    Ok(list.into_iter().filter_map(pick).filter_map(|a| a.parse().ok().or_else(|| a.parse::<IpAddr>().ok().map(IpNet::from))).collect())
}

/// An address from a header entry: "192.0.2.1:443", "[2001:db8::1]:443", "::ffff:192.0.2.1".
fn entry(text: &str) -> Option<IpAddr> {
    let text = text.trim();
    let ip = text.parse::<IpAddr>().ok().or_else(|| text.parse::<SocketAddr>().ok().map(|a| a.ip())).or_else(|| text.strip_prefix('[')?.strip_suffix(']')?.parse().ok())?;
    Some(ip.to_canonical())
}

/// The right-most address that is not a trusted proxy. Each trusted one vouches for the entry to its left;
/// anything further left is the visitor's own claim.
fn of_forwarded(header: &str, trusted: &[IpNet]) -> Option<IpAddr> {
    let mut entries = header.rsplit(',').peekable();
    while let Some(text) = entries.next() {
        let ip = entry(text)?;
        if entries.peek().is_none() || !trusted.iter().any(|r| r.contains(&ip)) {
            return Some(ip);
        }
    }
    None
}

/// The visitor as the dashboard's proxy resolved it, from the headers it forwarded.
pub async fn address(app: &App, headers: &HeaderMap) -> Option<IpAddr> {
    let trust = app.visitors.trust(app).await;
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty());
    let real = || text("x-real-ip").and_then(entry);
    if trust.real_ip {
        return real();
    }
    match text("x-forwarded-for") {
        Some(forwarded) => of_forwarded(forwarded, &trust.ranges),
        None => real(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn believes_trusted_proxies_only() {
        let trusted: Vec<IpNet> = vec!["10.0.0.0/8".parse().unwrap(), "2001:db8::/32".parse().unwrap()];
        for (header, visitor) in [
            ("1.1.1.1", Some("1.1.1.1")),
            ("9.9.9.9, 1.1.1.1", Some("1.1.1.1")),
            ("9.9.9.9, 1.1.1.1, 10.1.2.3", Some("1.1.1.1")),
            ("10.0.0.1, 10.0.0.2", Some("10.0.0.1")),
            ("1.1.1.1:443, [2001:db8::1]:80", Some("1.1.1.1")),
            ("::ffff:1.2.3.4", Some("1.2.3.4")),
            ("1.1.1.1, nonsense", None),
        ] {
            assert_eq!(of_forwarded(header, &trusted).map(|ip| ip.to_string()).as_deref(), visitor, "{header}");
        }
    }
}
