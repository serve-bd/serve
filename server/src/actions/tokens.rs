//! API tokens and CI sign-ins.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;
use std::sync::LazyLock;
use strum::IntoEnumIterator;

use super::{Call, Done, Result, given, members::own_projects, sized, told, whole};
use crate::{
    access::{
        permissions::{Permission, Permissions, token_grants},
        session::Member,
    },
    common::{activity::Entry, crypto::sha256_hex, ids::new_id},
};

/// `srv_` and 30 random bytes; with its hash and the start that is shown.
pub fn new_token() -> (String, String, String) {
    let token = format!("srv_{}", URL_SAFE_NO_PAD.encode(rand::random::<[u8; 30]>()));
    let (hash, start) = (sha256_hex(&token), token[..10].to_owned());
    (token, hash, start)
}

/// Wanted scopes in the order the API lists them; "admin" alone stands for everything.
pub fn normal_grants(wanted: &[String]) -> Vec<&'static str> {
    let (permissions, admin) = token_grants(wanted);
    if admin { vec!["admin"] } else { Permission::iter().filter(|p| permissions.contains(p)).map(Permission::id).collect() }
}

/// Refuses scopes the person's own role does not have.
pub fn within_role(scopes: &[&str], permissions: &Permissions, is_admin: bool) -> Result<()> {
    let denied: Vec<&str> = scopes.iter().copied().filter(|s| if *s == "admin" { !is_admin } else { !permissions.iter().any(|p| p.id() == *s) }).collect();
    if denied.is_empty() { Ok(()) } else { Err(told(format!("Your role does not allow {}.", denied.join(", ")))) }
}

/// Checks what a token may do and reach against the person's own rights.
async fn limits(call: &Call, me: &Member, scopes: &[String], project_ids: Option<Vec<String>>) -> Result<(Vec<&'static str>, Option<Vec<String>>)> {
    let scopes = normal_grants(scopes);
    if scopes.is_empty() {
        return Err(told("scopes: Choose at least one permission"));
    }
    within_role(&scopes, &me.permissions, me.is_admin)?;
    let project_ids = match project_ids.filter(|ids| !ids.is_empty()) {
        Some(ids) => Some(own_projects(call, me, ids, "You can only choose projects you can reach.").await?),
        // Someone who reaches some projects makes a token for those.
        None => me.project_ids.clone(),
    };
    Ok((scopes, project_ids))
}

fn in_days(days: Option<i64>) -> Result<Option<DateTime<Utc>>> {
    days.map(|d| Ok(Utc::now() + TimeDelta::days(whole(d, "expiresInDays", 1, 3650)?))).transpose()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct New {
    name: String,
    scopes: Vec<String>,
    expires_in_days: Option<i64>,
    project_ids: Option<Vec<String>>,
}

pub async fn create(call: &Call) -> Done {
    let me = call.member().await?;
    let input: New = call.arg(0)?;
    let name = sized(&input.name, "name", 1, 60, "Enter a name")?;
    let (scopes, project_ids) = limits(call, &me, &input.scopes, input.project_ids).await?;
    let (token, hash, start) = new_token();
    sqlx::query("insert into api_token (id, organization_id, user_id, name, token_hash, prefix, scopes, project_ids, expires_at) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)")
        .bind(new_id())
        .bind(&me.org.id)
        .bind(&me.user.id)
        .bind(&name)
        .bind(hash)
        .bind(start)
        .bind(&scopes)
        .bind(project_ids)
        .bind(in_days(input.expires_in_days)?)
        .execute(call.db())
        .await?;
    call.log(&me, Entry { action: "token.created", message: format!("Created API token \"{name}\" ({})", scopes.join(", ")), ..Entry::default() }).await;
    Ok(json!({ "token": token }))
}

#[derive(FromRow)]
struct Token {
    id: String,
    name: String,
    token_hash: String,
    expires_at: Option<DateTime<Utc>>,
    paused_at: Option<DateTime<Utc>>,
    paused_by: Option<String>,
    oauth_client_id: Option<String>,
    ci_trust_id: Option<String>,
}

/// `owner`: only when this person made it.
async fn token(call: &Call, me: &Member, id: &str, owner: Option<&str>) -> Result<Option<Token>> {
    Ok(sqlx::query_as(
        "select id, name, token_hash, expires_at, paused_at, paused_by, oauth_client_id, ci_trust_id from api_token
         where id = $1 and organization_id = $2 and ($3::text is null or user_id = $3)",
    )
    .bind(id)
    .bind(&me.org.id)
    .bind(owner)
    .fetch_optional(call.db())
    .await?)
}

/// Whose tokens someone manages: with "manage members" everyone's, else their own.
fn managed(me: &Member) -> Option<&str> {
    (!me.can(Permission::MembersManage)).then_some(&me.user.id)
}

pub async fn pause(call: &Call) -> Done {
    let me = call.member().await?;
    let (id, pause): (String, bool) = (call.text(0)?, call.arg(1)?);
    let own = managed(&me);
    let token = token(call, &me, &id, own).await?.ok_or_else(|| told("Token not found."))?;
    if token.paused_at.is_some() == pause {
        return Ok(Value::Null);
    }
    if !pause && own.is_some() && token.paused_by.as_ref() != Some(&me.user.id) {
        return Err(told("Someone who manages members paused this token. Ask them to turn it on again."));
    }
    sqlx::query("update api_token set paused_at = case when $2 then now() end, paused_by = case when $2 then $3 end where id = $1")
        .bind(&token.id)
        .bind(pause)
        .bind(&me.user.id)
        .execute(call.db())
        .await?;
    let (action, did) = if pause { ("token.paused", "Paused") } else { ("token.resumed", "Turned on") };
    call.log(&me, Entry { action, message: format!("{did} API token \"{}\"", token.name), ..Entry::default() }).await;
    Ok(Value::Null)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rotate {
    #[serde(default)]
    keep_old_hours: i64,
    #[serde(default, deserialize_with = "given")]
    expires_in_days: Option<Option<i64>>,
}

/// A new secret for the same token. The old one may keep working for some hours.
pub async fn rotate(call: &Call) -> Done {
    let me = call.member().await?;
    let (id, input): (String, Rotate) = (call.text(0)?, call.arg(1)?);
    let keep = whole(input.keep_old_hours, "keepOldHours", 0, 720)?;
    let old = token(call, &me, &id, Some(&me.user.id)).await?;
    let old = old.ok_or_else(|| told("Token not found. Only the person who made a token can change its secret."))?;
    if old.oauth_client_id.is_some() || old.ci_trust_id.is_some() {
        return Err(told("This token belongs to a connected app. Connect the app again instead."));
    }
    let expires_at = input.expires_in_days.map_or(Ok(old.expires_at), in_days)?;
    let over = |at: Option<DateTime<Utc>>| at.is_some_and(|at| at <= Utc::now());
    if over(expires_at) {
        return Err(told("This token has expired. Choose a new expiry."));
    }
    let keep = (keep > 0 && !over(old.expires_at)).then_some(keep);
    let (token, hash, start) = new_token();
    // Only over the secret that was read: of two changes at once, one is told.
    let changed = sqlx::query("update api_token set token_hash = $3, prefix = $4, previous_hash = $5, previous_until = $6, expires_at = $7 where id = $1 and token_hash = $2")
        .bind(&old.id)
        .bind(&old.token_hash)
        .bind(hash)
        .bind(start)
        .bind(keep.map(|_| &old.token_hash))
        .bind(keep.map(|hours| Utc::now() + TimeDelta::hours(hours)))
        .bind(expires_at)
        .execute(call.db())
        .await?;
    if changed.rows_affected() == 0 {
        return Err(told("The secret was changed a moment ago. Reload the page."));
    }
    call.log(&me, Entry { action: "token.rotated", message: format!("Changed the secret of API token \"{}\"", old.name), ..Entry::default() }).await;
    Ok(json!({ "token": token }))
}

pub async fn revoke(call: &Call) -> Done {
    let me = call.member().await?;
    let name: Option<String> = sqlx::query_scalar("delete from api_token where id = $1 and organization_id = $2 and ($3::text is null or user_id = $3) returning name")
        .bind(call.text(0)?)
        .bind(&me.org.id)
        .bind(managed(&me))
        .fetch_optional(call.db())
        .await?;
    let name = name.ok_or_else(|| told("Token not found."))?;
    call.log(&me, Entry { action: "token.revoked", message: format!("Revoked API token \"{name}\""), ..Entry::default() }).await;
    Ok(Value::Null)
}

/* CI jobs that sign in without a saved token */

/// A provider's name and its public host.
fn provider(id: &str) -> Option<(&'static str, &'static str)> {
    match id {
        "github" => Some(("GitHub Actions", "github.com")),
        "gitlab" => Some(("GitLab CI", "gitlab.com")),
        _ => None,
    }
}

/// "https://github.com/acme/web.git", "git@github.com:acme/web.git" and "acme/web" are all acme/web.
fn repository(input: &str) -> Option<String> {
    static SITE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://[^/]+/").expect("the pattern is valid"));
    static SSH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^/@\s]+@[^:/\s]+:").expect("the pattern is valid"));
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+(/[A-Za-z0-9_.-]+)+$").expect("the pattern is valid"));
    let path = SITE.replace(input.trim(), "");
    let path = SSH.replace(&path, "");
    let path = path.trim_matches('/');
    let end = path.len().checked_sub(4).filter(|i| path.get(*i..).is_some_and(|e| e.eq_ignore_ascii_case(".git")));
    let path = &path[..end.unwrap_or(path.len())];
    NAME.is_match(path).then(|| path.to_owned())
}

/// A server's name as typed, without its scheme and path.
fn host(input: &str) -> Result<Option<String>> {
    static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9.-]+(:\d{1,5})?$").expect("the pattern is valid"));
    let host = input.trim().to_lowercase();
    let host = host.strip_prefix("https://").or_else(|| host.strip_prefix("http://")).unwrap_or(&host);
    let host = host.split('/').next().unwrap_or_default();
    match host {
        "" => Ok(None),
        h if h.len() <= 253 && HOST.is_match(h) => Ok(Some(h.to_owned())),
        _ => Err(told("host: Enter the server's address, like git.example.com")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Trust {
    provider: String,
    host: Option<String>,
    repository: String,
    branch: Option<String>,
    environment: Option<String>,
    scopes: Vec<String>,
    project_ids: Option<Vec<String>>,
}

pub async fn trust_ci(call: &Call) -> Done {
    let me = call.member().await?;
    let input: Trust = call.arg(0)?;
    let (label, public) = provider(&input.provider).ok_or_else(|| told("provider: Choose GitHub or GitLab"))?;
    let short = |value: Option<String>, field: &str| Result::Ok(value.map(|v| sized(&v, field, 0, 255, "")).transpose()?.filter(|v| !v.is_empty()));
    let own_host = host(input.host.as_deref().unwrap_or_default())?.filter(|h| h != public);
    let repository = repository(&input.repository).ok_or_else(|| told("repository: Enter the repository as owner/name"))?;
    if input.provider == "github" && repository.split('/').count() != 2 {
        return Err(told("Enter the repository as owner/name"));
    }
    let (branch, environment) = (short(input.branch, "branch")?, short(input.environment, "environment")?);
    let (scopes, project_ids) = limits(call, &me, &input.scopes, input.project_ids).await?;
    let id = new_id();
    sqlx::query(
        "insert into ci_trust (id, organization_id, user_id, provider, host, repository, branch, environment, scopes, project_ids) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(&id)
    .bind(&me.org.id)
    .bind(&me.user.id)
    .bind(&input.provider)
    .bind(own_host)
    .bind(&repository)
    .bind(branch)
    .bind(environment)
    .bind(&scopes)
    .bind(project_ids)
    .execute(call.db())
    .await?;
    call.log(&me, Entry { action: "token.ci-added", message: format!("Allowed {label} of {repository} to sign in ({})", scopes.join(", ")), ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

pub async fn distrust_ci(call: &Call) -> Done {
    let me = call.member().await?;
    let gone: Option<(String, String)> =
        sqlx::query_as("delete from ci_trust where id = $1 and organization_id = $2 and ($3::text is null or user_id = $3) returning provider, repository")
            .bind(call.text(0)?)
            .bind(&me.org.id)
            .bind(managed(&me))
            .fetch_optional(call.db())
            .await?;
    let (id, repository) = gone.ok_or_else(|| told("That CI sign-in was not found."))?;
    let label = provider(&id).map_or(id.as_str(), |p| p.0);
    call.log(&me, Entry { action: "token.ci-removed", message: format!("{label} of {repository} may no longer sign in"), ..Entry::default() }).await;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories_and_hosts() {
        for (from, to) in [
            ("https://github.com/acme/web.git", Some("acme/web")),
            ("git@github.com:acme/web.git", Some("acme/web")),
            (" /acme/web/ ", Some("acme/web")),
            ("group/sub/web", Some("group/sub/web")),
            ("web", None),
            ("acme/we b", None),
            ("", None),
        ] {
            assert_eq!(repository(from).as_deref(), to, "{from}");
        }
        assert_eq!(host("HTTPS://Git.Example.com:8443/x").unwrap().as_deref(), Some("git.example.com:8443"));
        assert!(host(" ").unwrap().is_none() && host("git example").is_err());
    }

    #[test]
    fn a_token_never_does_more_than_its_owner() {
        let grants = |s: &[&str]| normal_grants(&s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(grants(&["deploy", "admin"]), ["admin"]);
        assert_eq!(grants(&["services.deploy", "projects.view", "agent.use", "x"]), ["projects.view", "services.deploy"]);
        let own: Permissions = [Permission::ProjectsView].into();
        assert!(within_role(&["projects.view"], &own, false).is_ok());
        assert!(within_role(&["services.deploy"], &own, false).is_err() && within_role(&["admin"], &own, false).is_err());
    }
}
