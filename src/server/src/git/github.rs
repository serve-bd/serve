//! GitHub Apps. Each organization makes its own, from a form Serve fills in.

use std::{collections::HashMap, sync::LazyLock, time::Duration};

use anyhow::{Context, anyhow, bail};
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use url::Url;

use super::{Login, is_public, providers::Repository};
use crate::{
    App,
    common::{net, retry::retry, settings},
    dashboard::prefer_https,
    instance,
};

/// What `sign` and `signed` call the state of a setup.
pub const STATE: &str = "github-app";

fn api() -> String {
    std::env::var("SERVE_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into())
}

/// The secret of a login with the provider `github-app`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Secret {
    pub app_id: i64,
    pub slug: String,
    pub html_url: String,
    pub pem: String,
    pub webhook_secret: String,
    pub client_id: String,
    pub client_secret: String,
    pub installation_id: Option<i64>,
    /// Whose account it is installed on.
    pub account: Option<String>,
}

/// A setup on its way through GitHub.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    pub credential_id: String,
    pub organization_id: String,
    pub user_id: String,
    /// The GitHub organization the app is made in; None for a person's account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

impl Secret {
    pub fn read(app: &App, login: &Login) -> anyhow::Result<Self> {
        Ok(serde_json::from_str(&login.open(app)?)?)
    }

    pub async fn save(&self, app: &App, id: &str) -> anyhow::Result<()> {
        let sealed = app.cipher.encrypt(&serde_json::to_string(self)?);
        sqlx::query("update git_credential set secret = $2, updated_at = now() where id = $1").bind(id).bind(sealed).execute(&app.db).await?;
        Ok(())
    }

    /// A token that speaks for the app itself, for 9 minutes.
    fn own_token(&self) -> anyhow::Result<String> {
        let now = Utc::now().timestamp();
        let claims = json!({ "iat": now - 60, "exp": now + 540, "iss": self.app_id.to_string() });
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(self.pem.as_bytes()).context("The private key of the GitHub App cannot be read.")?;
        Ok(jsonwebtoken::encode(&jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256), &claims, &key)?)
    }

    pub async fn installation(&self, id: i64) -> anyhow::Result<Value> {
        ask(Method::GET, &format!("/app/installations/{id}"), &self.own_token()?, None).await
    }

    /// Whether an installation that came without our signed state may be taken: the one it has, or one on the
    /// same account. Anyone can install an app that is public, and a link with their installation must not lead
    /// this connection to their account.
    pub fn takes(&self, installation: &Value) -> bool {
        let same = |account: &String| installation["account"]["login"].as_str().is_some_and(|l| l.eq_ignore_ascii_case(account));
        (self.installation_id.is_some() && self.installation_id == installation["id"].as_i64()) || self.account.as_ref().is_some_and(same)
    }
}

/// Asks GitHub's API; once more when GitHub itself has trouble.
pub async fn ask(method: Method, path: &str, token: &str, body: Option<Value>) -> anyhow::Result<Value> {
    let (method, body) = (&method, body.as_ref());
    retry("Asking GitHub", &[1], &mut |_| {}, || {
        Box::pin(async move {
            let ask = instance::http()
                .request(method.clone(), format!("{}{path}", api()))
                .header("accept", "application/vnd.github+json")
                .header("x-github-api-version", "2022-11-28")
                .bearer_auth(token)
                .timeout(Duration::from_secs(20));
            let res = if let Some(body) = body { ask.json(body) } else { ask }
                .send()
                .await
                .map_err(|e| if e.is_timeout() { anyhow!("GitHub did not answer within 20 seconds. It is usually brief: try again.") } else { anyhow!(net::reason(&e)) })?;
            let status = res.status();
            if status.is_server_error() {
                bail!("GitHub: HTTP {}", status.as_u16());
            }
            let answer: Value = res.json().await.unwrap_or_default();
            if !status.is_success() {
                bail!("GitHub: {}", answer["message"].as_str().map_or_else(|| format!("HTTP {}", status.as_u16()), str::to_owned));
            }
            Ok(answer)
        })
    })
    .await
}

static TOKENS: LazyLock<Mutex<HashMap<String, (String, DateTime<Utc>)>>> = LazyLock::new(Mutex::default);

/// A token for the repositories the app may see. It lasts an hour and is kept until 5 minutes before its end.
pub async fn token(app: &App, login: &Login) -> anyhow::Result<String> {
    if let Some((token, until)) = TOKENS.lock().await.get(&login.id)
        && *until - Utc::now() > TimeDelta::minutes(5)
    {
        return Ok(token.clone());
    }
    let secret = Secret::read(app, login)?;
    let id = secret.installation_id.context("The GitHub App is not installed yet. Finish the installation from the Git providers page.")?;
    let answer = ask(Method::POST, &format!("/app/installations/{id}/access_tokens"), &secret.own_token()?, None).await.map_err(|e| {
        let text = format!("{e:#}").to_lowercase();
        if ["integration not found", "bad credentials", "a json web token"].iter().any(|w| text.contains(w)) {
            return anyhow!("GitHub no longer accepts the \"{}\" app. It may have been deleted on GitHub. Reconnect GitHub in Git providers.", secret.slug);
        }
        if text.contains("not found") {
            return anyhow!("The \"{}\" GitHub App is no longer installed. Install it again from Git providers.", secret.slug);
        }
        e
    })?;
    let token = answer["token"].as_str().context("GitHub sent no token.")?.to_owned();
    let until = answer["expires_at"].as_str().and_then(|t| t.parse().ok()).unwrap_or_else(Utc::now);
    TOKENS.lock().await.insert(login.id.clone(), (token.clone(), until));
    Ok(token)
}

/// After the app was removed, or may do other things.
pub async fn forget_token(id: &str) {
    TOKENS.lock().await.remove(id);
}

pub async fn repositories(app: &App, login: &Login) -> anyhow::Result<Vec<Repository>> {
    let token = token(app, login).await?;
    let mut all: Vec<Repository> = Vec::new();
    for page in 1..=10 {
        let answer = ask(Method::GET, &format!("/installation/repositories?per_page=100&page={page}"), &token, None).await?;
        let part = answer["repositories"].as_array().map(Vec::as_slice).unwrap_or_default();
        all.extend(part.iter().map(Repository::of_github));
        if part.len() < 100 || answer["total_count"].as_u64().is_some_and(|n| all.len() as u64 >= n) {
            break;
        }
    }
    all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(all)
}

/// The form GitHub makes an app from.
pub async fn manifest(app: &App, credential_id: &str) -> anyhow::Result<Value> {
    let base = settings::public_base_url(&app.db).await?;
    let start: String = credential_id.chars().take(4).collect();
    let name = match settings::text(&app.db, "instanceName").await?.filter(|n| n != "Serve") {
        Some(name) => format!("{name} {start}"),
        None => {
            let host = Url::parse(&base)?.host_str().unwrap_or_default().trim_matches(['[', ']']).to_owned();
            let host: String = host.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).take(24).collect();
            format!("Serve {host} {start}")
        }
    };
    let setup = format!("{base}/api/github/setup");
    Ok(json!({
        "name": name.chars().take(34).collect::<String>(),
        "url": base,
        "hook_attributes": { "url": format!("{}/api/webhooks/github/{credential_id}", prefer_https(base.clone()).await), "active": true },
        "redirect_url": format!("{base}/api/github/manifest"),
        "callback_urls": [setup],
        "setup_url": setup,
        "setup_on_update": true,
        "public": false,
        "default_permissions": { "contents": "read", "metadata": "read", "pull_requests": "write", "statuses": "write", "deployments": "write" },
        "default_events": ["push", "pull_request"],
    }))
}

/// Trades the code GitHub sends once for the app's secrets.
pub async fn convert(code: &str) -> anyhow::Result<Value> {
    let url = format!("{}/app-manifests/{}/conversions", api(), net::component(code));
    let res = instance::http().post(url).header("accept", "application/vnd.github+json").timeout(Duration::from_secs(20)).send().await.map_err(|e| anyhow!(net::reason(&e)))?;
    if !res.status().is_success() {
        bail!("GitHub rejected the app setup (HTTP {}). Start again from the dashboard.", res.status().as_u16());
    }
    Ok(res.json().await?)
}

/// owner/repository of any address of GitHub, in small letters.
pub fn full_name(url: &str) -> String {
    let url = url.trim().to_lowercase();
    let url = url.strip_prefix("git@github.com:").unwrap_or(&url);
    let url = ["https://", "http://"].iter().find_map(|s| url.strip_prefix(s)).unwrap_or(url);
    let url = url.strip_prefix("www.").unwrap_or(url);
    let url = url.strip_prefix("github.com/").unwrap_or(url);
    url.trim_end_matches('/').trim_end_matches(".git").to_owned()
}

/// Leads every app's webhook to the dashboard's address of now: GitHub keeps the one an app was made with.
pub async fn sync_webhooks(app: &App) -> anyhow::Result<()> {
    let base = prefer_https(settings::public_base_url(&app.db).await?).await;
    if !is_public(&base) {
        return Ok(());
    }
    let ids: Vec<String> = sqlx::query_scalar("select id from git_credential where provider = 'github-app'").fetch_all(&app.db).await?;
    for id in ids {
        let one = async {
            let Some(login) = Login::find(app, &id).await? else { return Ok(()) };
            let token = Secret::read(app, &login)?.own_token()?;
            let url = format!("{base}/api/webhooks/github/{id}");
            if ask(Method::GET, "/app/hook/config", &token, None).await?["url"] != url.as_str() {
                ask(Method::PATCH, "/app/hook/config", &token, Some(json!({ "url": url, "content_type": "json" }))).await?;
            }
            anyhow::Ok(())
        };
        if let Err(e) = one.await {
            tracing::warn!("Could not update the webhook of the GitHub App {id}: {e:#}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A code that does not exist: GitHub looks for it. It refuses (403) a request that it does not like.
    #[tokio::test]
    #[ignore = "asks GitHub"]
    async fn github_takes_our_requests() {
        assert_eq!(convert("not-a-code").await.unwrap_err().to_string(), "GitHub rejected the app setup (HTTP 404). Start again from the dashboard.");
        // Not "Request forbidden by administrative rules".
        assert_eq!(ask(Method::GET, "/app", "nothing", None).await.unwrap_err().to_string(), "GitHub: Bad credentials");
    }

    #[test]
    fn names() {
        for url in ["https://github.com/A/b.git", "git@github.com:a/B.git", " http://www.github.com/a/b/ ", "a/b"] {
            assert_eq!(full_name(url), "a/b", "{url}");
        }
    }

    #[test]
    fn installations() {
        let mut s = Secret {
            app_id: 1,
            slug: String::new(),
            html_url: String::new(),
            pem: String::new(),
            webhook_secret: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            installation_id: None,
            account: Some("Acme".into()),
        };
        let there = |id: i64, login: &str| json!({ "id": id, "account": { "login": login } });
        assert!(s.takes(&there(7, "acme")) && !s.takes(&there(7, "evil")));
        (s.installation_id, s.account) = (Some(7), None);
        assert!(s.takes(&there(7, "x")) && !s.takes(&there(8, "x")) && !s.takes(&json!({})));
    }
}
