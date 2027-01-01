//! Lets an app or the CLI in with an API token.

use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;
use url::Url;

use super::{
    Call, Done, Result,
    organizations::signed_in,
    tokens::{new_token, normal_grants, within_role},
    told, whole,
};
use crate::{
    App,
    access::{
        auth::role_permissions,
        oauth::with_values,
        permissions::{Permissions, effective_role_id},
    },
    common::{
        activity::{self, Entry},
        crypto::sha256_hex,
        ids::new_id,
    },
};

/// What someone may do in one organization.
pub struct Access {
    pub permissions: Permissions,
    pub is_admin: bool,
    /// None means every project.
    pub project_ids: Option<Vec<String>>,
}

/// None: they are no member there.
pub async fn access(app: &App, organization_id: &str, user_id: &str) -> crate::common::error::Result<Option<Access>> {
    let row: Option<(String, Option<String>, Option<Vec<String>>)> = sqlx::query_as("select role, role_id, project_ids from member where organization_id = $1 and user_id = $2")
        .bind(organization_id)
        .bind(user_id)
        .fetch_optional(&app.db)
        .await?;
    let Some((role, role_id, project_ids)) = row else { return Ok(None) };
    let role = effective_role_id(&role, role_id.as_deref());
    let is_admin = matches!(role, "owner" | "admin");
    Ok(Some(Access { permissions: role_permissions(&app.db, organization_id, role).await?, is_admin, project_ids: project_ids.filter(|ids| !is_admin && !ids.is_empty()) }))
}

async fn access_of(call: &Call, organization_id: &str, user_id: &str) -> Result<Access> {
    access(&call.app, organization_id, user_id).await?.ok_or_else(|| told("You are not a member of that organization."))
}

/* Apps that connect to the MCP server */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    client_id: String,
    redirect_uri: String,
    state: Option<String>,
}

impl Request {
    /// The app is registered with this return address: a code never goes anywhere else.
    async fn checked(&self, call: &Call) -> Result<()> {
        let known =
            sqlx::query("select from oauth_client where id = $1 and $2 = any(redirect_uris)").bind(&self.client_id).bind(&self.redirect_uri).fetch_optional(call.db()).await?;
        known.map(drop).ok_or_else(|| told("This app or its return address is not registered. Start connecting again from the app."))
    }

    fn back(&self, values: &[(&str, &str)]) -> Result<Value> {
        let url = Url::parse(&self.redirect_uri).map_err(|_| told("The app's return address is not valid."))?;
        let url = with_values(url, values.iter().copied().chain(self.state.as_deref().filter(|s| !s.is_empty()).map(|s| ("state", s))));
        Ok(json!({ "redirect": url }))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    #[serde(flatten)]
    request: Request,
    code_challenge: String,
    organization_id: String,
    scopes: Vec<String>,
    project_ids: Option<Vec<String>>,
    token_days: Option<i64>,
}

pub async fn approve_app(call: &Call) -> Done {
    let (_, user) = signed_in(call).await?;
    let input: Approval = call.arg(0)?;
    if input.code_challenge.len() != 43 || !input.code_challenge.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(told("codeChallenge: The app sent an invalid PKCE challenge."));
    }
    let days = input.token_days.map(|d| whole(d, "tokenDays", 1, 3650)).transpose()?;
    input.request.checked(call).await?;
    let access = access_of(call, &input.organization_id, &user.id).await?;
    let scopes = normal_grants(&input.scopes);
    if scopes.is_empty() {
        return Err(told("Choose at least one permission."));
    }
    within_role(&scopes, &access.permissions, access.is_admin)?;
    if access.project_ids.is_some() && input.project_ids.is_none() {
        return Err(told("Choose the projects the app may reach."));
    }
    if let Some(ids) = &input.project_ids {
        if ids.is_empty() {
            return Err(told("Choose at least one project."));
        }
        let own: Vec<String> =
            sqlx::query_scalar("select id from project where organization_id = $1 and id = any($2)").bind(&input.organization_id).bind(ids).fetch_all(call.db()).await?;
        if ids.iter().any(|id| !own.contains(id) || access.project_ids.as_ref().is_some_and(|reach| !reach.contains(id))) {
            return Err(told("One of the selected projects was not found."));
        }
    }
    let code = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    sqlx::query("delete from oauth_code where expires_at < now()").execute(call.db()).await?;
    sqlx::query(
        "insert into oauth_code (id, client_id, organization_id, user_id, scopes, project_ids, token_days, redirect_uri, code_challenge, expires_at)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, now() + interval '10 minutes')",
    )
    .bind(sha256_hex(&code))
    .bind(&input.request.client_id)
    .bind(&input.organization_id)
    .bind(&user.id)
    .bind(&scopes)
    .bind(&input.project_ids)
    .bind(days.and_then(|d| i32::try_from(d).ok()))
    .bind(&input.request.redirect_uri)
    .bind(&input.code_challenge)
    .execute(call.db())
    .await?;
    input.request.back(&[("code", &code)])
}

pub async fn deny_app(call: &Call) -> Done {
    signed_in(call).await?;
    let request: Request = call.arg(0)?;
    request.checked(call).await?;
    request.back(&[("error", "access_denied"), ("error_description", "The request was denied.")])
}

/* The CLI's sign-in: it shows a short code, someone approves it here */

#[derive(FromRow)]
struct Waiting {
    id: String,
    client: String,
    status: String,
    expires_at: DateTime<Utc>,
}

/// A code as someone typed or pasted it ("bcdf 2345"), or None when it cannot be one.
pub fn cli_code(input: &str) -> Option<String> {
    let raw: String = input.to_uppercase().chars().filter(char::is_ascii_alphanumeric).collect();
    let good = raw.len() == 8 && raw[..4].bytes().all(|b| b.is_ascii_uppercase()) && raw[4..].bytes().all(|b| b.is_ascii_digit());
    good.then(|| format!("{}-{}", &raw[..4], &raw[4..]))
}

/// The sign-in of a code. Guessing codes from a signed-in account is slowed down.
async fn waiting(call: &Call, user_id: &str, code: &str) -> Result<Option<Waiting>> {
    if call.app.attempts.too_many(format!("cli-code:{user_id}"), 20, Duration::from_secs(60)) {
        return Err(told("Too many attempts. Wait a minute and try again."));
    }
    let Some(code) = cli_code(code) else { return Ok(None) };
    Ok(sqlx::query_as("select id, client, status, expires_at from cli_login where user_code = $1").bind(code).fetch_optional(call.db()).await?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CliApproval {
    code: String,
    organization_id: String,
}

/// Makes a token named after the computer, with what the person's role there allows.
pub async fn approve_cli(call: &Call) -> Done {
    let (_, user) = signed_in(call).await?;
    let input: CliApproval = call.arg(0)?;
    let row = waiting(call, &user.id, &input.code).await?.ok_or_else(|| told("No sign-in has this code. Check the code in your terminal."))?;
    match row.status.as_str() {
        "denied" | "spent" => return Err(told("This sign-in was already answered.")),
        _ if row.expires_at <= Utc::now() => return Err(told("This code has expired. Run serve login again.")),
        "pending" => {}
        _ => return Err(told("This sign-in was already answered.")),
    }
    let access = access_of(call, &input.organization_id, &user.id).await?;
    let own: Vec<String> = if access.is_admin { vec!["admin".into()] } else { access.permissions.iter().map(|p| p.id().to_owned()).collect() };
    let scopes = normal_grants(&own);
    if scopes.is_empty() {
        return Err(told("Your role in that organization allows nothing a token can do."));
    }
    let (token, hash, start) = new_token();
    let name: String = format!("CLI on {}", row.client).chars().take(60).collect();
    let mut tx = call.db().begin().await?;
    let mine = sqlx::query("update cli_login set status = 'approved', user_id = $2, organization_id = $3, token = $4 where id = $1 and status = 'pending'")
        .bind(&row.id)
        .bind(&user.id)
        .bind(&input.organization_id)
        .bind(call.app.cipher.encrypt(&token))
        .execute(&mut *tx)
        .await?;
    if mine.rows_affected() == 0 {
        return Err(told("This sign-in was already answered."));
    }
    // It ends soon unless the CLI collects it, which takes the end away.
    sqlx::query("insert into api_token (id, organization_id, user_id, name, token_hash, prefix, scopes, project_ids, expires_at) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)")
        .bind(new_id())
        .bind(&input.organization_id)
        .bind(&user.id)
        .bind(&name)
        .bind(hash)
        .bind(start)
        .bind(scopes)
        .bind(access.project_ids)
        .bind(row.expires_at + TimeDelta::minutes(5))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let message = format!("Signed in the CLI on {} (API token \"{name}\")", row.client);
    activity::log(call.db(), Entry { user_id: Some(&user.id), organization_id: Some(&input.organization_id), action: "token.created", message, ..Entry::default() }).await;
    Ok(Value::Null)
}

/// Unknown, used, expired and answered codes all get the same answer.
pub async fn deny_cli(call: &Call) -> Done {
    let (_, user) = signed_in(call).await?;
    let row = waiting(call, &user.id, &call.text(0)?).await?.filter(|r| r.status == "pending" && r.expires_at > Utc::now());
    let row = row.ok_or_else(|| told("No sign-in waits for this code. Check the code in your terminal, or run serve login again."))?;
    sqlx::query("update cli_login set status = 'denied', token = null where id = $1 and status = 'pending'").bind(row.id).execute(call.db()).await?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_as_people_type_them() {
        assert_eq!(cli_code(" bcdf 2345\n").as_deref(), Some("BCDF-2345"));
        assert!(["", "BCDF234", "BCDF-23456", "2345-BCDF", "BCDÉ2345"].iter().all(|c| cli_code(c).is_none()));
    }

    #[test]
    fn the_way_back_keeps_the_apps_own_values() {
        let r = |state: Option<&str>| Request { client_id: "c".into(), redirect_uri: "cursor://x/cb?a=1&code=old".into(), state: state.map(str::to_owned) };
        assert_eq!(r(Some("s t")).back(&[("code", "n")]).unwrap()["redirect"], "cursor://x/cb?a=1&code=n&state=s+t");
        assert_eq!(r(None).back(&[("error", "e")]).unwrap()["redirect"], "cursor://x/cb?a=1&code=old&error=e");
    }
}
