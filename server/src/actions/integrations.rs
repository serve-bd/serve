//! Actions of integrations: Cloudflare, git logins, backup storage and tunnels.

use std::{collections::HashSet, sync::LazyLock, time::Duration};

use chrono::SecondsFormat;
use regex::Regex;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;
use url::Url;

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{
        permissions::Permission,
        session::{Member, is_https},
    },
    backups::storage::Storage,
    cloudflare::{
        self,
        tunnels::{self, Tunnel},
    },
    common::{activity::Entry, ids::new_id, net, settings},
    dashboard::Service,
    domains::dns::Client,
    git::{self, Login, OauthApp, clone, github, providers::Access, webhooks},
    instance,
    machine::Row,
    proxy,
    servers::keys,
};

async fn manager(call: &Call) -> Result<Member> {
    call.member_who_can(Permission::IntegrationsManage).await
}

async fn note(call: &Call, me: &Member, action: &'static str, message: String) {
    call.log(me, Entry { action, message, ..Entry::default() }).await;
}

/// "s" for more than one.
fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/* Cloudflare */

/// The organization's Cloudflare account, by its id: its name.
async fn account(call: &Call, me: &Member, id: &str) -> Result<String> {
    let name: Option<String> = sqlx::query_scalar("select name from cloudflare_account where id = $1 and organization_id = $2 and provider = 'cloudflare'")
        .bind(id)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    name.ok_or_else(|| told("Cloudflare account not found."))
}

/// The client of the account in the first argument, for those who manage integrations.
async fn client(call: &Call) -> Result<Client> {
    let me = manager(call).await?;
    let id = call.text(0)?;
    account(call, &me, &id).await?;
    Ok(Client::of_account(&call.app, &id).await?)
}

/// An id of Cloudflare's, as a part of an address.
fn part(call: &Call, i: usize) -> Result<String> {
    let id = call.text(i)?;
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') { Ok(id) } else { Err(told("Invalid input")) }
}

/// What Cloudflare said when it refused.
fn said(e: anyhow::Error) -> super::Failure {
    told(format!("{e:#}"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connect {
    #[serde(default)]
    name: String,
    api_token: String,
    origin_ca_key: Option<String>,
}

pub async fn connect_cloudflare(call: &Call) -> Done {
    let me = manager(call).await?;
    let c: Connect = call.arg(0)?;
    let token = c.api_token.trim();
    if token.len() < 20 {
        return Err(told("Paste a Cloudflare API token"));
    }
    let client = cloudflare::client(token);
    cloudflare::verify(&client).await.map_err(|e| told(format!("Cloudflare rejected the token: {e:#}")))?;
    let accounts = cloudflare::reachable(&client).await.unwrap_or_default();
    if !accounts.iter().any(|a| a.zones > 0) {
        return Err(told("The token works but can't see any zones. Give it Zone:Read and DNS:Edit permissions."));
    }
    let id = new_id();
    let key = c.origin_ca_key.as_deref().map(str::trim).filter(|k| !k.is_empty()).map(|k| call.app.cipher.encrypt(k));
    sqlx::query("insert into cloudflare_credential (id, organization_id, auth_type, secret, origin_ca_key) values ($1, $2, 'token', $3, $4)")
        .bind(&id)
        .bind(&me.org.id)
        .bind(call.app.cipher.encrypt(token))
        .bind(key)
        .execute(call.db())
        .await?;
    let linked = cloudflare::link(&call.app, &me.org.id, &id, false, &accounts, Some(&c.name)).await?;
    let names: Vec<&str> = linked.iter().map(|l| l.name.as_str()).collect();
    note(call, &me, "cloudflare.connected", format!("Connected Cloudflare {} with an API token", names.join(", "))).await;
    Ok(json!({ "accounts": linked.len() }))
}

pub async fn start_cloudflare_oauth(call: &Call) -> Done {
    static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z0-9.-]+(:[0-9]+)?$|^\[[0-9a-f:.]+\](:[0-9]+)?$").expect("the pattern is valid"));
    let me = manager(call).await?;
    let id: Option<String> = call.arg(0)?;
    if let Some(id) = &id {
        let kind: Option<String> = sqlx::query_scalar(
            "select c.auth_type from cloudflare_account a join cloudflare_credential c on c.id = a.credential_id where a.id = $1 and a.organization_id = $2 and a.provider = 'cloudflare'",
        )
        .bind(id)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
        if kind.ok_or_else(|| told("Cloudflare account not found."))? != "oauth" {
            return Err(told("This account uses an API token. Disconnect it and connect again to sign in with Cloudflare."));
        }
    }
    // The browser comes back to the address it is at now.
    let header = |name: &str| call.headers.get(name).and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next()).map(str::trim);
    let base = match header("x-forwarded-host").or_else(|| header("host")).filter(|h| HOST.is_match(h)) {
        Some(host) => format!("{}://{host}", if is_https(&call.headers) { "https" } else { "http" }),
        None => settings::public_base_url(call.db()).await?,
    };
    let url = cloudflare::start(&call.app, &me.user.id, &me.org.id, id, &format!("{base}/api/cloudflare/oauth/callback")).map_err(said)?;
    Ok(json!(url))
}

/// What stops when an account goes: its tunnels, each with its names.
pub async fn disconnect_impact(call: &Call) -> Done {
    let me = manager(call).await?;
    let all: Vec<(String, String, String)> = sqlx::query_as(
        "select t.id, t.name, v.name from cloudflare_tunnel t join server v on v.id = t.server_id where t.cloudflare_account_id = $1 and t.organization_id = $2 order by t.created_at, t.id",
    )
    .bind(call.text(0)?)
    .bind(&me.org.id)
    .fetch_all(call.db())
    .await?;
    let mut out = Vec::new();
    for (id, name, server) in all {
        out.push(json!({ "id": id, "name": name, "serverName": server, "domains": names(call, &id).await? }));
    }
    Ok(out.into())
}

async fn names(call: &Call, tunnel_id: &str) -> Result<Vec<Value>> {
    Ok(tunnels::names(&call.app, tunnel_id).await?.into_iter().map(|mut n| n["hostname"].take()).collect())
}

/// Disconnects an account. Its tunnels go first with the records Serve made for them, so no connector goes on
/// serving.
pub async fn disconnect_cloudflare(call: &Call) -> Done {
    #[derive(FromRow)]
    struct Routed {
        id: String,
        service_id: String,
        cloudflare_zone_id: Option<String>,
        cloudflare_record_id: Option<String>,
    }
    let me = manager(call).await?;
    let id = call.text(0)?;
    let name = account(call, &me, &id).await?;
    let ids: Vec<String> = sqlx::query_scalar("select id from cloudflare_tunnel where cloudflare_account_id = $1 order by created_at, id").bind(&id).fetch_all(call.db()).await?;
    let routed: Vec<Routed> =
        sqlx::query_as("select id, service_id, cloudflare_zone_id, cloudflare_record_id from domain where tunnel_id = any($1)").bind(&ids).fetch_all(call.db()).await?;
    // A token that no longer works must not stop it.
    if let Ok(client) = Client::of_account(&call.app, &id).await {
        for d in &routed {
            if let (Some(zone), Some(record)) = (&d.cloudflare_zone_id, &d.cloudflare_record_id) {
                let _ = client.ask(Method::DELETE, &format!("/zones/{zone}/dns_records/{record}"), None).await;
            }
        }
    }
    for tunnel in &ids {
        tunnels::delete(&call.app, tunnel).await?;
    }
    let domains: Vec<&str> = routed.iter().map(|d| d.id.as_str()).collect();
    sqlx::query("update domain set cloudflare_record_id = null where id = any($1)").bind(domains).execute(call.db()).await?;
    sqlx::query("delete from cloudflare_account where id = $1").bind(&id).execute(call.db()).await?;
    cloudflare::drop_unused(&call.app, &me.org.id).await?;
    sync_sites(call, routed.into_iter().map(|d| d.service_id)).await;
    let count = ids.len();
    let more = if count > 0 { format!(" and removed {count} tunnel{}", plural(count)) } else { String::new() };
    note(call, &me, "cloudflare.disconnect", format!("Disconnected Cloudflare {name}{more}")).await;
    Ok(Value::Null)
}

/// Makes the sites of services again; a proxy that does not take one is mended by its next full round.
async fn sync_sites(call: &Call, services: impl Iterator<Item = String>) {
    for id in services.collect::<HashSet<_>>() {
        if let Err(e) = proxy::sync_service(&call.app, &id, None).await {
            tracing::warn!("The site of {id}: {e:#}");
        }
    }
}

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: String,
    name: String,
    content: String,
    proxied: Option<bool>,
    ttl: Option<i64>,
    priority: Option<i64>,
    comment: Option<String>,
}

pub async fn save_record(call: &Call) -> Done {
    let client = client(call).await?;
    let zone = part(call, 1)?;
    let record: Option<String> = call.arg(2)?;
    let r: Record = call.arg(3)?;
    if !["A", "AAAA", "CNAME", "TXT", "MX", "NS", "CAA", "SRV"].contains(&r.kind.as_str()) {
        return Err(told("type: Choose the kind of record"));
    }
    let (name, content) = (sized(&r.name, "name", 1, 500, "Enter a name")?, sized(&r.content, "content", 1, 5000, "Enter what the record holds")?);
    if r.ttl.is_some_and(|t| t < 1) || r.priority.is_some_and(|p| p < 0) {
        return Err(told("Invalid input"));
    }
    let mut body = json!({ "type": r.kind, "name": name, "content": content, "ttl": r.ttl.unwrap_or(1) });
    if let Some(comment) = r.comment {
        body["comment"] = json!(comment);
    }
    if matches!(r.kind.as_str(), "A" | "AAAA" | "CNAME") {
        body["proxied"] = json!(r.proxied == Some(true));
    }
    if r.kind == "MX" {
        body["priority"] = json!(r.priority.unwrap_or(10));
    }
    let base = format!("/zones/{zone}/dns_records");
    let done = match record {
        Some(_) => client.ask(Method::PATCH, &format!("{base}/{}", part(call, 2)?), Some(body)).await,
        None => client.ask(Method::POST, &base, Some(body)).await,
    };
    done.map_err(said)
}

pub async fn delete_record(call: &Call) -> Done {
    let client = client(call).await?;
    client.ask(Method::DELETE, &format!("/zones/{}/dns_records/{}", part(call, 1)?, part(call, 2)?), None).await.map_err(said)?;
    Ok(Value::Null)
}

pub async fn set_ssl(call: &Call) -> Done {
    let client = client(call).await?;
    let mode = call.text(2)?;
    if !["off", "flexible", "full", "strict"].contains(&mode.as_str()) {
        return Err(told("Choose an encryption mode."));
    }
    client.ask(Method::PATCH, &format!("/zones/{}/settings/ssl", part(call, 1)?), Some(json!({ "value": mode }))).await.map_err(said)?;
    Ok(Value::Null)
}

pub async fn set_always_https(call: &Call) -> Done {
    let client = client(call).await?;
    let value = if call.arg::<bool>(2)? { "on" } else { "off" };
    client.ask(Method::PATCH, &format!("/zones/{}/settings/always_use_https", part(call, 1)?), Some(json!({ "value": value }))).await.map_err(said)?;
    Ok(Value::Null)
}

pub async fn purge_cache(call: &Call) -> Done {
    let client = client(call).await?;
    client.ask(Method::POST, &format!("/zones/{}/purge_cache", part(call, 1)?), Some(json!({ "purge_everything": true }))).await.map_err(said)?;
    Ok(Value::Null)
}

/// The zone of a name, in any connected account.
pub async fn find_zone(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DomainsManage).await?;
    let name = call.text(0)?;
    let accounts: Vec<(String, String, String)> =
        sqlx::query_as("select id, name, provider from cloudflare_account where organization_id = $1 order by created_at, id").bind(&me.org.id).fetch_all(call.db()).await?;
    for (id, account, provider) in accounts {
        // One that does not answer is not the one.
        let Ok(client) = Client::of_account(&call.app, &id).await else { continue };
        if let Ok(Some(zone)) = client.zone_of(&name).await {
            return Ok(json!({ "accountId": id, "accountName": account, "provider": provider, "zoneId": zone.id, "zoneName": zone.name }));
        }
    }
    Ok(Value::Null)
}

/* Git */

/// A git server or storage on a private address is for Root only: Serve would send requests into its own
/// network for others.
async fn check_base(me: &Member, base: Option<&str>) -> Result<()> {
    let Some(base) = base.filter(|b| !b.is_empty()) else { return Ok(()) };
    let url = Url::parse(base).map_err(|_| told("Enter a URL like https://git.example.com"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(told("Enter an http or https URL."));
    }
    if !me.is_root && net::host_is_private(url.host_str().unwrap_or_default()).await {
        return Err(told("That git server is on a private network or does not resolve."));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Token {
    provider: String,
    #[serde(default)]
    name: String,
    token: String,
    base_url: Option<String>,
}

pub async fn add_token(call: &Call) -> Done {
    let me = manager(call).await?;
    let t: Token = call.arg(0)?;
    let token = t.token.trim();
    if token.len() < 8 {
        return Err(told("Paste an access token"));
    }
    let base = t.base_url.as_deref().map(str::trim).filter(|b| !b.is_empty());
    check_base(&me, base).await?;
    if t.provider == "bitbucket-dc" && base.is_none() {
        return Err(told("Enter the address of your Bitbucket server."));
    }
    let access = Access { provider: &t.provider, token, base, is_oauth: false, organization_id: &me.org.id };
    let login = access.owner(&call.app).await.map_err(said)?;
    let id = new_id();
    let short = if t.provider == "bitbucket-dc" { "bitbucket" } else { &t.provider };
    let name = Some(t.name.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("{short} · {login}"));
    add_login(call, &me, &id, &name, &t.provider, token, Some(&login), base).await?;
    Ok(json!({ "id": id, "login": login, "warning": access.missing_scope(&call.app).await }))
}

#[allow(clippy::too_many_arguments)]
async fn add_login(call: &Call, me: &Member, id: &str, name: &str, provider: &str, secret: &str, shown: Option<&str>, base: Option<&str>) -> Result<()> {
    sqlx::query("insert into git_credential (id, organization_id, name, provider, secret, public_info, base_url) values ($1, $2, $3, $4, $5, $6, $7)")
        .bind(id)
        .bind(&me.org.id)
        .bind(name)
        .bind(provider)
        .bind(call.app.cipher.encrypt(secret))
        .bind(shown)
        .bind(base)
        .execute(call.db())
        .await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewApp {
    provider: String,
    name: String,
    base_url: Option<String>,
    client_id: String,
    client_secret: String,
    group_path: Option<String>,
}

pub async fn add_oauth_app(call: &Call) -> Done {
    let me = manager(call).await?;
    let a: NewApp = call.arg(0)?;
    if !["gitlab", "gitea", "bitbucket"].contains(&a.provider.as_str()) {
        return Err(told("provider: Choose a provider"));
    }
    let name = sized(&a.name, "name", 1, 60, "Enter a name")?;
    let base = a.base_url.as_deref().map(str::trim).filter(|b| !b.is_empty());
    if base.is_some_and(|b| Url::parse(b).is_err()) {
        return Err(told("baseUrl: Enter a URL like https://git.example.com"));
    }
    let id_text = sized(&a.client_id, "clientId", 4, 500, "Paste the application ID")?;
    let secret = sized(&a.client_secret, "clientSecret", 4, 2000, "Paste the secret")?;
    let group = sized(a.group_path.as_deref().unwrap_or_default(), "groupPath", 0, 200, "")?;
    if a.provider == "gitea" && base.is_none() {
        return Err(told("Enter the address of your Gitea or Forgejo server."));
    }
    check_base(&me, base).await?;
    let id = new_id();
    sqlx::query("insert into git_oauth_app (id, organization_id, provider, name, base_url, client_id, client_secret, group_path) values ($1, $2, $3, $4, $5, $6, $7, $8)")
        .bind(&id)
        .bind(&me.org.id)
        .bind(&a.provider)
        .bind(&name)
        .bind(base.filter(|_| a.provider != "bitbucket").map(|b| b.trim_end_matches('/')))
        .bind(id_text)
        .bind(call.app.cipher.encrypt(&secret))
        .bind(Some(group.trim_matches('/')).filter(|g| a.provider == "gitlab" && !g.is_empty()))
        .execute(call.db())
        .await?;
    note(call, &me, "git.oauth.created", format!("Added OAuth app {name}")).await;
    Ok(json!({ "id": id }))
}

pub async fn delete_oauth_app(call: &Call) -> Done {
    let me = manager(call).await?;
    let name: Option<String> = sqlx::query_scalar("delete from git_oauth_app where id = $1 and organization_id = $2 returning name")
        .bind(call.text(0)?)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    if let Some(name) = name {
        note(call, &me, "git.oauth.deleted", format!("Removed OAuth app {name}")).await;
    }
    Ok(Value::Null)
}

pub async fn start_git_oauth(call: &Call) -> Done {
    let me = manager(call).await?;
    let app = OauthApp::find(&call.app, &call.text(0)?).await?.filter(|a| a.organization_id == me.org.id).ok_or_else(|| told("OAuth app not found."))?;
    let base = git::oauth_base(&call.app).await?.map_err(told)?;
    let state = git::sign(&call.app, "git-oauth", json!({ "appId": app.id, "organizationId": me.org.id, "userId": me.user.id }), 30);
    Ok(json!(app.authorize_url(&app.redirect_uri(&base), &state).map_err(said)?))
}

pub async fn register_webhook(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let hook = webhooks::register(&call.app, &service.id).await?;
    let hook = hook.ok_or_else(|| told("This service's git credential cannot manage webhooks. Add the webhook URL on the repository yourself."))?;
    match hook["error"].as_str().filter(|e| !e.is_empty()) {
        Some(why) => Err(told(why)),
        None => Ok(hook),
    }
}

pub async fn remove_webhook(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let source = service.source();
    if source["type"] != "git" {
        return Ok(Value::Null);
    }
    if let Some(why) = webhooks::remove(&call.app, source).await {
        return Err(told(format!("Could not remove the webhook: {why}")));
    }
    sqlx::query("update service set source = source || '{\"webhook\": null}' where id = $1").bind(&service.id).execute(call.db()).await?;
    Ok(Value::Null)
}

pub async fn add_deploy_key(call: &Call) -> Done {
    let me = manager(call).await?;
    let name = call.text(0)?.trim().to_owned();
    let keys::Pair { private, public, .. } = keys::make(&keys::comment(if name.is_empty() { &me.org.slug } else { &name }), false)?;
    let id = new_id();
    add_login(call, &me, &id, if name.is_empty() { "Deploy key" } else { &name }, "ssh", &private, Some(&public), None).await?;
    Ok(json!({ "id": id, "publicKey": public }))
}

/// Removes a login. Services that used it take another one for the same server, where there is one.
pub async fn delete_login(call: &Call) -> Done {
    let me = manager(call).await?;
    let id = call.text(0)?;
    let users: Vec<(String, String, String)> = sqlx::query_as(
        "select s.id, s.name, s.source->>'repository' from service s join project p on p.id = s.project_id
         where p.organization_id = $1 and s.source->>'type' = 'git' and s.source->>'credentialId' = $2 order by s.created_at, s.id",
    )
    .bind(&me.org.id)
    .bind(&id)
    .fetch_all(call.db())
    .await?;
    let mut without: Vec<String> = Vec::new();
    for (service, name, repository) in users {
        match clone::logins_for(&call.app, &me.org.id, &repository).await?.into_iter().find(|l| l.id != id) {
            Some(login) => {
                let set = "update service set source = source || jsonb_build_object('credentialId', $2::text) where id = $1";
                sqlx::query(set).bind(service).bind(login.id).execute(call.db()).await?;
            }
            None => without.push(name),
        }
    }
    sqlx::query("delete from git_credential where id = $1 and organization_id = $2").bind(&id).bind(&me.org.id).execute(call.db()).await?;
    if without.is_empty() {
        return Ok(Value::Null);
    }
    let theirs = if without.len() == 1 { "its repository" } else { "their repositories" };
    Ok(json!({
        "warning": format!("{} used this login and no other login fits {theirs}: choose one in Settings → Source before the next deploy.", without.join(", "))
    }))
}

pub async fn repositories(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let Some(login) = Login::of(&call.app, &call.text(0)?, &me.org.id).await?.filter(|l| l.provider != "ssh") else { return Ok(json!([])) };
    let list = if login.provider == "github-app" {
        github::repositories(&call.app, &login).await
    } else {
        let group = match &login.oauth_app_id {
            Some(id) => OauthApp::find(&call.app, id).await?.and_then(|a| a.group_path),
            None => None,
        };
        {
            let (login, group) = (&login, group.as_deref());
            git::with_token(&call.app, login, |token| Box::pin(async move { Access::of(login, &token).repositories(&call.app, group).await })).await
        }
    };
    Ok(serde_json::to_value(list.map_err(said)?).map_err(anyhow::Error::from)?)
}

pub async fn branches(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let (repository, login): (String, Option<String>) = (call.text(0)?, call.arg(1)?);
    if let Some(id) = &login
        && Login::of(&call.app, id, &me.org.id).await?.is_none()
    {
        return Err(told("Credential not found."));
    }
    let url = clone::address(&repository);
    if clone::problem(&url).is_none() && !me.is_root && !clone::is_public(&url).await {
        return Err(told("That git server is on a private network or does not resolve."));
    }
    let list = clone::branches(&call.app, &url, login.as_deref(), &me.org.id).await;
    list.map(Value::from).map_err(|_| told("Could not reach the repository. Check the URL and access."))
}

#[derive(Deserialize)]
struct Owner {
    organization: Option<String>,
}

/// The form for a GitHub App; the browser posts it to GitHub.
pub async fn start_github_app(call: &Call) -> Done {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z0-9][A-Za-z0-9-]{0,38}$").expect("the pattern is valid"));
    let me = manager(call).await?;
    let owner = call.arg::<Owner>(0)?.organization.map(|o| o.trim().to_owned()).filter(|o| !o.is_empty());
    if let Some(owner) = &owner {
        if !NAME.is_match(owner) {
            return Err(told("Enter a valid GitHub organization name."));
        }
        // A wrong name leads to a page GitHub does not have.
        let asked =
            instance::http().get(format!("https://api.github.com/orgs/{owner}")).header("accept", "application/vnd.github+json").timeout(Duration::from_secs(8)).send().await;
        if asked.is_ok_and(|r| r.status() == reqwest::StatusCode::NOT_FOUND) {
            return Err(told(format!("GitHub has no organization named {owner}. Check the name, or pick Personal account.")));
        }
    }
    let id = new_id();
    let setup = github::Setup { credential_id: id.clone(), organization_id: me.org.id.clone(), user_id: me.user.id.clone(), owner: owner.clone() };
    let state = git::sign(&call.app, github::STATE, serde_json::to_value(setup).map_err(anyhow::Error::from)?, 60);
    let place = owner.map_or_else(|| "https://github.com/settings/apps/new".to_owned(), |o| format!("https://github.com/organizations/{o}/settings/apps/new"));
    Ok(json!({ "action": format!("{place}?state={}", net::component(&state)), "manifest": github::manifest(&call.app, &id).await?.to_string() }))
}

pub async fn github_install_url(call: &Call) -> Done {
    let me = manager(call).await?;
    let login = Login::of(&call.app, &call.text(0)?, &me.org.id).await?.filter(|l| l.provider == "github-app").ok_or_else(|| told("GitHub App not found."))?;
    let secret = github::Secret::read(&call.app, &login)?;
    let setup = github::Setup { credential_id: login.id, organization_id: me.org.id, user_id: me.user.id, owner: None };
    let state = git::sign(&call.app, github::STATE, serde_json::to_value(setup).map_err(anyhow::Error::from)?, 60);
    Ok(json!(format!("{}/installations/new?state={}", secret.html_url, net::component(&state))))
}

/* Backup storage */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    kind: Option<String>,
    name: String,
    endpoint: String,
    region: Option<String>,
    bucket: String,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    path_prefix: Option<String>,
    #[serde(default)]
    trust: bool,
}

impl Place {
    /// The checked settings. What was left empty comes from the saved ones.
    fn checked(self, me: &Member, saved: Option<&Storage>) -> Result<(String, Storage, bool)> {
        static BUCKET: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$").expect("the pattern is valid"));
        let typed = |v: &Option<String>| v.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        let kind = self.kind.clone().or_else(|| saved.map(|s| s.kind.clone())).unwrap_or_else(|| "s3".into());
        let name = sized(&self.name, "name", 1, 60, "Enter a name")?;
        let endpoint = sized(&self.endpoint, "endpoint", 3, 500, "Enter an address")?;
        let access_key_id = typed(&self.access_key_id).or_else(|| saved.map(|s| s.access_key_id.clone())).ok_or_else(|| told("accessKeyId: Enter the user name or access key"))?;
        let new_secret = typed(&self.secret_access_key);
        let secret = new_secret.clone().or_else(|| saved.map(|s| s.secret.clone())).ok_or_else(|| told("secretAccessKey: Enter the password or secret key"))?;
        let bucket = self.bucket.trim().to_owned();
        let mut s = Storage { kind, endpoint, region: String::new(), bucket, access_key_id, secret, path_prefix: String::new(), host_key: None, public_only: !me.is_root };
        if s.kind == "s3" {
            let url = Url::parse(&if s.endpoint.contains("://") { s.endpoint.clone() } else { format!("https://{}", s.endpoint) }).ok();
            if !url.is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none()) {
                return Err(told("endpoint: Enter an http or https address like https://s3.eu-central-1.amazonaws.com"));
            }
            s.region = self.region.as_deref().map_or("auto", str::trim).to_owned();
            if !s.region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return Err(told("region: Use letters, digits and dashes"));
            }
            if !BUCKET.is_match(&s.bucket) {
                return Err(told("bucket: Use a bucket name: letters, digits, dots, dashes and underscores"));
            }
            s.path_prefix = self.path_prefix.as_deref().map(str::trim).unwrap_or_default().to_owned();
            if s.path_prefix.split('/').any(|p| p == "..") {
                return Err(told("pathPrefix: The path prefix cannot contain .."));
            }
        } else {
            let (port, example) = match s.kind.as_str() {
                "sftp" => (22, "nas.example.com"),
                "ftps" => (21, "ftp.example.com"),
                "webdav" => (443, ""),
                _ => return Err(told("kind: Choose a kind of storage")),
            };
            let line = |v: &str| !v.contains(['\r', '\n', '\0']);
            if !line(&s.bucket) || !line(&s.access_key_id) {
                return Err(told("Use one line"));
            }
            if s.bucket.split('/').any(|p| p == "..") || s.bucket.trim_matches('/').is_empty() {
                return Err(told("bucket: Enter a folder, like serve-backups"));
            }
            if s.kind != "sftp" && !line(&s.secret) {
                return Err(told("The password must be one line."));
            }
            let scheme = if s.kind == "webdav" { "https" } else { &s.kind };
            let url =
                Url::parse(&if s.endpoint.contains("://") { s.endpoint.clone() } else { format!("{scheme}://{}", s.endpoint) }).map_err(|_| told("Enter the server's address."))?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err(told("Leave the user name and password out of the address."));
            }
            s.endpoint = if s.kind == "webdav" {
                if !matches!(url.scheme(), "http" | "https") {
                    return Err(told("Enter an http or https address."));
                }
                format!("{}{}", url.origin().ascii_serialization(), url.path().trim_end_matches('/'))
            } else {
                let host = url.host_str().filter(|h| !h.is_empty() && url.scheme() == s.kind).ok_or_else(|| told(format!("Enter the server's address, like {example}")))?;
                if !url.path().trim_matches('/').is_empty() {
                    return Err(told("Put the folder in its own field."));
                }
                format!("{}://{host}:{}", s.kind, url.port().unwrap_or(port))
            };
            // S3 only sends a signature; the others send the password itself.
            let elsewhere = saved.is_some_and(|o| o.kind != s.kind || o.endpoint != s.endpoint);
            if new_secret.is_none() && elsewhere {
                return Err(told("Enter the password again: the storage is at another address."));
            }
            if s.kind == "sftp" && !elsewhere {
                s.host_key = saved.and_then(|o| o.host_key.clone());
            }
        }
        Ok((name, s, self.trust))
    }
}

async fn check_address(me: &Member, endpoint: &str) -> Result<()> {
    let url = Url::parse(&if endpoint.contains("://") { endpoint.to_owned() } else { format!("https://{endpoint}") }).ok();
    let host = url.as_ref().and_then(Url::host_str).unwrap_or_default();
    if !me.is_root && net::host_is_private(host).await {
        return Err(told("That storage address is on a private network or does not resolve. Use a public endpoint."));
    }
    Ok(())
}

async fn save_storage(call: &Call, me: &Member, id: &str, (name, mut s, trust): (String, Storage, bool)) -> Result<()> {
    check_address(me, &s.endpoint).await?;
    s.host_key = s.test(trust).await.map_err(|e| told(format!("Could not use this storage: {e:#}")))?;
    sqlx::query(
        "insert into s3_destination (id, organization_id, name, kind, endpoint, region, bucket, access_key_id, secret_access_key, path_prefix, host_key) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         on conflict (id) do update set name = excluded.name, kind = excluded.kind, endpoint = excluded.endpoint, region = excluded.region, bucket = excluded.bucket,
           access_key_id = excluded.access_key_id, secret_access_key = excluded.secret_access_key, path_prefix = excluded.path_prefix, host_key = excluded.host_key",
    )
    .bind(id)
    .bind(&me.org.id)
    .bind(name)
    .bind(&s.kind)
    .bind(&s.endpoint)
    .bind(&s.region)
    .bind(&s.bucket)
    .bind(&s.access_key_id)
    .bind(call.app.cipher.encrypt(&s.secret))
    .bind(&s.path_prefix)
    .bind(&s.host_key)
    .execute(call.db())
    .await?;
    Ok(())
}

pub async fn add_storage(call: &Call) -> Done {
    let me = manager(call).await?;
    let id = new_id();
    save_storage(call, &me, &id, call.arg::<Place>(0)?.checked(&me, None)?).await?;
    Ok(json!({ "id": id }))
}

async fn storage(call: &Call, me: &Member) -> Result<(String, Storage)> {
    let id = call.text(0)?;
    let owner: Option<String> = sqlx::query_scalar("select organization_id from s3_destination where id = $1").bind(&id).fetch_optional(call.db()).await?;
    let found = if owner.as_ref() == Some(&me.org.id) { Storage::load(&call.app, &id).await? } else { None };
    found.map(|s| (id, s)).ok_or_else(|| told("Destination not found."))
}

pub async fn update_storage(call: &Call) -> Done {
    let me = manager(call).await?;
    let (id, saved) = storage(call, &me).await?;
    save_storage(call, &me, &id, call.arg::<Place>(1)?.checked(&me, Some(&saved))?).await?;
    Ok(Value::Null)
}

pub async fn delete_storage(call: &Call) -> Done {
    let me = manager(call).await?;
    sqlx::query("delete from s3_destination where id = $1 and organization_id = $2").bind(call.text(0)?).bind(&me.org.id).execute(call.db()).await?;
    Ok(Value::Null)
}

pub async fn test_storage(call: &Call) -> Done {
    let me = manager(call).await?;
    let (_, s) = storage(call, &me).await?;
    check_address(&me, &s.endpoint).await?;
    s.test(false).await.map_err(|e| told(format!("Could not use this storage: {e:#}")))?;
    Ok(Value::Null)
}

/* Tunnels */

pub async fn enable_tunnel(call: &Call) -> Done {
    let me = manager(call).await?;
    let (account_id, server_id) = (call.text(0)?, call.text(1)?);
    let name = account(call, &me, &account_id).await?;
    let server = Row::find(call.db(), &server_id).await?.filter(|s| s.allows(&me.org.id)).ok_or_else(|| told("Server not found."))?;
    if !server.is_local && server.status != "ready" {
        return Err(told(format!("{} is not ready. Validate it first.", server.name)));
    }
    let t = tunnels::create(&call.app, &me.org.id, &account_id, &server_id).await.map_err(said)?;
    note(call, &me, "tunnel.create", format!("Created a Cloudflare Tunnel from {} to {name}", server.name)).await;
    let back = tunnels::reattach(&call.app, &t, false, None).await.unwrap_or_default().answer();
    let (created, updated): (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as("select created_at, updated_at from cloudflare_tunnel where id = $1").bind(&t.id).fetch_one(call.db()).await?;
    let iso = |at: chrono::DateTime<chrono::Utc>| at.to_rfc3339_opts(SecondsFormat::Millis, true);
    Ok(json!({
        "tunnel": {
            "id": t.id, "accountId": t.cloudflare_account_id, "serverId": t.server_id, "name": t.name, "cfTunnelId": t.cf_tunnel_id, "status": t.status,
            "statusMessage": t.status_message, "createdAt": iso(created), "updatedAt": iso(updated), "domains": [],
        },
        "reconnected": back["reconnected"],
        "failed": back["failed"],
    }))
}

async fn tunnel(call: &Call) -> Result<(Member, Tunnel)> {
    let me = manager(call).await?;
    let t = Tunnel::find(&call.app, &call.text(0)?).await?.filter(|t| t.organization_id == me.org.id).ok_or_else(|| told("Tunnel not found."))?;
    Ok((me, t))
}

pub async fn disable_tunnel(call: &Call) -> Done {
    let (me, t) = tunnel(call).await?;
    if t.service_id.is_some() {
        return Err(told("This tunnel sends an app's visitors to its closest server. Turn Closest server off in the app's Servers settings to remove it."));
    }
    let services: Vec<String> = sqlx::query_scalar("select distinct service_id from domain where tunnel_id = $1").bind(&t.id).fetch_all(call.db()).await?;
    tunnels::delete(&call.app, &t.id).await?;
    sync_sites(call, services.into_iter()).await;
    note(call, &me, "tunnel.delete", format!("Removed the Cloudflare Tunnel {}", t.name)).await;
    Ok(Value::Null)
}

pub async fn tunnel_impact(call: &Call) -> Done {
    let (_, t) = tunnel(call).await?;
    Ok(names(call, &t.id).await?.into())
}

pub async fn tunnel_details(call: &Call) -> Done {
    let (_, t) = tunnel(call).await?;
    let (details, status) = tokio::join!(tunnels::details(&call.app, &t), tunnels::refresh(&call.app, &t));
    status?;
    Ok(details)
}

pub async fn restart_connector(call: &Call) -> Done {
    let (me, t) = tunnel(call).await?;
    tunnels::restart(&call.app, &t).await.map_err(|e| told(format!("Could not restart the connector: {e:#}")))?;
    note(call, &me, "tunnel.restart", format!("Restarted the connector of the Cloudflare Tunnel {}", t.name)).await;
    Ok(Value::Null)
}

pub async fn update_connector(call: &Call) -> Done {
    let (me, t) = tunnel(call).await?;
    tunnels::update(&call.app, &t).await.map_err(|e| told(format!("Could not update the connector: {e:#}")))?;
    note(call, &me, "tunnel.update", format!("Updated the connector of the Cloudflare Tunnel {}", t.name)).await;
    Ok(Value::Null)
}

/// Asks again about tunnels that still start or are down.
pub async fn refresh_tunnels(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let ids: Vec<String> =
        sqlx::query_scalar("select id from cloudflare_tunnel where organization_id = $1 and status not in ('healthy', 'error')").bind(&me.org.id).fetch_all(call.db()).await?;
    for id in ids {
        if let Some(t) = Tunnel::find(&call.app, &id).await? {
            tunnels::refresh(&call.app, &t).await?;
        }
    }
    Ok(Value::Null)
}
