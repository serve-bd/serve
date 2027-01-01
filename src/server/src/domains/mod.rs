//! Whose a domain is, and how servers are reached

pub mod certificates;
pub mod dns;

use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use crate::{
    App,
    common::{ids::new_id, net::component, settings},
    domains::dns::{Client, Kind},
    instance,
    machine::LOCAL,
};

const LABEL: &str = "_serve-verify";

/// The text of the TXT record that proves an organization has a domain. Nobody can guess another one's.
pub fn proof(app: &App, organization_id: &str) -> String {
    format!("serve-verify={}", app.cipher.keyed(&format!("domain-verify:{organization_id}")))
}

/// A name and those above it, down to two parts: a.b.example.com, b.example.com, example.com.
fn above(name: &str) -> Vec<String> {
    let name = name.to_lowercase();
    let parts: Vec<&str> = name.trim_start_matches("*.").trim_end_matches('.').split('.').collect();
    (0..parts.len().saturating_sub(1)).map(|i| parts[i..].join(".")).collect()
}

/// Names Serve gives out itself need no proof.
fn is_given_out(name: &str, wildcards: &[String]) -> bool {
    let name = name.to_lowercase();
    let name = name.trim_start_matches("*.");
    name.ends_with(".sslip.io")
        || name.ends_with(".nip.io")
        || wildcards.iter().any(|w| {
            let base = w.to_lowercase();
            let base = base.trim_start_matches("*.");
            !base.is_empty() && name.ends_with(&format!(".{base}"))
        })
}

/// The TXT records of a name, asked over HTTPS so that a new one is seen at once.
async fn texts(name: &str) -> Vec<String> {
    let base = std::env::var("SERVE_DNS_QUERY_URL").unwrap_or_else(|_| "https://cloudflare-dns.com/dns-query".into());
    let url = format!("{base}?name={}&type=TXT", component(name));
    let Ok(res) = instance::http().get(url).header("accept", "application/dns-json").timeout(Duration::from_secs(5)).send().await else { return Vec::new() };
    let answer: Value = res.json().await.unwrap_or_default();
    // A long text comes in several quoted parts.
    let plain = |v: &str| v.split('"').enumerate().filter(|(i, _)| i % 2 == 1 || !v.contains('"')).map(|(_, p)| p).collect::<String>();
    answer["Answer"].as_array().into_iter().flatten().filter(|a| a["type"] == 16).filter_map(|a| a["data"].as_str().map(plain)).collect()
}

#[derive(Debug, PartialEq)]
pub enum Ownership {
    /// How it is known, and for which name.
    Verified(&'static str, Option<String>),
    /// The record that would prove it: name and text.
    Unknown(String, String),
}

impl Ownership {
    pub fn answer(&self) -> Value {
        match self {
            Self::Verified(via, None) => json!({ "verified": true, "via": via }),
            Self::Verified(via, Some(name)) => json!({ "verified": true, "via": via, "name": name }),
            Self::Unknown(name, value) => json!({ "verified": false, "recordName": name, "recordValue": value }),
        }
    }

    /// What the person has to do; None when nothing.
    pub fn problem(&self, hostname: &str) -> Option<String> {
        let Self::Unknown(name, value) = self else { return None };
        let host = hostname.trim_start_matches("*.");
        Some(format!(
            "Prove you own {host}: add a TXT record named {name} with the value {value} (a record on a parent domain like _serve-verify.example.com covers all its subdomains), then try again."
        ))
    }
}

/// Whether an organization may use a domain: it is Root or the check is off, Serve gave the name out, it was
/// proven before (a name above it counts), a TXT record says so, or the zone is in its Cloudflare account. A
/// new proof is remembered.
pub async fn ownership(app: &App, organization_id: &str, is_root: bool, name: &str) -> anyhow::Result<Ownership> {
    if is_root {
        return Ok(Ownership::Verified("root", None));
    }
    if settings::get(&app.db, "domainVerification").await? == Some(Value::Bool(false)) {
        return Ok(Ownership::Verified("off", None));
    }
    if !name.starts_with("*.") {
        let wildcards: Vec<String> = sqlx::query_scalar(
            "select wildcard_domain from server where wildcard_domain is not null and (owner_organization_id = $1 or organization_ids is null or $1 = any(organization_ids))",
        )
        .bind(organization_id)
        .fetch_all(&app.db)
        .await?;
        if is_given_out(name, &wildcards) {
            return Ok(Ownership::Verified("exempt", None));
        }
    }
    let names = above(name);
    let known: Option<String> = sqlx::query_scalar("select name from verified_domain where organization_id = $1 and name = any($2) limit 1")
        .bind(organization_id)
        .bind(&names)
        .fetch_optional(&app.db)
        .await?;
    if known.is_some() {
        return Ok(Ownership::Verified("verified", known));
    }
    let remember = async |name: &str, method: &'static str| {
        let add = "insert into verified_domain (id, organization_id, name, method) values ($1, $2, $3, $4) on conflict do nothing";
        sqlx::query(add).bind(new_id()).bind(organization_id).bind(name).bind(method).execute(&app.db).await?;
        anyhow::Ok(Ownership::Verified(method, Some(name.to_owned())))
    };
    let value = proof(app, organization_id);
    for name in &names {
        if texts(&format!("{LABEL}.{name}")).await.iter().any(|t| t.trim() == value) {
            return remember(name, "txt").await;
        }
    }
    let accounts: Vec<String> =
        sqlx::query_scalar("select id from cloudflare_account where organization_id = $1 and provider = $2").bind(organization_id).bind("cloudflare").fetch_all(&app.db).await?;
    for id in accounts {
        let Ok(client) = Client::of_account(app, &id).await else { continue };
        debug_assert!(client.kind == Kind::Cloudflare);
        // A zone that is not active proves nothing: anyone can add one.
        if let Some(zone) = client.zones().await.unwrap_or_default().into_iter().filter(|z| z.active && names.contains(&z.name)).max_by_key(|z| z.name.len()) {
            return remember(&zone.name, "cloudflare").await;
        }
    }
    Ok(Ownership::Unknown(format!("{LABEL}.{}", names.first().map_or(name, String::as_str)), value))
}

/// Why nobody may take this name: it is the dashboard's, or a wildcard over it.
pub async fn dashboard_conflict(app: &App, is_root: bool, name: &str) -> sqlx::Result<Option<&'static str>> {
    let own = std::env::var("BETTER_AUTH_URL").ok().and_then(|u| Url::parse(&u).ok()?.host_str().map(str::to_lowercase));
    let reserved: Vec<String> = settings::text(&app.db, "dashboardDomain").await?.map(|d| d.to_lowercase()).into_iter().chain(own).collect();
    if reserved.iter().any(|r| r == name) {
        return Ok(Some("That is the dashboard's own domain."));
    }
    if let Some(end) = name.strip_prefix('*').filter(|e| e.starts_with('.') && !is_root)
        && reserved.iter().any(|r| r.strip_suffix(end).is_some_and(|label| !label.contains('.')))
    {
        return Ok(Some("That wildcard would cover the dashboard's domain."));
    }
    Ok(None)
}

/// Whether a status page has this name.
pub async fn is_of_status_page(app: &App, name: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("select exists (select 1 from status_page where domain = $1)").bind(name.to_lowercase()).fetch_one(&app.db).await
}

/// The name a new service gets on a server, and whether it is served over HTTPS.
pub async fn automatic(app: &App, slug: &str, server_id: &str) -> sqlx::Result<Option<(String, bool)>> {
    let row: Option<(Option<String>, Option<String>, bool)> = sqlx::query_as("select public_ip, wildcard_domain, sslip_fallback from server where id = $1")
        .bind(if server_id.is_empty() { LOCAL } else { server_id })
        .fetch_optional(&app.db)
        .await?;
    let (ip, wildcard, fallback) = row.unwrap_or((None, None, true));
    if let Some(wildcard) = wildcard.filter(|w| !w.is_empty()) {
        return Ok(Some((format!("{slug}.{wildcard}"), settings::text(&app.db, "acmeEmail").await?.is_some())));
    }
    Ok(ip.filter(|ip| fallback && !ip.is_empty()).map(|ip| (format!("{slug}.{ip}.sslip.io"), false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(above("*.A.b.example.com."), ["a.b.example.com", "b.example.com", "example.com"]);
        assert!(above("localhost").is_empty());
        let wild = ["*.Apps.test".to_owned()];
        assert!(is_given_out("x.apps.test", &wild) && is_given_out("a.1.2.3.4.sslip.io", &[]));
        assert!(!is_given_out("apps.test", &wild) && !is_given_out("xapps.test", &wild) && !is_given_out("sslip.io", &[]));
    }
}
