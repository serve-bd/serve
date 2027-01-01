//! Signing in to Cloudflare. The sign-in client is public and uses PKCE, so every instance shares it and it has no
//! secret. Cloudflare returns to a page on serve.bd that sends the browser on to the instance; that page sees only
//! the code.

#[cfg(test)]
mod live;
pub mod tunnels;

use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use indexmap::IndexMap;
use rand::RngCore;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use url::{Url, form_urlencoded};

use crate::{
    App,
    common::{ids::new_id, net},
    domains::dns::{self, Client, Kind},
    instance,
};

const AUTHORIZE: &str = "https://dash.cloudflare.com/oauth2/auth";
const CLIENT_ID: &str = "ea2e921d3fb6f1acfd6e24bd319b8b77";
const RELAY: &str = "https://serve.bd/connect/cloudflare";
/// Zones, DNS, their settings, certificates, tunnels (by both their names), and a token to renew the access.
const SCOPES: &str = "zone.read dns.write zone-settings.write ssl-and-certificates.write argotunnel.write teams-connectors.write offline_access";
const EXPIRED: &str = "Cloudflare access was removed or has expired. Reconnect on the Cloudflare page.";

pub fn client_id() -> Option<String> {
    Some(std::env::var("CLOUDFLARE_OAUTH_CLIENT_ID").unwrap_or_else(|_| CLIENT_ID.into())).filter(|id| !id.is_empty())
}

fn redirect_uri() -> String {
    std::env::var("CLOUDFLARE_OAUTH_REDIRECT_URI").unwrap_or_else(|_| RELAY.into())
}

fn endpoint(name: &str) -> String {
    format!("{}/{name}", std::env::var("SERVE_CLOUDFLARE_OAUTH").unwrap_or_else(|_| "https://dash.cloudflare.com/oauth2".into()))
}

/// What is known of a sign-in between its start and its end. It travels sealed.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    p: String,
    pub user_id: String,
    pub organization_id: String,
    /// The account that connects again.
    pub account_id: Option<String>,
    pub verifier: String,
    /// Where the page on serve.bd sends the browser.
    callback: String,
    exp: i64,
}

impl Started {
    /// The dashboard's address that it started from.
    pub fn origin(&self) -> String {
        Url::parse(&self.callback).map(|u| u.origin().ascii_serialization()).unwrap_or_default()
    }
}

/// Where the browser goes to sign in.
pub fn start(app: &App, user_id: &str, organization_id: &str, account_id: Option<String>, callback: &str) -> anyhow::Result<String> {
    let client = client_id().ok_or_else(|| anyhow!("Connect with Cloudflare is not set up on this instance. Paste an API token instead."))?;
    let mut random = [0; 48];
    rand::rng().fill_bytes(&mut random);
    let verifier = URL_SAFE_NO_PAD.encode(random);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let state = Started {
        p: "cf-oauth".into(),
        user_id: user_id.into(),
        organization_id: organization_id.into(),
        account_id,
        verifier,
        callback: callback.into(),
        exp: (Utc::now() + TimeDelta::minutes(15)).timestamp_millis(),
    };
    let redirect = redirect_uri();
    let scopes =
        std::env::var("CLOUDFLARE_OAUTH_SCOPES").map_or_else(|_| SCOPES.into(), |s| s.split([' ', ',', '\n', '\t']).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "));
    let mut auth = Url::parse(AUTHORIZE).expect("a valid address");
    auth.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client)
        .append_pair("redirect_uri", &redirect)
        .append_pair("scope", &scopes)
        .append_pair("state", &app.cipher.encrypt(&serde_json::to_string(&state)?))
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    if redirect != RELAY {
        return Ok(auth.into());
    }
    let mut relay = Url::parse(RELAY).expect("a valid address");
    relay.query_pairs_mut().append_pair("return", callback).append_pair("auth", auth.as_str());
    Ok(relay.into())
}

/// The sign-in a browser comes back with, when it is ours and not too old.
pub fn started(app: &App, state: &str) -> Option<Started> {
    let state: Started = serde_json::from_str(&app.cipher.decrypt(state)?).ok()?;
    (state.p == "cf-oauth" && state.exp > Utc::now().timestamp_millis()).then_some(state)
}

#[derive(Debug, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    expires_in: Option<i64>,
}

impl Tokens {
    pub fn expires_at(&self) -> Option<DateTime<Utc>> {
        self.expires_in.filter(|s| *s > 0).map(|s| Utc::now() + TimeDelta::seconds(s))
    }
}

/// Cloudflare no longer takes the login.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Ended(String);

async fn ask_token(form: &[(&str, &str)]) -> anyhow::Result<Tokens> {
    let body = form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
    let res = instance::http()
        .post(endpoint("token"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(body)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| anyhow!("Cloudflare did not issue a token: {}", net::reason(&e)))?;
    let status = res.status();
    let answer: Value = res.json().await.unwrap_or_default();
    if status.is_success() && answer["access_token"].is_string() {
        return Ok(serde_json::from_value(answer)?);
    }
    let said = |key: &str| answer[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let reason = said("error_description").or_else(|| said("error")).unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
    if answer["error"] == "invalid_grant" { Err(Ended(reason).into()) } else { bail!("Cloudflare did not issue a token: {reason}") }
}

pub async fn exchange(code: &str, verifier: &str) -> anyhow::Result<Tokens> {
    let client = client_id().ok_or_else(|| anyhow!("Connect with Cloudflare is not set up on this instance."))?;
    ask_token(&[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &redirect_uri()), ("client_id", &client), ("code_verifier", verifier)]).await
}

#[derive(FromRow)]
struct Login {
    auth_type: String,
    secret: String,
    refresh_token: Option<String>,
    token_expires_at: Option<DateTime<Utc>>,
}

impl Login {
    fn fresh(&self) -> bool {
        self.token_expires_at.is_none_or(|t| t - Utc::now() > TimeDelta::minutes(5))
    }
}

const LOGIN: &str = "select auth_type, secret, refresh_token, token_expires_at from cloudflare_credential where id = $1";

/// A token of a login that works. One from a sign-in is renewed when it is about to end, by one process at a
/// time: Cloudflare gives another refresh token each time, so two at once would lose the login.
pub async fn token(app: &App, credential_id: &str, force: bool) -> anyhow::Result<String> {
    let open = |sealed: &str| app.cipher.decrypt(sealed).context("The saved login cannot be read: the encryption key is another one.");
    let before: Login = sqlx::query_as(LOGIN).bind(credential_id).fetch_optional(&app.db).await?.context("Cloudflare account not found.")?;
    if before.auth_type != "oauth" || (!force && before.fresh()) {
        return open(&before.secret);
    }
    let mut tx = app.db.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext($1))").bind(format!("cf-oauth:{credential_id}")).execute(&mut *tx).await?;
    let now: Login = sqlx::query_as(LOGIN).bind(credential_id).fetch_optional(&mut *tx).await?.context("Cloudflare account not found.")?;
    if now.fresh() && (!force || now.secret != before.secret) {
        return open(&now.secret);
    }
    let (Some(client), Some(refresh)) = (client_id(), now.refresh_token) else { bail!(EXPIRED) };
    let tokens = ask_token(&[("grant_type", "refresh_token"), ("refresh_token", &open(&refresh)?), ("client_id", &client)])
        .await
        .map_err(|e| if e.is::<Ended>() { anyhow!(EXPIRED) } else { e })?;
    sqlx::query("update cloudflare_credential set secret = $2, refresh_token = coalesce($3, refresh_token), token_expires_at = $4, updated_at = now() where id = $1")
        .bind(credential_id)
        .bind(app.cipher.encrypt(&tokens.access_token))
        .bind(tokens.refresh_token.as_ref().map(|t| app.cipher.encrypt(t)))
        .bind(tokens.expires_at())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(tokens.access_token)
}

/// Renews logins that nothing used for a day: one that no work touches for weeks goes on working.
pub async fn renew_idle(app: &App) -> sqlx::Result<()> {
    let idle: Vec<String> =
        sqlx::query_scalar("select id from cloudflare_credential where auth_type = 'oauth' and token_expires_at < now() - interval '1 day'").fetch_all(&app.db).await?;
    for id in idle {
        if let Err(e) = token(app, &id, true).await {
            tracing::warn!("Cloudflare sign-in {id}: {e:#}");
        }
    }
    Ok(())
}

/// Removes the logins of an organization that no account uses, and gives their access back.
pub async fn drop_unused(app: &App, organization_id: &str) -> sqlx::Result<()> {
    let gone: Vec<(String, Option<String>)> = sqlx::query_as(
        "delete from cloudflare_credential c where c.organization_id = $1 and not exists (select 1 from cloudflare_account a where a.credential_id = c.id) returning c.auth_type, c.refresh_token",
    )
    .bind(organization_id)
    .fetch_all(&app.db)
    .await?;
    for (kind, refresh) in gone {
        let (Some(client), Some(refresh)) = (client_id(), refresh.filter(|_| kind == "oauth").and_then(|r| app.cipher.decrypt(&r))) else { continue };
        let body =
            form_urlencoded::Serializer::new(String::new()).extend_pairs([("token", refresh.as_str()), ("token_type_hint", "refresh_token"), ("client_id", &client)]).finish();
        // The login is gone here either way.
        let _ = instance::http().post(endpoint("revoke")).header("content-type", "application/x-www-form-urlencoded").body(body).timeout(Duration::from_secs(10)).send().await;
    }
    Ok(())
}

/// An account of Cloudflare a login reaches.
#[derive(Debug, Clone)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub zones: usize,
}

/// The accounts a login reaches. One that may not list them still shows them on its zones.
pub async fn reachable(client: &Client) -> anyhow::Result<Vec<Found>> {
    let (zones, listed) = tokio::join!(client.zones(), client.ask(Method::GET, "/accounts?per_page=50", None));
    let mut found: IndexMap<String, Found> = IndexMap::new();
    for a in listed.unwrap_or_default().as_array().into_iter().flatten() {
        if let Some(id) = a["id"].as_str() {
            found.insert(id.into(), Found { id: id.into(), name: a["name"].as_str().unwrap_or("Cloudflare").into(), zones: 0 });
        }
    }
    for (id, name) in zones?.into_iter().filter_map(|z| z.account) {
        found.entry(id.clone()).or_insert(Found { id, name, zones: 0 }).zones += 1;
    }
    Ok(found.into_values().collect())
}

/// A card of an account: its id, its name, and whether it is new.
#[derive(Debug, Serialize)]
pub struct Linked {
    pub id: String,
    pub name: String,
    pub added: bool,
}

/// Gives every account a card on this login. One that is connected already moves to it, so signing in again
/// replaces an old login; a pasted token is kept over a sign-in, as it does not end.
pub async fn link(app: &App, organization_id: &str, credential_id: &str, is_oauth: bool, accounts: &[Found], name: Option<&str>) -> sqlx::Result<Vec<Linked>> {
    #[derive(FromRow)]
    struct Card {
        id: String,
        name: String,
        name_from_cloudflare: bool,
        cf_account_id: Option<String>,
        auth_type: String,
    }
    let cards: Vec<Card> = sqlx::query_as(
        "select a.id, a.name, a.name_from_cloudflare, a.cf_account_id, c.auth_type from cloudflare_account a join cloudflare_credential c on c.id = a.credential_id where a.organization_id = $1",
    )
    .bind(organization_id)
    .fetch_all(&app.db)
    .await?;
    let mut linked = Vec::new();
    for a in accounts {
        let card = cards.iter().find(|c| c.cf_account_id.as_deref() == Some(&a.id));
        linked.push(match card {
            Some(c) if c.auth_type == "token" && is_oauth => Linked { id: c.id.clone(), name: c.name.clone(), added: false },
            Some(c) => {
                let name = if c.name_from_cloudflare && a.name != "Cloudflare" { &a.name } else { &c.name };
                let set = "update cloudflare_account set credential_id = $2, name = $3, updated_at = now() where id = $1";
                sqlx::query(set).bind(&c.id).bind(credential_id).bind(name).execute(&app.db).await?;
                Linked { id: c.id.clone(), name: name.clone(), added: false }
            }
            None => {
                let typed = name.map(str::trim).filter(|n| !n.is_empty() && accounts.len() == 1);
                let (id, name) = (new_id(), typed.unwrap_or(&a.name).to_owned());
                sqlx::query("insert into cloudflare_account (id, organization_id, name, name_from_cloudflare, credential_id, cf_account_id) values ($1, $2, $3, $4, $5, $6)")
                    .bind(&id)
                    .bind(organization_id)
                    .bind(&name)
                    .bind(typed.is_none_or(|t| t == a.name))
                    .bind(credential_id)
                    .bind(&a.id)
                    .execute(&app.db)
                    .await?;
                Linked { id, name, added: true }
            }
        });
    }
    drop_unused(app, organization_id).await?;
    Ok(linked)
}

/// Cloudflare's own id of a connected account: asked once, then kept.
pub async fn account_number(app: &App, client: &Client, id: &str) -> anyhow::Result<String> {
    let known: Option<Option<String>> = sqlx::query_scalar("select cf_account_id from cloudflare_account where id = $1").bind(id).fetch_optional(&app.db).await?;
    if let Some(known) = known.context("Cloudflare account not found.")?.filter(|k| !k.is_empty()) {
        return Ok(known);
    }
    let listed = client.ask(Method::GET, "/accounts?per_page=50", None).await?;
    let found = match listed[0]["id"].as_str() {
        Some(found) => Some(found.to_owned()),
        None => client.zones().await?.into_iter().next().and_then(|z| z.account).map(|a| a.0),
    };
    let found = found.context("This Cloudflare token cannot see any account. Give it Account · Cloudflare Tunnel · Edit.")?;
    sqlx::query("update cloudflare_account set cf_account_id = $2 where id = $1").bind(id).bind(&found).execute(&app.db).await?;
    Ok(found)
}

/// The account and zone of a domain: the saved ones while that account is connected, else the connected
/// account that has the name, which is then kept with the domain.
pub async fn of_domain(app: &App, domain_id: &str, organization_id: &str) -> anyhow::Result<Option<(String, String)>> {
    let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "select d.hostname, a.id, d.cloudflare_zone_id from domain d left join cloudflare_account a on a.id = d.cloudflare_account_id and a.organization_id = $2 where d.id = $1",
    )
    .bind(domain_id)
    .bind(organization_id)
    .fetch_optional(&app.db)
    .await?;
    let Some((hostname, account, zone)) = row else { return Ok(None) };
    if let (Some(account), Some(zone)) = (account, zone) {
        return Ok(Some((account, zone)));
    }
    let Some(account) = dns::account_for(app, std::slice::from_ref(&hostname), organization_id, None).await? else { return Ok(None) };
    let Ok(Some(zone)) = Client::of_account(app, &account).await?.zone_of(&hostname).await else { return Ok(None) };
    sqlx::query("update domain set cloudflare_account_id = $2, cloudflare_zone_id = $3 where id = $1").bind(domain_id).bind(&account).bind(&zone.id).execute(&app.db).await?;
    Ok(Some((account, zone.id)))
}

/// Whether a token works, and what Cloudflare says about it.
pub async fn verify(client: &Client) -> anyhow::Result<Value> {
    let error = match client.ask(Method::GET, "/user/tokens/verify", None).await {
        Ok(answer) => return Ok(answer),
        Err(e) => e,
    };
    // A token of an account, not of a person, is asked about there.
    let accounts = client.ask(Method::GET, "/accounts?per_page=5", None).await?;
    match accounts[0]["id"].as_str() {
        Some(id) => client.ask(Method::GET, &format!("/accounts/{id}/tokens/verify"), None).await,
        None => Err(error),
    }
}

/// A client for a token that is not saved yet.
pub fn client(token: &str) -> Client {
    Client::new(Kind::Cloudflare, token.into())
}
