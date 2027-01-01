//! CI jobs sign in with the identity token that GitHub Actions or GitLab signed for them, and nothing secret is in
//! the repository.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, TimeDelta, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, errors::ErrorKind, jwk::JwkSet};
use regex::Regex;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::FromRow;
use url::Url;

use crate::{
    App,
    actions::tokens::new_token,
    common::{
        activity::{self, Entry},
        ids::new_id,
        settings,
    },
    git::{self, Target},
};

const LASTS: TimeDelta = TimeDelta::minutes(60);

/// Why it may not, with the status to answer.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("{1}")]
    Said(u16, String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for Refused {
    fn from(e: sqlx::Error) -> Self {
        Self::Internal(e.into())
    }
}

fn no<T>(status: u16, why: impl Into<String>) -> Result<T, Refused> {
    Err(Refused::Said(status, why.into()))
}

#[derive(Debug, FromRow)]
struct Trust {
    id: String,
    organization_id: String,
    user_id: String,
    provider: String,
    host: Option<String>,
    repository: String,
    /// Kept from the first sign-in: a repository that someone else makes again with the name is another one.
    repository_id: Option<String>,
    branch: Option<String>,
    environment: Option<String>,
    scopes: Vec<String>,
    project_ids: Option<Vec<String>>,
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// "*" stands for anything.
fn fits(pattern: &str, text: &str) -> bool {
    let p = pattern.split('*').map(regex::escape).collect::<Vec<_>>().join(".*");
    Regex::new(&format!("^{p}$")).is_ok_and(|r| r.is_match(text))
}

impl Trust {
    fn is_github(&self) -> bool {
        self.provider == "github"
    }

    fn label(&self) -> &'static str {
        if self.is_github() { "GitHub Actions" } else { "GitLab CI" }
    }

    /// Who signs its tokens.
    fn issuer(&self) -> String {
        match (self.is_github(), &self.host) {
            (false, host) => format!("https://{}", host.as_deref().unwrap_or("gitlab.com")),
            (true, Some(host)) => format!("https://{host}/_services/token"),
            (true, None) => "https://token.actions.githubusercontent.com".into(),
        }
    }

    /// What a job runs for: refs/heads/main, refs/tags/v1, refs/pull/3/merge.
    fn reference(&self, c: &Value) -> String {
        let r = text(&c["ref"]);
        if self.is_github() {
            return r;
        }
        // A job of a merge request has the name of its branch, which whoever opens one chooses.
        if c["pipeline_source"] == "merge_request_event" {
            return format!("refs/merge-requests/{r}");
        }
        format!("refs/{}/{r}", if c["ref_type"] == "tag" { "tags" } else { "heads" })
    }

    fn repository_id(&self, c: &Value) -> String {
        text(if self.is_github() { &c["repository_id"] } else { &c["project_id"] })
    }

    /// Why a job with these claims may not sign in.
    fn mismatch(&self, c: &Value) -> Option<String> {
        let repository = text(if self.is_github() { &c["repository"] } else { &c["project_path"] });
        if repository.is_empty() || !repository.eq_ignore_ascii_case(&self.repository) {
            return Some(format!("This job runs in {}, not in {}.", if repository.is_empty() { "an unknown repository" } else { &repository }, self.repository));
        }
        let id = self.repository_id(c);
        if id.is_empty() {
            return Some("The identity token does not name its repository's id.".into());
        }
        if self.repository_id.as_ref().is_some_and(|own| *own != id) {
            return Some(format!(
                "{} is not the repository that signed in before: it was deleted and made again. Remove this CI sign-in in Serve and add it again.",
                self.repository
            ));
        }
        if let Some(branch) = self.branch.as_ref().filter(|b| !b.is_empty()) {
            let r = self.reference(c);
            let wanted = if branch.starts_with("refs/") { branch.clone() } else { format!("refs/heads/{branch}") };
            if !fits(&wanted, &r) {
                return Some(format!("This job runs for {}, and only {branch} may sign in.", if r.is_empty() { "an unknown branch" } else { &r }));
            }
        }
        if let Some(environment) = self.environment.as_ref().filter(|e| !e.is_empty() && c["environment"] != e.as_str()) {
            let now = text(&c["environment"]);
            let now = if now.is_empty() { "no environment".into() } else { format!("the environment {now}") };
            return Some(format!("This job runs in {now}, and only {environment} may sign in."));
        }
        None
    }

    async fn ask(&self, app: &App, url: &str) -> anyhow::Result<Value> {
        let target = Target { own_server: self.host.is_some(), organization_id: &self.organization_id };
        let a = git::ask(app, target, Method::GET, url, &[("accept", "application/json")], None).await?;
        anyhow::ensure!(a.is_ok(), "HTTP {}", a.status);
        Ok(serde_json::from_str(&a.text)?)
    }

    /// The signing keys of the issuer. `old`: how old they may be.
    async fn keys(&self, app: &App, old: Duration) -> Result<JwkSet, Refused> {
        /// By organization: whether an address may be asked at all is not the same for each.
        static KNOWN: LazyLock<Mutex<HashMap<String, (Instant, JwkSet)>>> = LazyLock::new(Mutex::default);
        let issuer = self.issuer();
        let key = format!("{} {issuer}", self.organization_id);
        if let Some((_, keys)) = KNOWN.lock().expect("nothing panics while it is held").get(&key).filter(|(at, _)| at.elapsed() < old) {
            return Ok(keys.clone());
        }
        let read = async {
            let doc = self.ask(app, &format!("{issuer}/.well-known/openid-configuration")).await?;
            anyhow::ensure!(doc["issuer"] == issuer.as_str(), "it names itself {}", text(&doc["issuer"]));
            let uri = Url::parse(doc["jwks_uri"].as_str().unwrap_or_default())?;
            anyhow::ensure!(uri.origin() == Url::parse(&issuer)?.origin(), "its keys are on another server");
            let mut all = self.ask(app, uri.as_str()).await?;
            // Kinds that are not known here are no reason to read none.
            let keys: Vec<Value> = all["keys"].as_array_mut().map(std::mem::take).ok_or_else(|| anyhow::anyhow!("it lists no keys"))?;
            let keys: Vec<Value> = keys.into_iter().filter(|k| serde_json::from_value::<jsonwebtoken::jwk::Jwk>(k.clone()).is_ok()).collect();
            anyhow::Ok(serde_json::from_value::<JwkSet>(json!({ "keys": keys }))?)
        };
        let keys = read.await.or_else(|e| no(502, format!("Serve could not read the signing keys of {issuer}: {e:#}")))?;
        let mut known = KNOWN.lock().expect("nothing panics while it is held");
        if known.len() > 500 {
            known.clear();
        }
        known.insert(key, (Instant::now(), keys.clone()));
        Ok(keys)
    }

    async fn claims(&self, app: &App, token: &str) -> Result<Value, Refused> {
        let invalid = || no(401, "The identity token is not valid.");
        let Ok(head) = jsonwebtoken::decode_header(token) else { return invalid() };
        // Only signatures with a public key: one with a shared secret proves nothing.
        if !matches!(
            head.alg,
            Algorithm::RS256 | Algorithm::RS384 | Algorithm::RS512 | Algorithm::PS256 | Algorithm::PS384 | Algorithm::PS512 | Algorithm::ES256 | Algorithm::ES384
        ) {
            return invalid();
        }
        let find = |keys: &JwkSet| match &head.kid {
            Some(kid) => keys.find(kid).cloned(),
            None => keys.keys.first().filter(|_| keys.keys.len() == 1).cloned(),
        };
        let mut key = find(&self.keys(app, Duration::from_secs(600)).await?);
        if key.is_none() {
            // A new key: read again, but not each time that someone sends a made-up one.
            key = find(&self.keys(app, Duration::from_secs(30)).await?);
        }
        let Some(key) = key.and_then(|k| DecodingKey::from_jwk(&k).ok()) else { return invalid() };
        let (issuer, own) = (self.issuer(), settings::public_base_url(&app.db).await?);
        let mut rules = Validation::new(head.alg);
        rules.set_issuer(&[&issuer]);
        rules.set_audience(&[&own]);
        rules.set_required_spec_claims(&["exp", "iss", "aud"]);
        rules.leeway = 60;
        match jsonwebtoken::decode::<Value>(token, &key, &rules) {
            Ok(t) if t.claims["iat"].is_number() => Ok(t.claims),
            Ok(_) => no(401, "The identity token is not valid: missing required \"iat\" claim"),
            Err(e) => match e.kind() {
                ErrorKind::ExpiredSignature => no(401, "The identity token expired. Ask for a new one in the same step."),
                ErrorKind::InvalidAudience => no(401, format!("The identity token is for another audience. Ask for one with the audience {own}")),
                ErrorKind::InvalidIssuer => no(401, format!("The identity token is not from {issuer}.")),
                ErrorKind::MissingRequiredClaim(c) => no(401, format!("The identity token is not valid: missing required \"{c}\" claim")),
                _ => invalid(),
            },
        }
    }
}

/// Trades the identity token of a job for an API token that lasts an hour.
pub async fn login(app: &App, id: &str, token: &str, ip: Option<String>) -> Result<(String, DateTime<Utc>), Refused> {
    let row: Option<Trust> =
        sqlx::query_as("select id, organization_id, user_id, provider, host, repository, repository_id, branch, environment, scopes, project_ids from ci_trust where id = $1")
            .bind(id)
            .fetch_optional(&app.db)
            .await?;
    let Some(t) = row else { return no(404, "This CI sign-in does not exist. It may have been removed.") };
    let claims = t.claims(app, token).await?;
    if let Some(why) = t.mismatch(&claims) {
        return no(403, why);
    }
    let member: bool =
        sqlx::query_scalar("select exists (select 1 from member where organization_id = $1 and user_id = $2)").bind(&t.organization_id).bind(&t.user_id).fetch_one(&app.db).await?;
    if !member {
        return no(403, "The person who added this CI sign-in is no longer a member of the organization.");
    }
    // Kept at the first sign-in, by one job only when two start at once.
    let kept = sqlx::query("update ci_trust set repository_id = $2, last_used_at = now() where id = $1 and (repository_id is null or repository_id = $2)")
        .bind(&t.id)
        .bind(t.repository_id(&claims))
        .execute(&app.db)
        .await?;
    if kept.rows_affected() != 1 {
        return no(403, "This CI sign-in was removed or belongs to another repository.");
    }
    let ((token, hash, start), ends) = (new_token(), Utc::now() + LASTS);
    sqlx::query("insert into api_token (id, organization_id, user_id, name, token_hash, prefix, scopes, project_ids, expires_at, ci_trust_id) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)")
        .bind(new_id())
        .bind(&t.organization_id)
        .bind(&t.user_id)
        .bind(format!("{}: {}", t.label(), t.repository))
        .bind(hash)
        .bind(start)
        .bind(&t.scopes)
        .bind(&t.project_ids)
        .bind(ends)
        .bind(&t.id)
        .execute(&app.db)
        .await?;
    let run = text(if t.is_github() { &claims["run_id"] } else { &claims["pipeline_id"] });
    let run = if run.is_empty() { run } else { format!(", run {run}") };
    let r = t.reference(&claims);
    let r = r.strip_prefix("refs/heads/").or_else(|| r.strip_prefix("refs/")).unwrap_or(&r);
    let from = ip.map(|ip| format!(" from {ip}")).unwrap_or_default();
    let message = format!("{} signed in for {} ({r}{run}){from}", t.label(), t.repository);
    activity::log(&app.db, Entry { user_id: Some(&t.user_id), organization_id: Some(&t.organization_id), action: "token.ci-login", message, ..Entry::default() }).await;
    Ok((token, ends))
}

/// Each job makes a new one, so old ones go when they end.
pub async fn prune(app: &App) -> sqlx::Result<()> {
    sqlx::query("delete from api_token where ci_trust_id is not null and expires_at < now()").execute(&app.db).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trust(provider: &str) -> Trust {
        Trust {
            id: "t".into(),
            organization_id: "o".into(),
            user_id: "u".into(),
            provider: provider.into(),
            host: None,
            repository: "Acme/web".into(),
            repository_id: None,
            branch: Some("main".into()),
            environment: None,
            scopes: Vec::new(),
            project_ids: None,
        }
    }

    #[test]
    fn who_may() {
        let t = trust("github");
        let job = |r: &str| json!({ "repository": "acme/web", "repository_id": "7", "ref": r });
        assert_eq!(t.mismatch(&job("refs/heads/main")), None);
        assert!(t.mismatch(&job("refs/heads/mainly")).unwrap().contains("only main may"));
        assert!(t.mismatch(&json!({ "repository": "acme/other", "repository_id": "7" })).unwrap().contains("not in Acme/web"));
        assert!(t.mismatch(&json!({ "repository": "acme/web" })).unwrap().contains("does not name"));
        let pinned = Trust { repository_id: Some("8".into()), ..trust("github") };
        assert!(pinned.mismatch(&job("refs/heads/main")).unwrap().contains("made again"));
        let tags = Trust { branch: Some("refs/tags/v*".into()), environment: Some("prod".into()), ..trust("github") };
        assert!(tags.mismatch(&job("refs/tags/v1.2")).unwrap().contains("no environment, and only prod"));
        // A merge request's branch may be called main, and is not.
        let g = trust("gitlab");
        let job = |source: &str| json!({ "project_path": "acme/web", "project_id": 7, "ref": "main", "ref_type": "branch", "pipeline_source": source });
        assert_eq!(g.mismatch(&job("push")), None);
        assert!(g.mismatch(&job("merge_request_event")).is_some());
        assert_eq!((t.issuer(), g.issuer()), ("https://token.actions.githubusercontent.com".into(), "https://gitlab.com".into()));
    }
}
