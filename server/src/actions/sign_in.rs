//! The ways to sign in, set by admins of the instance.

use std::{sync::LazyLock, time::Duration};

use anyhow::bail;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{gate, visitor},
    api::org::organization_roles,
    common::{activity::Entry, net, settings},
    sign_in::{PROVIDERS, active_providers, is_single_tenant},
};

fn name(id: &str) -> &'static str {
    match id {
        "github" => "GitHub",
        "google" => "Google",
        "microsoft" => "Microsoft",
        "gitlab" => "GitLab",
        "bitbucket" => "Bitbucket",
        _ => "OpenID Connect",
    }
}

fn known(id: String) -> Result<String> {
    if PROVIDERS.contains(&id.as_str()) { Ok(id) } else { Err(told("Unknown sign-in provider.")) }
}

async fn current(call: &Call) -> Result<Value> {
    Ok(settings::get(call.db(), "signIn").await?.unwrap_or_else(|| json!({ "passwordEnabled": true, "providers": {} })))
}

/// With password sign-in off, a change must leave a provider that an admin of Root has linked.
/// `unlinked`: its links are about to go.
async fn admin_can_sign_in(call: &Call, next: &Value, unlinked: Option<&str>) -> Result<()> {
    if next["passwordEnabled"] != false {
        return Ok(());
    }
    let on: Vec<String> = active_providers(next).iter().filter_map(|p| p["id"].as_str()).filter(|p| Some(*p) != unlinked).map(str::to_owned).collect();
    let root = settings::root_organization(call.db()).await?;
    let someone: bool = sqlx::query_scalar(
        "select exists (select from account a join member m on m.user_id = a.user_id where m.organization_id = $1 and m.role in ('owner', 'admin') and a.provider_id = any($2))",
    )
    .bind(root)
    .bind(on)
    .fetch_one(call.db())
    .await?;
    if someone {
        return Ok(());
    }
    Err(told("Password sign-in is off, and no Root admin has linked a provider that stays on. Link one on your Account page first, or turn password sign-in back on."))
}

/// A company login knows people by the subject its issuer sends, and a new issuer could send an existing
/// one for someone else (another GitLab server numbers its users from 1 too). So links go from everyone
/// who has another way in, and always from Root's owners and admins: whoever changes the issuer must not
/// be able to take over another admin.
async fn drop_links(call: &Call, id: &str) -> Result<()> {
    let root = settings::root_organization(call.db()).await?;
    let others: Vec<&str> = std::iter::once("credential").chain(PROVIDERS.into_iter().filter(|p| *p != id)).collect();
    sqlx::query(
        "delete from account where provider_id = $1 and (user_id in (select user_id from account where provider_id = any($2))
           or user_id in (select user_id from member where organization_id = $3 and role in ('owner', 'admin')))",
    )
    .bind(id)
    .bind(others)
    .bind(root)
    .execute(call.db())
    .await?;
    Ok(())
}

fn discovery_url(issuer: &str) -> String {
    const PATH: &str = "/.well-known/openid-configuration";
    let base = issuer.trim();
    let base = base.strip_suffix('/').unwrap_or(base);
    if base.ends_with(PATH) { base.into() } else { format!("{base}{PATH}") }
}

/// An issuer as it is compared: the same however it was typed.
fn same_issuer(issuer: &str) -> String {
    let base = issuer.trim().trim_end_matches('/');
    base.strip_suffix("/.well-known/openid-configuration").unwrap_or(base).trim_end_matches('/').into()
}

/// A GitLab server as it is compared; empty is gitlab.com.
fn same_gitlab(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() { "https://gitlab.com".into() } else { url.to_lowercase() }
}

/// Reads the issuer's discovery document, so a wrong one fails here and not at a sign-in.
async fn check_issuer(issuer: &str) -> Result<Value> {
    let url = discovery_url(issuer);
    let read = async {
        let res = net::get(&url, reqwest::header::HeaderMap::new(), 2, Duration::from_secs(10)).await?;
        if res.status() != 200 {
            bail!("HTTP {}", res.status().as_u16());
        }
        Ok(serde_json::from_slice::<Value>(&net::read(res, 256 * 1024).await?)?)
    };
    let doc = read.await.map_err(|e| told(format!("Could not read {url}: {e:#}")))?;
    let has = |key: &str| doc[key].as_str().is_some_and(|v| !v.is_empty());
    if !["authorization_endpoint", "token_endpoint", "jwks_uri"].iter().all(|k| has(k)) {
        return Err(told("The discovery document is missing endpoints (authorization, token or keys). Check the issuer URL."));
    }
    Ok(json!({ "issuer": doc["issuer"].as_str().unwrap_or(issuer), "authorization": doc["authorization_endpoint"] }))
}

pub async fn test_issuer(call: &Call) -> Done {
    call.instance_admin().await?;
    check_issuer(call.text(0)?.trim()).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    enabled: bool,
    client_id: String,
    /// Empty keeps the saved one.
    client_secret: Option<String>,
    allow_sign_up: bool,
    #[serde(default)]
    allowed_domains: Vec<String>,
    #[serde(default)]
    allowed_orgs: Vec<String>,
    github_orgs: Option<Vec<Rule>>,
    default_organization_id: Option<String>,
    default_role: Option<String>,
    default_role_id: Option<String>,
    issuer: Option<String>,
    scopes: Option<Vec<String>>,
    label: Option<String>,
    tenant_id: Option<String>,
    preset: Option<String>,
}

/// Members of a GitHub organization join an organization with a role.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    org: String,
    organization_id: Option<String>,
    role: Option<String>,
    role_id: Option<String>,
}

fn matches(pattern: &'static LazyLock<Regex>, value: &str) -> bool {
    pattern.is_match(value)
}

/// "*@example.com", "@example.com" and "*.example.com" are all example.com.
fn domain(value: &str) -> Result<String> {
    static DOMAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$").expect("the pattern is valid"));
    let value = value.trim().to_lowercase();
    let value = value.strip_prefix('*').filter(|v| v.starts_with(['@', '.'])).unwrap_or(&value);
    let value = value.strip_prefix('@').or_else(|| value.strip_prefix('.')).unwrap_or(value);
    if matches(&DOMAIN, value) { Ok(value.into()) } else { Err(told("Enter domains like example.com")) }
}

fn github_org(value: &str) -> Result<String> {
    static ORG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,38}$").expect("the pattern is valid"));
    let value = value.trim().to_lowercase();
    let value = value.strip_prefix("https://github.com/").or_else(|| value.strip_prefix("http://github.com/")).unwrap_or(&value);
    let value = value.strip_prefix('@').unwrap_or(value);
    let value = value.strip_suffix('/').unwrap_or(value);
    if matches(&ORG, value) { Ok(value.into()) } else { Err(told("Enter GitHub organization names like acme")) }
}

/// The role id to save for people who join an organization: none for Admin.
async fn role_for(call: &Call, organization_id: Option<&str>, role: &str, role_id: Option<String>) -> Result<Option<String>> {
    let Some(organization) = organization_id else { return Ok(None) };
    if sqlx::query("select from organization where id = $1").bind(organization).fetch_optional(call.db()).await?.is_none() {
        return Err(told("That organization no longer exists."));
    }
    let Some(id) = role_id.filter(|_| role != "admin") else { return Ok(None) };
    let good = organization_roles(call.db(), organization).await?.iter().any(|r| r.id == id && !matches!(id.as_str(), "owner" | "admin"));
    if good { Ok(Some(id)) } else { Err(told("That role does not exist in the organization.")) }
}

pub async fn save_provider(call: &Call) -> Done {
    static TENANT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|organizations|common|consumers|([a-z0-9-]+\.)+[a-z]{2,63})?$")
            .expect("the pattern is valid")
    });
    static SCOPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_:./-]+$").expect("the pattern is valid"));
    let me = call.instance_admin().await?;
    let id = known(call.text(0)?)?;
    let v: Input = call.arg(1)?;
    let filled = |v: Option<String>| v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let client_id = sized(&v.client_id, "", 1, 300, "Enter the client ID")?;
    let secret = filled(v.client_secret);
    if secret.as_ref().is_some_and(|s| s.len() > 1000) {
        return Err(told("The client secret is too long"));
    }
    let mut domains: Vec<String> = Vec::new();
    for d in &v.allowed_domains {
        let d = domain(d)?;
        if !domains.contains(&d) {
            domains.push(d);
        }
    }
    let role = v.default_role.unwrap_or_else(|| "member".into());
    let issuer = filled(v.issuer);
    if let Some(issuer) = &issuer {
        let url = Url::parse(issuer).map_err(|_| told("Enter an address, like https://login.example.com"))?;
        let local = url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
        if url.scheme() != "https" && !local {
            return Err(told("The address must use https"));
        }
    }
    let scopes: Vec<String> = v.scopes.unwrap_or_default().iter().map(|s| s.trim().to_owned()).collect();
    if !scopes.iter().all(|s| matches(&SCOPE, s)) {
        return Err(told("Scopes are words like openid or email"));
    }
    let tenant = filled(v.tenant_id);
    if !matches(&TENANT, tenant.as_deref().unwrap_or_default()) {
        return Err(told("Enter the tenant ID, like 1b2c3d4e-…, or a domain of the organization"));
    }
    let label = Some(sized(v.label.as_deref().unwrap_or_default(), "", 0, 60, "")?).filter(|l| !l.is_empty());
    let roles_ok = v.github_orgs.iter().flatten().filter_map(|r| r.role.as_deref()).chain([role.as_str()]).all(|r| matches!(r, "member" | "admin"));
    if !roles_ok || v.allowed_domains.len() > 50 || scopes.len() > 30 || v.github_orgs.as_ref().map_or(v.allowed_orgs.len(), Vec::len) > 20 {
        return Err(told("Invalid input"));
    }

    let saved = current(call).await?;
    let before = &saved["providers"][&id];
    let secret = match secret {
        Some(secret) => json!(call.app.cipher.encrypt(&secret)),
        None => before["clientSecret"].clone(),
    };
    if !secret.is_string() {
        return Err(told("Enter the client secret."));
    }
    if id == "oidc" {
        check_issuer(issuer.as_deref().ok_or_else(|| told("Enter the issuer URL."))?).await?;
    }
    // Microsoft accounts can carry any email their organization lets them set: new accounts and rules on
    // the email's domain need one named organization.
    if id == "microsoft" && !is_single_tenant(tenant.as_deref().unwrap_or_default()) {
        if v.allow_sign_up {
            return Err(told("To allow new accounts with Microsoft, enter your organization's tenant ID."));
        }
        if !domains.is_empty() {
            return Err(told("To allow only some email domains with Microsoft, enter your organization's tenant ID."));
        }
    }
    let organization = filled(v.default_organization_id);
    let role_id = role_for(call, organization.as_deref(), &role, filled(v.default_role_id)).await?;
    // One rule per GitHub organization; of two for the same one the last counts.
    let mut rules: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
    if id == "github" {
        let plain = |org: String| Rule { org, organization_id: None, role: None, role_id: None };
        for r in v.github_orgs.unwrap_or_else(|| v.allowed_orgs.into_iter().map(plain).collect()) {
            let org = github_org(&r.org)?;
            let (organization, role) = (filled(r.organization_id), r.role.unwrap_or_else(|| "member".into()));
            let role_id = role_for(call, organization.as_deref(), &role, filled(r.role_id)).await?;
            rules.insert(org.clone(), json!({ "org": org, "organizationId": organization, "role": role, "roleId": role_id }));
        }
    }

    let mut provider = Map::new();
    let mut set = |key: &str, value: Value| provider.insert(key.into(), value);
    set("enabled", json!(v.enabled));
    set("clientId", json!(client_id));
    set("clientSecret", secret);
    set("allowSignUp", json!(v.allow_sign_up));
    set("allowedDomains", json!(domains));
    if !rules.is_empty() {
        set("allowedOrgs", rules.keys().cloned().collect());
        set("githubOrgs", rules.into_values().collect());
    }
    set("defaultOrganizationId", json!(organization));
    set("defaultRole", json!(role));
    set("defaultRoleId", json!(role_id));
    match (id.as_str(), &issuer) {
        ("oidc", Some(issuer)) => {
            set("issuer", json!(issuer));
            if !scopes.is_empty() {
                set("scopes", json!(scopes));
            }
            if let Some(label) = label {
                set("label", json!(label));
            }
            if let Some(preset) = filled(v.preset) {
                set("preset", json!(preset));
            }
        }
        ("gitlab", Some(server)) => {
            set("issuer", json!(server.trim_end_matches('/')));
        }
        ("microsoft", _) => {
            if let Some(tenant) = tenant {
                set("tenantId", json!(tenant));
            }
        }
        _ => {}
    }

    let mut next = saved.clone();
    next["providers"][&id] = Value::Object(provider);
    // Links made at another issuer, or on another GitLab server, belong to that one.
    let new_place = match id.as_str() {
        "oidc" => {
            let now = same_issuer(issuer.as_deref().unwrap_or_default());
            let linked = saved["oidcLinkedIssuer"].as_str().map(str::to_owned).or_else(|| before["issuer"].as_str().map(same_issuer));
            next["oidcLinkedIssuer"] = json!(now);
            linked != Some(now)
        }
        "gitlab" => {
            let now = same_gitlab(issuer.as_deref().unwrap_or_default());
            let known = !before.is_null();
            let linked = saved["gitlabLinkedServer"].as_str().map(str::to_owned).or_else(|| known.then(|| same_gitlab(before["issuer"].as_str().unwrap_or_default())));
            next["gitlabLinkedServer"] = json!(now);
            linked.is_some_and(|l| l != now)
        }
        _ => false,
    };
    admin_can_sign_in(call, &next, new_place.then_some(id.as_str())).await?;
    settings::save(call.db(), "signIn", Some(&next)).await?;
    if new_place {
        drop_links(call, &id).await?;
    }
    call.log(&me, Entry { action: "sign-in.provider", message: format!("Updated {} sign-in", name(&id)), ..Entry::default() }).await;
    Ok(Value::Null)
}

pub async fn remove_provider(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let id = known(call.text(0)?)?;
    let mut next = current(call).await?;
    let gone = next["providers"].as_object_mut().and_then(|p| p.shift_remove(&id)).unwrap_or_default();
    // Links stay; the issuer they belong to is kept, to compare when it is set up again.
    let issuer = gone["issuer"].as_str().unwrap_or_default();
    if id == "oidc" && !issuer.is_empty() && next["oidcLinkedIssuer"].is_null() {
        next["oidcLinkedIssuer"] = json!(same_issuer(issuer));
    }
    if id == "gitlab" && !gone.is_null() && next["gitlabLinkedServer"].is_null() {
        next["gitlabLinkedServer"] = json!(same_gitlab(issuer));
    }
    admin_can_sign_in(call, &next, None).await?;
    // An index above leaves a null where there was nothing.
    if let Some(map) = next.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    settings::save(call.db(), "signIn", Some(&next)).await?;
    call.log(&me, Entry { action: "sign-in.provider", message: format!("Removed {} sign-in", name(&id)), ..Entry::default() }).await;
    Ok(Value::Null)
}

/// Ends the sessions of everyone with an account of this kind, but not this one. A session does not say
/// how it began, so someone with another way in is signed out too.
async fn sign_out_users(call: &Call, provider: &str, keep: &str) -> Result<usize> {
    let mut people: Vec<String> = sqlx::query_scalar("delete from session where id <> $2 and user_id in (select user_id from account where provider_id = $1) returning user_id")
        .bind(provider)
        .bind(keep)
        .fetch_all(call.db())
        .await?;
    people.sort_unstable();
    people.dedup();
    Ok(people.len())
}

fn and_signed_out(people: usize) -> String {
    match people {
        0 => String::new(),
        1 => " and signed out 1 person".into(),
        n => format!(" and signed out {n} people"),
    }
}

/// Turns a provider on or off and keeps its settings.
pub async fn enable_provider(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let id = known(call.text(0)?)?;
    let (enabled, sign_out): (bool, Option<bool>) = (call.arg(1)?, call.arg(2)?);
    let mut next = current(call).await?;
    if !next["providers"][&id].is_object() {
        return Err(told(format!("Set up {} sign-in first.", name(&id))));
    }
    next["providers"][&id]["enabled"] = json!(enabled);
    if !enabled && next["passwordEnabled"] == false && active_providers(&next).is_empty() {
        return Err(told("Turn on password sign-in or another provider first."));
    }
    admin_can_sign_in(call, &next, None).await?;
    settings::save(call.db(), "signIn", Some(&next)).await?;
    let people = if !enabled && sign_out == Some(true) { sign_out_users(call, &id, &me.session_id).await? } else { 0 };
    let message = format!("{} {} sign-in{}", if enabled { "Turned on" } else { "Turned off" }, name(&id), and_signed_out(people));
    call.log(&me, Entry { action: "sign-in.provider", message, ..Entry::default() }).await;
    Ok(json!({ "signedOut": people }))
}

pub async fn enable_password(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let (enabled, sign_out): (bool, Option<bool>) = (call.arg(0)?, call.arg(1)?);
    let mut next = current(call).await?;
    next["passwordEnabled"] = json!(enabled);
    if !enabled && active_providers(&next).is_empty() {
        return Err(told("Turn on a sign-in provider first."));
    }
    admin_can_sign_in(call, &next, None).await?;
    settings::save(call.db(), "signIn", Some(&next)).await?;
    // While the variable keeps passwords on, nobody is signed out.
    let forced = std::env::var("SERVE_ALLOW_PASSWORD_LOGIN").is_ok_and(|v| v == "1");
    let people = if !enabled && sign_out == Some(true) && !forced { sign_out_users(call, "credential", &me.session_id).await? } else { 0 };
    let message = if enabled { "Turned on password sign-in".into() } else { format!("Turned off password sign-in{}", and_signed_out(people)) };
    call.log(&me, Entry { action: "sign-in.password", message, ..Entry::default() }).await;
    Ok(json!({ "signedOut": people }))
}

/// A guest signs in on the login wall of an app: where to go next, or what went wrong.
pub async fn guest(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        s: String,
        h: String,
        #[serde(default)]
        p: String,
        email: String,
        password: String,
    }
    let i: Input = call.arg(0)?;
    let from = visitor::address(&call.app, &call.headers).await.map_or("unknown".into(), |ip| ip.to_string());
    if call.app.attempts.too_many(format!("gate:{}:{from}", i.s), 10, std::time::Duration::from_secs(900)) {
        return Ok(json!({ "error": "Too many tries. Wait 15 minutes, then try again." }));
    }
    let to = gate::guest_ticket(&call.app, &i.s, &i.h, &gate::safe_path(&i.p), &i.email, &i.password).await?;
    Ok(to.map_or_else(|| json!({ "error": "Wrong email or password." }), |url| json!({ "url": url })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_people_type() {
        for d in ["example.com", " *@Example.com", "@example.com", "*.example.com"] {
            assert_eq!(domain(d).unwrap(), "example.com");
        }
        assert!(["", "example", "a b.com", "-a.com", "**.a.com"].iter().all(|d| domain(d).is_err()));
        assert!(["https://github.com/Acme/", "@acme", "ACME"].iter().all(|o| github_org(o).unwrap() == "acme"));
        assert!(github_org("a/b").is_err());
        for i in ["https://a.test/realms/x", " https://a.test/realms/x/", "https://a.test/realms/x/.well-known/openid-configuration"] {
            assert_eq!(same_issuer(i), "https://a.test/realms/x");
            assert_eq!(discovery_url(i), "https://a.test/realms/x/.well-known/openid-configuration");
        }
        assert_eq!((same_gitlab(""), same_gitlab("https://Git.test/ ")), ("https://gitlab.com".into(), "https://git.test".into()));
    }
}
