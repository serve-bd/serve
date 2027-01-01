//! The sign-in providers: GitHub, Google, Microsoft, GitLab, Bitbucket and one OpenID Connect provider (a
//! company login), from Settings → Sign-in.

use std::{
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, jwk::JwkSet};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;

use crate::{App, common::settings, dashboard::prefer_https, instance, variables::vars::encoded};

pub const ALL: [&str; 6] = ["github", "google", "microsoft", "gitlab", "bitbucket", "oidc"];
/// Providers that check email addresses themselves; an admin cannot make them say someone else's.
pub const LINK_BY_EMAIL: [&str; 2] = ["github", "google"];

const TIMEOUT: Duration = Duration::from_secs(10);

/// A provider that is on and complete.
pub struct Provider {
    pub id: &'static str,
    pub client_id: String,
    client_secret: String,
    /// Where it sends people back to.
    redirect_uri: String,
    pub settings: Value,
}

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default().trim()
}

pub fn list(v: &Value) -> Vec<&str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

/// Enabled and complete, as the sign-in page offers them.
pub fn is_active(id: &str, p: &Value) -> bool {
    p["enabled"] == true && !text(p, "clientId").is_empty() && !text(p, "clientSecret").is_empty() && (id != "oidc" || !text(p, "issuer").is_empty())
}

pub async fn provider(app: &App, id: &str) -> anyhow::Result<Option<Provider>> {
    let Some(id) = ALL.into_iter().find(|x| *x == id) else { return Ok(None) };
    let settings = settings::get(&app.db, "signIn").await?.unwrap_or_default()["providers"][id].clone();
    let Some(client_secret) = settings["clientSecret"].as_str().and_then(|s| app.cipher.decrypt(s)).filter(|_| is_active(id, &settings)) else { return Ok(None) };
    // https when the domain answers there, as shown on the sign-in settings page.
    let base = prefer_https(settings::public_base_url(&app.db).await?).await;
    Ok(Some(Provider { id, client_id: text(&settings, "clientId").into(), client_secret, redirect_uri: format!("{base}/api/auth/callback/{id}"), settings }))
}

/// Who someone is at a provider.
#[derive(Debug, Default)]
pub struct Profile {
    /// Stays the same when the name or email changes.
    pub account_id: String,
    pub name: String,
    pub email: String,
    pub email_verified: bool,
    pub image: Option<String>,
    /// The allowed GitHub organizations they are in.
    pub github_orgs: Vec<String>,
}

pub struct Tokens {
    pub access: Option<String>,
    pub refresh: Option<String>,
    pub id: Option<String>,
    pub access_expires: Option<DateTime<Utc>>,
    pub refresh_expires: Option<DateTime<Utc>>,
    pub scope: String,
}

/// Why someone at a provider may not come in, for the sign-in page to explain.
pub enum Outcome {
    In(Profile),
    Refused(&'static str),
}

/// What an OpenID Connect provider says of itself.
#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: Option<String>,
    pub jwks_uri: String,
    #[serde(default)]
    pub id_token_signing_alg_values_supported: Vec<String>,
    pub end_session_endpoint: Option<String>,
}

/// Its discovery document, kept for ten minutes.
async fn discover(issuer: &str) -> anyhow::Result<Discovery> {
    static KEPT: LazyLock<Mutex<Option<(String, Instant, Discovery)>>> = LazyLock::new(Mutex::default);
    let base = issuer.trim_end_matches('/');
    let url = if base.ends_with("/.well-known/openid-configuration") { base.to_owned() } else { format!("{base}/.well-known/openid-configuration") };
    let kept = KEPT.lock().expect("nothing panics while it is held").clone();
    if let Some((_, _, found)) = kept.filter(|(u, at, _)| *u == url && at.elapsed() < Duration::from_secs(600)) {
        return Ok(found);
    }
    let found: Discovery =
        instance::http().get(&url).timeout(TIMEOUT).send().await?.error_for_status()?.json().await.context("The provider's discovery document is not complete")?;
    *KEPT.lock().expect("nothing panics while it is held") = Some((url, Instant::now(), found.clone()));
    Ok(found)
}

async fn api(url: &str, token: &str) -> anyhow::Result<reqwest::Response> {
    let request = instance::http().get(url).bearer_auth(token).header("accept", "application/json").header("user-agent", "serve").timeout(TIMEOUT);
    Ok(request.send().await?)
}

async fn api_json(url: &str, token: &str) -> anyhow::Result<Value> {
    Ok(api(url, token).await?.error_for_status()?.json().await?)
}

/// The claims of an ID token that came straight from the provider's own address over TLS.
fn claims(token: Option<&str>) -> anyhow::Result<Value> {
    let part = token.and_then(|t| t.split('.').nth(1)).context("The provider sent no ID token")?;
    Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part.trim_end_matches('='))?)?)
}

/// Whether an email may use a provider with this list of domains (empty: any; subdomains count).
pub fn domain_allowed(domains: &[&str], email: &str) -> bool {
    let domain = email.trim().to_lowercase().rsplit('@').next().unwrap_or_default().to_owned();
    domains.is_empty() || domains.iter().any(|d| domain == *d || domain.strip_suffix(d).is_some_and(|rest| rest.ends_with('.')))
}

/// Whether this names one organization at Microsoft: its tenant ID or a domain of it.
pub fn is_single_tenant(tenant: &str) -> bool {
    !matches!(tenant.to_lowercase().as_str(), "" | "organizations" | "common" | "consumers")
}

impl Provider {
    /// The organization at Microsoft, or one of its shared sign-ins.
    fn tenant(&self) -> &str {
        Some(text(&self.settings, "tenantId")).filter(|t| !t.is_empty()).unwrap_or("organizations")
    }

    /// Whether its emails say who someone is, enough for a new account. Microsoft accounts can carry any
    /// email their organization lets them set: only one named organization is trusted.
    pub fn trusts_emails(&self) -> bool {
        self.id != "microsoft" || is_single_tenant(self.tenant())
    }

    pub fn domains(&self) -> Vec<&str> {
        list(&self.settings["allowedDomains"])
    }

    pub fn orgs(&self) -> Vec<&str> {
        if self.id == "github" { list(&self.settings["allowedOrgs"]) } else { Vec::new() }
    }

    fn gitlab(&self) -> &str {
        Some(text(&self.settings, "issuer").trim_end_matches('/')).filter(|i| !i.is_empty()).unwrap_or("https://gitlab.com")
    }

    /// Where the person goes to sign in.
    pub async fn authorize_url(&self, state: &str, verifier: &str, nonce: &str) -> anyhow::Result<String> {
        let (url, scopes): (String, Vec<&str>) = match self.id {
            "github" => {
                let mut scopes = vec!["read:user", "user:email"];
                // Private memberships too.
                scopes.extend((!self.orgs().is_empty()).then_some("read:org"));
                ("https://github.com/login/oauth/authorize".into(), scopes)
            }
            "google" => ("https://accounts.google.com/o/oauth2/v2/auth".into(), vec!["email", "profile", "openid"]),
            "microsoft" => {
                (format!("https://login.microsoftonline.com/{}/oauth2/v2.0/authorize", encoded(self.tenant())), vec!["openid", "profile", "email", "User.Read", "offline_access"])
            }
            "gitlab" => (format!("{}/oauth/authorize", self.gitlab()), vec!["read_user"]),
            "bitbucket" => ("https://bitbucket.org/site/oauth2/authorize".into(), vec!["account", "email"]),
            _ => {
                let mut scopes = list(&self.settings["scopes"]);
                if scopes.is_empty() {
                    scopes = vec!["openid", "email", "profile"];
                }
                if !scopes.contains(&"openid") {
                    scopes.insert(0, "openid");
                }
                (discover(text(&self.settings, "issuer")).await?.authorization_endpoint, scopes)
            }
        };
        let mut url = Url::parse(&url)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("state", state)
            .append_pair("scope", &scopes.join(" "))
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
        match self.id {
            "google" => drop(url.query_pairs_mut().append_pair("include_granted_scopes", "true")),
            "oidc" => drop(url.query_pairs_mut().append_pair("nonce", nonce)),
            _ => {}
        }
        Ok(url.into())
    }

    /// The tokens for the code the person came back with.
    pub async fn exchange(&self, code: &str, verifier: &str) -> anyhow::Result<Tokens> {
        let url = match self.id {
            "github" => "https://github.com/login/oauth/access_token".into(),
            "google" => "https://oauth2.googleapis.com/token".into(),
            "microsoft" => format!("https://login.microsoftonline.com/{}/oauth2/v2.0/token", encoded(self.tenant())),
            "gitlab" => format!("{}/oauth/token", self.gitlab()),
            "bitbucket" => "https://bitbucket.org/site/oauth2/access_token".into(),
            _ => discover(text(&self.settings, "issuer")).await?.token_endpoint,
        };
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", &self.redirect_uri),
            ("client_id", &self.client_id),
            ("client_secret", &self.client_secret),
        ];
        // A redirect would carry the secret elsewhere.
        let answer = instance::http_direct().post(url).form(&form).header("accept", "application/json").timeout(TIMEOUT).send().await?;
        let status = answer.status();
        let body: Value = answer.json().await.unwrap_or_default();
        if !status.is_success() || body["error"].is_string() {
            bail!("The provider refused the code (HTTP {}): {} {}", status.as_u16(), text(&body, "error"), text(&body, "error_description"));
        }
        let given = |key: &str| body[key].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
        let until = |key: &str| body[key].as_i64().map(|s| Utc::now() + chrono::Duration::seconds(s));
        let scope = body["scope"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(",");
        Ok(Tokens {
            access: given("access_token"),
            refresh: given("refresh_token"),
            id: given("id_token"),
            access_expires: until("expires_in"),
            refresh_expires: until("refresh_token_expires_in"),
            scope,
        })
    }

    /// Who the tokens are for, once the rules for the provider let them in.
    pub async fn who(&self, tokens: &Tokens, nonce: &str) -> anyhow::Result<Outcome> {
        let access = tokens.access.as_deref().unwrap_or_default();
        let profile = match self.id {
            "github" => return self.github(access).await,
            "google" => {
                let c = claims(tokens.id.as_deref())?;
                Profile { account_id: text(&c, "sub").into(), email_verified: c["email_verified"] == true, ..named(&c, "picture") }
            }
            "microsoft" => {
                let c = claims(tokens.id.as_deref())?;
                let email = text(&c, "email");
                let says = |key: &str| list(&c[key]).contains(&email);
                let verified = if c["email_verified"].is_null() {
                    !email.is_empty() && (says("verified_primary_email") || says("verified_secondary_email"))
                } else {
                    c["email_verified"] == true
                };
                Profile { account_id: text(&c, "oid").into(), email_verified: verified, image: None, ..named(&c, "picture") }
            }
            "gitlab" => {
                let user = api_json(&format!("{}/api/v4/user", self.gitlab()), access).await?;
                if user["state"] != "active" || user["locked"] == true {
                    bail!("The GitLab account is not active");
                }
                // It says when the email was confirmed, not whether.
                let verified = user["confirmed_at"].as_str().is_some_and(|c| !c.is_empty()) || user["email_verified"] == true;
                let mut profile = Profile { account_id: user["id"].to_string(), email_verified: verified, ..named(&user, "avatar_url") };
                if profile.name.is_empty() {
                    profile.name = text(&user, "username").into();
                }
                profile
            }
            "bitbucket" => {
                let base = "https://api.bitbucket.org/2.0";
                let (user, emails) = tokio::try_join!(async { api_json(&format!("{base}/user"), access).await }, async { api_json(&format!("{base}/user/emails"), access).await })?;
                // An address that is not confirmed is never used.
                let confirmed: Vec<&Value> = emails["values"].as_array().into_iter().flatten().filter(|e| e["is_confirmed"] == true && e["email"].is_string()).collect();
                let email = confirmed.iter().find(|e| e["is_primary"] == true).or(confirmed.first()).context("Bitbucket gives no confirmed email")?;
                let first = |keys: [&str; 2]| keys.into_iter().map(|k| text(&user, k)).find(|v| !v.is_empty()).unwrap_or_default().to_owned();
                Profile {
                    account_id: first(["uuid", "account_id"]),
                    name: first(["display_name", "username"]),
                    email: text(email, "email").into(),
                    email_verified: true,
                    image: user["links"]["avatar"]["href"].as_str().map(str::to_owned),
                    ..Profile::default()
                }
            }
            _ => {
                let discovery = discover(text(&self.settings, "issuer")).await?;
                let c = self.verified_claims(&discovery, tokens.id.as_deref().context("The provider sent no ID token")?, nonce).await?;
                let info = match &discovery.userinfo_endpoint {
                    Some(url) if text(&c, "email").is_empty() => {
                        let info = api_json(url, access).await?;
                        // Another person's details must not come with this token.
                        anyhow::ensure!(info["sub"] == c["sub"], "The provider's user details are of someone else");
                        info
                    }
                    _ => c.clone(),
                };
                Profile { account_id: text(&c, "sub").into(), email_verified: info["email_verified"] == true, ..named(&info, "picture") }
            }
        };
        if profile.account_id.is_empty() || profile.account_id == "null" {
            bail!("The provider did not say who this is");
        }
        if !domain_allowed(&self.domains(), &profile.email) || (!self.domains().is_empty() && profile.email.is_empty()) {
            return Ok(Outcome::Refused("email_domain_not_allowed"));
        }
        Ok(Outcome::In(profile))
    }

    /// The claims of a company login's ID token: signed by it, for this client, for this sign-in.
    async fn verified_claims(&self, d: &Discovery, token: &str, nonce: &str) -> anyhow::Result<Value> {
        let header = jsonwebtoken::decode_header(token)?;
        // Only signatures with a public key: "none" and shared secrets prove nothing.
        let public = !matches!(header.alg, Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512);
        let name = serde_json::to_value(header.alg)?;
        let offered = d.id_token_signing_alg_values_supported.is_empty() || d.id_token_signing_alg_values_supported.iter().any(|a| name == a.as_str());
        anyhow::ensure!(public && offered, "The ID token is signed with {name}");
        let keys: JwkSet = instance::http().get(Url::parse(&d.jwks_uri)?).timeout(TIMEOUT).send().await?.error_for_status()?.json().await?;
        let key = match &header.kid {
            Some(kid) => keys.find(kid),
            None => keys.keys.first().filter(|_| keys.keys.len() == 1),
        };
        let mut rules = Validation::new(header.alg);
        rules.set_issuer(&[&d.issuer]);
        rules.set_audience(&[&self.client_id]);
        rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        let claims = jsonwebtoken::decode::<Value>(token, &DecodingKey::from_jwk(key.context("The ID token's key is not one of the provider's")?)?, &rules)?.claims;
        anyhow::ensure!(!nonce.is_empty() && claims["nonce"] == nonce, "The ID token is for another sign-in");
        Ok(claims)
    }

    /// GitHub: the rules for its organizations are checked on every sign-in and link.
    async fn github(&self, token: &str) -> anyhow::Result<Outcome> {
        let user = api_json("https://api.github.com/user", token).await?;
        let emails: Vec<Value> = match api_json("https://api.github.com/user/emails", token).await {
            Ok(Value::Array(emails)) => emails,
            _ => Vec::new(),
        };
        let orgs = self.orgs();
        let verified = |e: &&Value| e["verified"] == true;
        let primary = |e: &&Value| e["primary"] == true;
        let shown = text(&user, "email");
        let email = if shown.is_empty() {
            // A verified address first where it decides who comes in.
            let good: Vec<&Value> = emails.iter().filter(|e| orgs.is_empty() || verified(e)).collect();
            let pick = good.iter().find(|e| primary(e)).copied().or(good.first().copied()).or_else(|| emails.iter().find(primary)).or(emails.first());
            pick.map(|e| text(e, "email")).unwrap_or_default()
        } else {
            shown
        };
        let is_verified = emails.iter().any(|e| text(e, "email") == email && e["verified"] == true);
        let domains = self.domains();
        if (!domains.is_empty() && (email.is_empty() || !domain_allowed(&domains, email))) || (!orgs.is_empty() && (email.is_empty() || (!domains.is_empty() && !is_verified))) {
            return Ok(Outcome::Refused("email_domain_not_allowed"));
        }
        let login = text(&user, "login");
        let mut github_orgs = Vec::new();
        if !orgs.is_empty() {
            let mut why = "github_org_not_allowed";
            for org in orgs {
                match membership(org, login, token).await {
                    None => github_orgs.push(org.to_owned()),
                    // The most useful reason: a setup problem that can be fixed, before "not a member".
                    Some("github_org_restricted") => why = "github_org_restricted",
                    Some("github_org_no_scope") if why == "github_org_not_allowed" => why = "github_org_no_scope",
                    Some(_) => {}
                }
            }
            if github_orgs.is_empty() {
                return Ok(Outcome::Refused(why));
            }
        }
        let name = Some(text(&user, "name")).filter(|n| !n.is_empty()).unwrap_or(login);
        let image = user["avatar_url"].as_str().map(str::to_owned);
        Ok(Outcome::In(Profile { account_id: user["id"].to_string(), name: name.into(), email: email.into(), email_verified: is_verified, image, github_orgs }))
    }
}

fn named(v: &Value, picture: &str) -> Profile {
    Profile { name: text(v, "name").into(), email: text(v, "email").into(), image: v[picture].as_str().map(str::to_owned), ..Profile::default() }
}

/// None for an active member of a GitHub organization, else why not.
async fn membership(org: &str, login: &str, token: &str) -> Option<&'static str> {
    let ask = async {
        let answer = api(&format!("https://api.github.com/user/memberships/orgs/{}", encoded(org)), token).await?;
        let scopes = answer.headers().get("x-oauth-scopes").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
        let status = answer.status();
        let body: Value = answer.json().await.unwrap_or_default();
        if status.is_success() {
            return Ok((body["state"] != "active").then_some("github_org_not_allowed"));
        }
        let message = text(&body, "message");
        tracing::warn!("GitHub membership check for {org}: HTTP {} {message} (scopes: {scopes})", status.as_u16());
        let may_see = scopes.split(',').any(|s| matches!(s.trim(), "read:org" | "write:org" | "admin:org"));
        anyhow::Ok(Some(match may_see {
            false => "github_org_no_scope",
            true if status.as_u16() == 403 && message.to_lowercase().contains("restrict") => "github_org_restricted",
            true => "github_org_not_allowed",
        }))
    };
    let why = ask.await.unwrap_or(Some("github_org_not_allowed"))?;
    // A private membership can be hidden (app restrictions, a missing scope): a public one still counts, and
    // needs no token.
    let url = format!("https://api.github.com/orgs/{}/public_members/{}", encoded(org), encoded(login));
    let public = instance::http_direct().get(url).header("user-agent", "serve").timeout(TIMEOUT).send().await;
    if public.is_ok_and(|r| r.status().as_u16() == 204) { None } else { Some(why) }
}

/// Where a company login's own session ends, for someone who came in through it.
pub async fn sign_out_url(app: &App, user_id: &str) -> Option<String> {
    let token: Option<String> = sqlx::query_scalar("select id_token from account where user_id = $1 and provider_id = 'oidc' order by updated_at desc limit 1")
        .bind(user_id)
        .fetch_optional(&app.db)
        .await
        .ok()?;
    let token = token?;
    let provider = provider(app, "oidc").await.ok()??;
    let mut url = Url::parse(&discover(text(&provider.settings, "issuer")).await.ok()?.end_session_endpoint?).ok()?;
    if token.is_empty() {
        url.query_pairs_mut().append_pair("client_id", &provider.client_id);
    } else {
        url.query_pairs_mut().append_pair("id_token_hint", &token);
    }
    Some(url.into())
}

/// A provider's name as people see it: the company login's own label, or the product it was set up as.
pub fn label(id: &str, p: &Value) -> String {
    const PRESETS: [(&str, &str); 13] = [
        ("keycloak", "Keycloak"),
        ("authentik", "Authentik"),
        ("okta", "Okta"),
        ("auth0", "Auth0"),
        ("zitadel", "Zitadel"),
        ("pocket-id", "Pocket ID"),
        ("authelia", "Authelia"),
        ("kanidm", "Kanidm"),
        ("casdoor", "Casdoor"),
        ("logto", "Logto"),
        ("dex", "Dex"),
        ("gitea", "Gitea or Forgejo"),
        ("infomaniak", "Infomaniak"),
    ];
    let own = match id {
        "github" => "GitHub",
        "google" => "Google",
        "microsoft" => "Microsoft",
        "gitlab" => "GitLab",
        "bitbucket" => "Bitbucket",
        _ => Some(text(p, "label")).filter(|l| !l.is_empty()).or_else(|| PRESETS.iter().find(|(id, _)| p["preset"] == *id).map(|(_, name)| *name)).unwrap_or("OpenID Connect"),
    };
    own.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_domains() {
        assert!(domain_allowed(&["a.test"], "x@a.test") && domain_allowed(&["a.test"], "X@Sub.A.test") && domain_allowed(&[], ""));
        assert!(!domain_allowed(&["a.test"], "x@ba.test") && !domain_allowed(&["a.test"], "x@a.test@b.test") && !domain_allowed(&["a.test"], ""));
    }
}
