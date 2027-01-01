//! Git servers and the logins to them.

pub mod access;
pub mod clone;
pub mod events;
pub mod github;
pub mod providers;
pub mod pulls;
pub mod status;
pub mod webhooks;

use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::Utc;
use futures_util::future::BoxFuture;
use hmac::{Hmac, Mac};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use url::{Url, form_urlencoded};

use crate::{
    App,
    common::{net, settings},
    dashboard::prefer_https,
    instance,
};

/// A login to a git server: a token, an SSH key, a GitHub App, or a sign-in through an OAuth app.
#[derive(Debug, Clone, FromRow)]
pub struct Login {
    pub id: String,
    pub organization_id: String,
    pub oauth_app_id: Option<String>,
    pub name: String,
    pub provider: String,
    pub secret: String,
    pub base_url: Option<String>,
}

const LOGIN: &str = "select id, organization_id, oauth_app_id, name, provider, secret, base_url from git_credential";

impl Login {
    pub async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{LOGIN} where id = $1"))).bind(id).fetch_optional(&app.db).await
    }

    /// The same, when it is the organization's.
    pub async fn of(app: &App, id: &str, organization_id: &str) -> sqlx::Result<Option<Self>> {
        Ok(Self::find(app, id).await?.filter(|l| l.organization_id == organization_id))
    }

    /// The server people run themselves; None for the provider's own.
    pub fn own_server(&self) -> Option<&str> {
        self.base_url.as_deref().map(str::trim).filter(|b| !b.is_empty())
    }

    pub fn is_oauth(&self) -> bool {
        self.oauth_app_id.is_some()
    }

    fn open(&self, app: &App) -> anyhow::Result<String> {
        app.cipher.decrypt(&self.secret).context("The saved git login cannot be read: the encryption key is another one.")
    }

    /// Where its token may be sent: its provider, or the server it is for.
    pub fn origin(&self) -> Option<String> {
        let hosted = match self.provider.as_str() {
            "github-app" | "github" => "https://github.com",
            "gitlab" => "https://gitlab.com",
            "gitea" => "https://gitea.com",
            "bitbucket" => "https://bitbucket.org",
            _ => "",
        };
        let own = self.own_server().filter(|_| !matches!(self.provider.as_str(), "github-app" | "bitbucket"));
        match own {
            Some(base) => origin(base),
            None => Some(hosted.to_owned()).filter(|h| !h.is_empty()),
        }
    }
}

/// The scheme, host and port of an address.
fn origin(url: &str) -> Option<String> {
    Some(Url::parse(url).ok()?.origin()).filter(url::Origin::is_tuple).map(|o| o.ascii_serialization())
}

/* Requests */

#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub headers: HeaderMap,
    pub text: String,
}

impl Answer {
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json<T: DeserializeOwned>(&self) -> anyhow::Result<T> {
        serde_json::from_str(&self.text).map_err(|_| anyhow!("The provider did not answer with JSON. Check the server URL."))
    }
}

/// Which git server a request goes to: one that people run themselves is reached on a public address only,
/// unless the login is Root's, and never leads Serve elsewhere.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub own_server: bool,
    pub organization_id: &'a str,
}

impl<'a> Target<'a> {
    pub fn of(login: &'a Login) -> Self {
        Self { own_server: login.own_server().is_some(), organization_id: &login.organization_id }
    }
}

/// Header lines, for names and values that are fixed or checked.
fn headers(lines: &[(&str, &str)]) -> anyhow::Result<HeaderMap> {
    let mut out = HeaderMap::new();
    for (name, value) in lines {
        let mut value = HeaderValue::from_str(value).map_err(|_| anyhow!("The token has characters that a token cannot have."))?;
        value.set_sensitive(name.eq_ignore_ascii_case("authorization"));
        out.insert(HeaderName::try_from(*name)?, value);
    }
    Ok(out)
}

/// One request to a git server's API.
pub async fn ask(app: &App, target: Target<'_>, method: Method, url: &str, lines: &[(&str, &str)], body: Option<String>) -> anyhow::Result<Answer> {
    const LIMIT: usize = 16 * 1024 * 1024;
    let limit = Duration::from_secs(15);
    let headers = headers(lines)?;
    if target.own_server && settings::root_organization(&app.db).await?.as_deref() != Some(target.organization_id) {
        let (status, headers, body) = net::ask(method, url, headers, body, limit, LIMIT).await?;
        return Ok(Answer { status: status.as_u16(), headers, text: String::from_utf8_lossy(&body).into_owned() });
    }
    let own;
    let client = if target.own_server {
        own = net::client_for(true, false)?;
        &own
    } else {
        instance::http()
    };
    let ask = client.request(method, url).headers(headers).timeout(limit);
    let res = if let Some(body) = body { ask.body(body) } else { ask }.send().await.map_err(|e| anyhow!(net::reason(&e)))?;
    if target.own_server && res.status().is_redirection() {
        bail!("The git server answered with a redirect. Enter the address it leads to.");
    }
    let (status, headers) = (res.status().as_u16(), res.headers().clone());
    Ok(Answer { status, headers, text: String::from_utf8_lossy(&net::read(res, LIMIT).await?).into_owned() })
}

/* Sign-in through an OAuth app */

/// An app someone registered with a git server, so that members sign in instead of pasting tokens.
#[derive(Debug, Clone, FromRow)]
pub struct OauthApp {
    pub id: String,
    pub organization_id: String,
    pub provider: String,
    pub name: String,
    pub base_url: Option<String>,
    pub client_id: String,
    client_secret: String,
    pub group_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Milliseconds since 1970.
    pub expires_at: Option<i64>,
}

impl Tokens {
    fn ends_soon(&self) -> bool {
        self.expires_at.is_some_and(|t| t - Utc::now().timestamp_millis() < 5 * 60_000)
    }
}

impl OauthApp {
    pub async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as("select id, organization_id, provider, name, base_url, client_id, client_secret, group_path from git_oauth_app where id = $1")
            .bind(id)
            .fetch_optional(&app.db)
            .await
    }

    fn web(&self) -> anyhow::Result<String> {
        let own = self.base_url.as_deref().map(|b| b.trim().trim_end_matches('/')).filter(|b| !b.is_empty());
        Ok(match (self.provider.as_str(), own) {
            ("bitbucket", _) => "https://bitbucket.org",
            (_, Some(own)) => own,
            ("gitlab", None) => "https://gitlab.com",
            _ => bail!("Enter the address of your Gitea or Forgejo server."),
        }
        .to_owned())
    }

    pub fn redirect_uri(&self, base: &str) -> String {
        format!("{}/api/git/oauth/{}/callback", base.trim_end_matches('/'), self.provider)
    }

    /// Where the browser goes to agree.
    pub fn authorize_url(&self, redirect: &str, state: &str) -> anyhow::Result<String> {
        let (path, scopes) = match self.provider.as_str() {
            "gitlab" => ("/oauth/authorize", "api read_user read_repository"),
            "gitea" => ("/login/oauth/authorize", "read:user write:repository"),
            _ => ("/site/oauth2/authorize", ""),
        };
        let mut url = Url::parse(&format!("{}{path}", self.web()?))?;
        url.query_pairs_mut().append_pair("client_id", &self.client_id).append_pair("response_type", "code").append_pair("state", state);
        // Bitbucket has both in the app's own settings.
        if self.provider != "bitbucket" {
            url.query_pairs_mut().append_pair("redirect_uri", redirect).append_pair("scope", scopes);
        }
        Ok(url.into())
    }

    async fn ask_token(&self, app: &App, form: &[(&str, &str)]) -> anyhow::Result<Tokens> {
        let secret = app.cipher.decrypt(&self.client_secret).context("The app's secret cannot be read: the encryption key is another one.")?;
        let path = match self.provider.as_str() {
            "gitlab" => "/oauth/token",
            "gitea" => "/login/oauth/access_token",
            _ => "/site/oauth2/access_token",
        };
        let own = [("client_id", self.client_id.as_str()), ("client_secret", secret.as_str())];
        let own = if self.provider == "bitbucket" { &[][..] } else { &own[..] };
        let body = form_urlencoded::Serializer::new(String::new()).extend_pairs(form).extend_pairs(own).finish();
        let basic = format!("Basic {}", STANDARD.encode(format!("{}:{secret}", self.client_id)));
        let mut lines = vec![("accept", "application/json"), ("content-type", "application/x-www-form-urlencoded")];
        if self.provider == "bitbucket" {
            lines.push(("authorization", &basic));
        }
        let target = Target { own_server: self.base_url.as_deref().is_some_and(|b| !b.trim().is_empty()), organization_id: &self.organization_id };
        let answer = ask(app, target, Method::POST, &format!("{}{path}", self.web()?), &lines, Some(body)).await?;
        let said: Value = serde_json::from_str(&answer.text).unwrap_or_default();
        let text = |key: &str| said[key].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
        match text("access_token").filter(|_| answer.is_ok()) {
            Some(access_token) => Ok(Tokens {
                access_token,
                refresh_token: text("refresh_token"),
                expires_at: said["expires_in"].as_i64().filter(|s| *s > 0).map(|s| Utc::now().timestamp_millis() + s * 1000),
            }),
            None => bail!("{}", text("error_description").or_else(|| text("error")).unwrap_or_else(|| format!("The provider returned HTTP {}.", answer.status))),
        }
    }

    pub async fn exchange(&self, app: &App, code: &str, redirect: &str) -> anyhow::Result<Tokens> {
        let mut form = vec![("grant_type", "authorization_code"), ("code", code)];
        if self.provider != "bitbucket" {
            form.push(("redirect_uri", redirect));
        }
        self.ask_token(app, &form).await
    }
}

/// The token of a login. One from a sign-in is renewed when it is about to end, or when `force`: by one
/// process at a time, as most servers take each refresh token once.
pub async fn token(app: &App, login: &Login, force: bool) -> anyhow::Result<String> {
    let secret = login.open(app)?;
    let Some(app_id) = &login.oauth_app_id else { return Ok(secret) };
    let before: Tokens = serde_json::from_str(&secret)?;
    if (!force && !before.ends_soon()) || before.refresh_token.is_none() {
        return Ok(before.access_token);
    }
    let oauth = OauthApp::find(app, app_id).await?.context("The OAuth app of this connection was deleted.")?;
    let mut tx = app.db.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext($1))").bind(format!("git-oauth:{}", login.id)).execute(&mut *tx).await?;
    let now: Option<String> = sqlx::query_scalar("select secret from git_credential where id = $1").bind(&login.id).fetch_optional(&mut *tx).await?;
    let now = app.cipher.decrypt(&now.context("This Git connection was removed.")?).context("The saved git login cannot be read.")?;
    let now: Tokens = serde_json::from_str(&now)?;
    if now.access_token != before.access_token && !now.ends_soon() {
        return Ok(now.access_token);
    }
    let Some(refresh) = &now.refresh_token else { return Ok(now.access_token) };
    let mut next = oauth
        .ask_token(app, &[("grant_type", "refresh_token"), ("refresh_token", refresh)])
        .await
        .map_err(|e| anyhow!("Could not refresh the {} connection: {e:#} Reconnect it on the Git providers page.", oauth.name))?;
    next.refresh_token = next.refresh_token.or(now.refresh_token);
    sqlx::query("update git_credential set secret = $2, updated_at = now() where id = $1")
        .bind(&login.id)
        .bind(app.cipher.encrypt(&serde_json::to_string(&next)?))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(next.access_token)
}

/// The token was not taken.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Rejected(pub String);

/// Runs something with a login's token, and once more with a new one when a sign-in's token was not taken.
pub async fn with_token<'a, T>(app: &App, login: &Login, run: impl Fn(String) -> BoxFuture<'a, anyhow::Result<T>>) -> anyhow::Result<T> {
    match run(token(app, login, false).await?).await {
        Err(e) if login.is_oauth() && e.is::<Rejected>() => run(token(app, login, true).await?).await,
        done => done,
    }
}

/* What travels through a browser */

type Hmac256 = Hmac<Sha256>;

fn mac(app: &App, purpose: &str, payload: &str) -> Hmac256 {
    let key = Sha256::digest(format!("{purpose}:{}", app.auth_secret));
    Hmac256::new_from_slice(&key).expect("a key of any length is fine").chain_update(payload)
}

/// Signs what comes back through someone's browser.
pub fn sign(app: &App, purpose: &str, mut state: Value, minutes: i64) -> String {
    state["exp"] = (Utc::now().timestamp_millis() + minutes * 60_000).into();
    let payload = URL_SAFE_NO_PAD.encode(state.to_string());
    let signature = URL_SAFE_NO_PAD.encode(mac(app, purpose, &payload).finalize().into_bytes());
    format!("{payload}.{signature}")
}

/// What was signed, when it is ours and not too old.
pub fn signed<T: DeserializeOwned>(app: &App, purpose: &str, token: &str) -> Option<T> {
    let (payload, signature) = token.split_once('.')?;
    mac(app, purpose, payload).verify_slice(&URL_SAFE_NO_PAD.decode(signature).ok()?).ok()?;
    let state: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    state["exp"].as_i64().filter(|t| *t > Utc::now().timestamp_millis())?;
    serde_json::from_value(state).ok()
}

/* Where git servers reach Serve */

/// Whether a git server on the internet can open an address.
pub fn is_public(url: &str) -> bool {
    match Url::parse(url).ok().and_then(|u| u.host().map(|h| h.to_owned())) {
        Some(url::Host::Domain(name)) => name != "localhost" && !name.ends_with(".local") && !name.ends_with(".localhost"),
        Some(url::Host::Ipv4(ip)) => !net::is_private(ip.into()),
        Some(url::Host::Ipv6(ip)) => !net::is_private(ip.into()),
        None => false,
    }
}

/// Where webhooks go. SERVE_WEBHOOK_BASE_URL is for git servers on a private network. Err: why not.
pub async fn webhook_base(app: &App, provider: &str) -> anyhow::Result<Result<String, String>> {
    if let Ok(own) = std::env::var("SERVE_WEBHOOK_BASE_URL") {
        return Ok(Ok(own.trim_end_matches('/').to_owned()));
    }
    let url = settings::public_base_url(&app.db).await?;
    Ok(if is_public(&url) { Ok(prefer_https(url).await) } else { Err(format!("Set a public dashboard domain so {provider} can reach Serve.")) })
}

/// Where a git server sends the browser back.
pub async fn oauth_base(app: &App) -> anyhow::Result<Result<String, String>> {
    let url = settings::public_base_url(&app.db).await?;
    let allowed = std::env::var("SERVE_ALLOW_LOCAL_OAUTH").is_ok_and(|v| v == "1") && cfg!(debug_assertions);
    Ok(if is_public(&url) || allowed {
        Ok(url)
    } else {
        Err("OAuth needs a public dashboard address the provider can redirect to. Set a dashboard domain in Settings → Dashboard.".into())
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn state() {
        let app = App::for_tests("postgres://x/x");
        let token = sign(&app, "git-oauth", json!({ "appId": "a" }), 30);
        assert_eq!(signed::<Value>(&app, "git-oauth", &token).unwrap()["appId"], "a");
        assert!(signed::<Value>(&app, "github-app", &token).is_none() && signed::<Value>(&app, "git-oauth", &format!("x{token}")).is_none());
        assert!(signed::<Value>(&app, "git-oauth", &sign(&app, "git-oauth", json!({}), -1)).is_none());
    }

    #[test]
    fn public_addresses() {
        assert!(is_public("https://serve.example.com") && is_public("http://1.1.1.1:3000"));
        for own in ["http://localhost:3000", "http://10.1.2.3", "http://a.local", "http://[::1]", "x"] {
            assert!(!is_public(own), "{own}");
        }
    }
}
