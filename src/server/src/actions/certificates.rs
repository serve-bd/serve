use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{permissions::Permission, session::Member},
    common::{activity::Entry, ids::new_id, settings},
    domains,
    domains::{
        Ownership,
        certificates::{self, Certificate, Read},
        dns,
    },
    machine::LOCAL,
};

/// A host name, or a wildcard one level below one.
pub static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\*\.)?([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9-]{2,63}$").expect("the pattern is valid"));

async fn manager(call: &Call) -> Result<Member> {
    call.member_who_can(Permission::IntegrationsManage).await
}

/// A server the organization may put certificates on.
async fn allowed(call: &Call, me: &Member, id: Option<&str>) -> Result<String> {
    let id = id.filter(|i| !i.is_empty()).unwrap_or(LOCAL);
    let row = crate::machine::Row::find(call.db(), id).await?;
    row.filter(|r| r.allows(&me.org.id)).map(|r| r.id).ok_or_else(|| told("Server not found."))
}

async fn found(call: &Call, me: &Member) -> Result<Certificate> {
    Certificate::of(&call.app, &call.text(0)?, &me.org.id).await?.ok_or_else(|| told("Certificate not found."))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wanted {
    provider: String,
    domains: Vec<String>,
    cloudflare_account_id: Option<String>,
    name: Option<String>,
    server_id: Option<String>,
}

pub async fn request(call: &Call) -> Done {
    let me = manager(call).await?;
    let w: Wanted = call.arg(0)?;
    let by_http = w.provider == "letsencrypt-http";
    if !by_http && !matches!(w.provider.as_str(), "letsencrypt-cloudflare" | "cloudflare-origin") {
        return Err(told("provider: Choose how the certificate is issued"));
    }
    let mut names: Vec<String> = Vec::new();
    for d in &w.domains {
        let d = d.trim().to_lowercase();
        if !HOST.is_match(&d) {
            return Err(told("domains: One of the domains is not valid"));
        }
        if !names.contains(&d) {
            names.push(d);
        }
    }
    if names.is_empty() || w.domains.len() > 50 {
        return Err(told(if names.is_empty() { "domains: Add at least one domain" } else { "domains: Use at most 50" }));
    }
    let name = w.name.as_deref().map(|n| sized(n, "name", 0, 80, "")).transpose()?.filter(|n| !n.is_empty());
    if by_http && names.iter().any(|d| d.starts_with("*.")) {
        return Err(told("Wildcard certificates need DNS validation. Choose DNS validation."));
    }
    if !by_http {
        let id = w.cloudflare_account_id.as_deref().filter(|i| !i.is_empty()).ok_or_else(|| told("Choose a DNS account."))?;
        let provider: Option<String> =
            sqlx::query_scalar("select provider from cloudflare_account where id = $1 and organization_id = $2").bind(id).bind(&me.org.id).fetch_optional(call.db()).await?;
        if provider.ok_or_else(|| told("DNS account not found."))? != "cloudflare" && w.provider == "cloudflare-origin" {
            return Err(told("Origin certificates come from Cloudflare. Choose a Cloudflare account."));
        }
    }
    if w.provider.starts_with("letsencrypt") && settings::text(call.db(), "acmeEmail").await?.is_none() {
        return Err(told("Set a Let's Encrypt email in Server settings first."));
    }
    // By DNS the account proves it. By HTTP one organization could use up the limits of another's name.
    if by_http && !me.is_root {
        for d in &names {
            may_use(call, &me, d).await?;
        }
    }
    let server = allowed(call, &me, w.server_id.as_deref()).await?;
    let account = w.cloudflare_account_id.as_deref().filter(|_| !by_http);
    let id = certificates::request(&call.app, &me.org.id, &server, name.as_deref().unwrap_or(&names[0]), &names, &w.provider, account, 1).await?;
    call.log(&me, Entry { action: "certificate.requested", message: format!("Requested a certificate for {}", names.join(", ")), ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

/// Stops when an organization may not use a name: it is the dashboard's, or not proven to be theirs.
pub async fn may_use(call: &Call, me: &Member, name: &str) -> Result<()> {
    if let Some(why) = domains::dashboard_conflict(&call.app, me.is_root, name).await? {
        return Err(told(why));
    }
    let known = domains::ownership(&call.app, &me.org.id, me.is_root, name).await?;
    known.problem(name).map_or(Ok(()), |why| Err(told(why)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Upload {
    #[serde(default)]
    name: String,
    certificate: String,
    private_key: String,
    server_id: Option<String>,
}

const SAVED: &str = "domains = $2, status = case when $3 < now() then 'expired' else 'active' end, cert_path = $4, key_path = $5, issuer = $6, expires_at = $3, last_error = null, updated_at = now()";

async fn save(call: &Call, id: &str, read: &Read, (cert, key): &(String, String)) -> Result<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!("update certificate set {SAVED} where id = $1")))
        .bind(id)
        .bind(&read.names)
        .bind(read.expires_at)
        .bind(cert)
        .bind(key)
        .bind(&read.issuer)
        .execute(call.db())
        .await?;
    Ok(())
}

pub async fn upload(call: &Call) -> Done {
    let me = manager(call).await?;
    let u: Upload = call.arg(0)?;
    let server = allowed(call, &me, u.server_id.as_deref()).await?;
    let id = new_id();
    let (read, files) =
        certificates::save_uploaded(&call.app, &id, &u.certificate, &u.private_key, &server).await.map_err(|e| told(format!("Could not read the certificate: {e:#}")))?;
    let name = Some(u.name.trim()).filter(|n| !n.is_empty()).or(read.names.first().map(String::as_str)).unwrap_or("Custom certificate");
    sqlx::query("insert into certificate (id, organization_id, server_id, name, domains, provider, auto_renew) values ($1, $2, $3, $4, $5, 'custom', false)")
        .bind(&id)
        .bind(&me.org.id)
        .bind(&server)
        .bind(name)
        .bind(&read.names)
        .execute(call.db())
        .await?;
    save(call, &id, &read, &files).await?;
    if let Some(c) = Certificate::find(&call.app, &id).await? {
        certificates::load_everywhere(&call.app, &c).await?;
    }
    Ok(json!({ "id": id }))
}

/// New files for an uploaded certificate. They stay in the same place, so settings that name them go on
/// working.
pub async fn replace(call: &Call) -> Done {
    let me = manager(call).await?;
    let old = found(call, &me).await?;
    if old.provider != "custom" {
        return Err(told("Only uploaded certificates can be replaced."));
    }
    let u: Upload = call.arg(1)?;
    let (read, files) = certificates::save_uploaded(&call.app, &old.id, &u.certificate, &u.private_key, &old.server_id)
        .await
        .map_err(|e| told(format!("Could not read the certificate: {e:#}")))?;
    save(call, &old.id, &read, &files).await?;
    // Sites of names it no longer covers change too.
    let mut all = old;
    all.domains.extend(read.names);
    certificates::load_everywhere(&call.app, &all).await?;
    Ok(Value::Null)
}

pub async fn renew(call: &Call) -> Done {
    let me = manager(call).await?;
    let c = found(call, &me).await?;
    if c.provider == "custom" {
        return Err(told("Upload a new file to replace a custom certificate."));
    }
    let needs = matches!(c.provider.as_str(), "cloudflare-origin" | "letsencrypt-cloudflare");
    if needs && c.cloudflare_account_id.is_none() && dns::account_for(&call.app, &c.domains, &me.org.id, None).await?.is_none() {
        return Err(told(certificates::no_account(&c.domains)));
    }
    certificates::ask(&call.app, &c.id, 1).await?;
    Ok(Value::Null)
}

pub async fn set_auto_renew(call: &Call) -> Done {
    let me = manager(call).await?;
    let c = found(call, &me).await?;
    sqlx::query("update certificate set auto_renew = $2, updated_at = now() where id = $1").bind(&c.id).bind(call.arg::<bool>(1)?).execute(call.db()).await?;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = manager(call).await?;
    let c = found(call, &me).await?;
    if settings::text(call.db(), "dashboardCertificateId").await?.as_ref() == Some(&c.id) {
        settings::save(call.db(), "dashboardCertificateId", None).await?;
    }
    // Domains that chose it lose it with the row.
    sqlx::query("delete from certificate where id = $1").bind(&c.id).execute(call.db()).await?;
    certificates::load_everywhere(&call.app, &c).await?;
    certificates::delete_files(&call.app, &c).await?;
    Ok(Value::Null)
}

pub async fn files(call: &Call) -> Done {
    let me = manager(call).await?;
    let c = found(call, &me).await?;
    let (certificate, key) = certificates::files(&call.app, &c).await.map_err(|e| told(format!("Could not read the certificate files: {e:#}")))?;
    Ok(json!({ "certificate": certificate, "privateKey": key }))
}

pub async fn logs(call: &Call) -> Done {
    let me = manager(call).await?;
    let c = found(call, &me).await?;
    Ok(json!({ "logs": c.logs, "status": c.status, "error": c.last_error }))
}

/* Verified domains */

pub async fn check_ownership(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DomainsManage).await?;
    let name = call.text(0)?.trim().to_lowercase();
    let name = name.trim_start_matches("https://").trim_start_matches("http://");
    let name = name.split('/').next().unwrap_or_default().trim_start_matches("*.");
    if name.len() > 253 || !HOST.is_match(name) {
        return Err(told("Enter a domain like example.com"));
    }
    let known = domains::ownership(&call.app, &me.org.id, me.is_root, name).await?;
    if let Ownership::Verified("txt" | "cloudflare", proven) = &known {
        let message = format!("Verified {}", proven.as_deref().unwrap_or(name));
        call.log(&me, Entry { action: "domain.verified", message, ..Entry::default() }).await;
    }
    Ok(known.answer())
}

pub async fn forget_ownership(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DomainsManage).await?;
    let name: Option<String> = sqlx::query_scalar("delete from verified_domain where id = $1 and organization_id = $2 returning name")
        .bind(call.text(0)?)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    let name = name.ok_or_else(|| told("Not found."))?;
    call.log(&me, Entry { action: "domain.unverified", message: format!("Removed the verification of {name}"), ..Entry::default() }).await;
    Ok(Value::Null)
}
