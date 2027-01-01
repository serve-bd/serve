//! Signing in through a provider, and linking one to an account.

use std::collections::HashMap;

use axum::{
    Form,
    extract::{Path, Query},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::{
    Ctx, Input, Refused, Reply, Result, cookies,
    password::with_query,
    password_allowed,
    providers::{self, LINK_BY_EMAIL, Outcome, Profile, Provider, Tokens, domain_allowed, list, provider, text},
    sessions::{self, New, Session, User, kept},
    two_factor::{self, FromProvider},
};
use crate::{
    App,
    api::iso,
    common::{activity, ids, settings},
};

/// Ties the way back to the browser that left.
const STATE: &str = "state";
const LIFETIME: chrono::Duration = chrono::Duration::minutes(10);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    provider: String,
    #[serde(rename = "callbackURL")]
    callback_url: Option<String>,
    #[serde(rename = "errorCallbackURL")]
    error_url: Option<String>,
    #[serde(default)]
    disable_redirect: bool,
}

/// What is kept while the person is at the provider.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Away {
    provider: String,
    verifier: String,
    nonce: String,
    /// Where to go then, and where to when it fails.
    callback_url: String,
    error_url: String,
    /// The account that adds the provider.
    link: Option<String>,
}

async fn leave(mut ctx: Ctx, input: Start, link: Option<String>) -> Result<Reply> {
    ctx.check_url(input.callback_url.as_deref(), "INVALID_CALLBACK_URL", "Invalid callbackURL")?;
    ctx.check_url(input.error_url.as_deref(), "INVALID_ERROR_CALLBACK_URL", "Invalid errorCallbackURL")?;
    let missing = || Refused::new(axum::http::StatusCode::NOT_FOUND, "PROVIDER_NOT_FOUND", "Provider not found");
    let to = provider(&ctx.app, &input.provider).await?.ok_or_else(missing)?;
    let (state, verifier, nonce) = (ids::token(32), ids::token(64), ids::token(32));
    let url = to.authorize_url(&state, &verifier, &nonce).await.map_err(|e| {
        tracing::warn!("Sign-in through {} could not start: {e:#}", to.id);
        Refused::new(axum::http::StatusCode::BAD_GATEWAY, "PROVIDER_UNREACHABLE", "The sign-in provider did not answer. Try again, or tell your admin.")
    })?;
    let away = Away {
        provider: to.id.into(),
        verifier,
        nonce,
        callback_url: input.callback_url.unwrap_or_else(|| "/".into()),
        error_url: input.error_url.unwrap_or_else(|| "/login".into()),
        link,
    };
    kept::put(&ctx.app.db, &state, &serde_json::to_string(&away)?, LIFETIME).await?;
    ctx.jar.sign(STATE, &state, Some(LIFETIME.num_seconds()));
    Ok(ctx.json(json!({ "url": url, "redirect": !input.disable_redirect })))
}

pub async fn start(ctx: Ctx, Input(input): Input<Start>) -> Result<Reply> {
    leave(ctx, input, None).await
}

pub async fn link(mut ctx: Ctx, Input(input): Input<Start>) -> Result<Reply> {
    let me = ctx.session().await?;
    leave(ctx, input, Some(me.user_id)).await
}

/// A provider that answers with a form: the browser sends the same as an address, with its cookies.
pub async fn posted_callback(ctx: Ctx, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>, Form(form): Form<HashMap<String, String>>) -> Result<Reply> {
    let values: Vec<(&str, &str)> = form.iter().chain(&query).map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let to = with_query(&ctx, &format!("/api/auth/callback/{}", crate::variables::vars::encoded(&id)), &values);
    Ok(ctx.redirect(to))
}

#[derive(Deserialize)]
pub struct Answer {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Back from the provider.
pub async fn callback(mut ctx: Ctx, Path(id): Path<String>, Query(answer): Query<Answer>) -> Result<Reply> {
    let state = answer.state.unwrap_or_default();
    let ours = ctx.jar.get(STATE);
    ctx.jar.remove(STATE);
    // Only in the browser that left: a link someone else made does not sign this one in.
    let away: Option<Away> =
        if ours.as_deref() == Some(&state) && !state.is_empty() { kept::take(&ctx.app.db, &state).await?.and_then(|v| serde_json::from_str(&v).ok()) } else { None };
    let Some(away) = away.filter(|a| a.provider == id) else {
        let to = with_query(&ctx, "/login", &[("error", "state_mismatch")]);
        return Ok(ctx.redirect(to));
    };
    let found = match (answer.error, answer.code) {
        (Some(error), _) => Err(Failure(error, answer.error_description)),
        (None, None) => Err("no_code".into()),
        (None, Some(code)) => finish(&mut ctx, &away, &code).await?,
    };
    let to = match found {
        Ok(()) => away.callback_url,
        Err(Failure(code, why)) => {
            tracing::warn!("Sign-in through {id} failed: {code}");
            let mut values = vec![("error", code.as_str())];
            values.extend(why.as_deref().map(|w| ("error_description", w)));
            with_query(&ctx, &away.error_url, &values)
        }
    };
    Ok(ctx.redirect(to))
}

/// A code the sign-in page has words for, and what a provider said.
struct Failure(String, Option<String>);

impl From<&str> for Failure {
    fn from(code: &str) -> Self {
        Self(code.into(), None)
    }
}

type Finished = std::result::Result<(), Failure>;

async fn finish(ctx: &mut Ctx, away: &Away, code: &str) -> Result<Finished> {
    let app = ctx.app.clone();
    // Turned off or removed meanwhile.
    let Some(provider) = provider(&app, &away.provider).await? else { return Ok(Err("oauth_provider_not_found".into())) };
    let tokens = match provider.exchange(code, &away.verifier).await {
        Ok(tokens) => tokens,
        Err(e) => {
            tracing::warn!("{}: {e:#}", provider.id);
            return Ok(Err("invalid_code".into()));
        }
    };
    let profile = match provider.who(&tokens, &away.nonce).await {
        Ok(Outcome::In(profile)) => profile,
        Ok(Outcome::Refused(why)) => return Ok(Err(why.into())),
        Err(e) => {
            tracing::warn!("{}: {e:#}", provider.id);
            return Ok(Err("unable_to_get_user_info".into()));
        }
    };
    match &away.link {
        Some(user_id) => link_to(ctx, &provider, &tokens, &profile, user_id).await,
        None => sign_in(ctx, &provider, &tokens, &profile).await,
    }
}

async fn owner(db: &PgPool, provider: &Provider, profile: &Profile) -> sqlx::Result<Option<(String, String)>> {
    sqlx::query_as("select id, user_id from account where provider_id = $1 and account_id = $2").bind(provider.id).bind(&profile.account_id).fetch_optional(db).await
}

async fn save_account(db: &PgPool, id: Option<&str>, provider: &Provider, tokens: &Tokens, profile: &Profile, user_id: &str) -> sqlx::Result<()> {
    let query = match id {
        // A provider that sends no new refresh token means the old one goes on.
        Some(_) => {
            "update account set access_token = coalesce($5, access_token), refresh_token = coalesce($6, refresh_token), id_token = coalesce($7, id_token), access_token_expires_at = $8,
               refresh_token_expires_at = coalesce($9, refresh_token_expires_at), scope = coalesce(nullif($10, ''), scope), updated_at = now()
             where id = $1 and provider_id = $2 and account_id = $3 and user_id = $4"
        }
        None => {
            "insert into account (id, provider_id, account_id, user_id, access_token, refresh_token, id_token, access_token_expires_at, refresh_token_expires_at, scope)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, nullif($10, ''))"
        }
    };
    sqlx::query(query)
        .bind(id.map_or_else(|| ids::token(32), str::to_owned))
        .bind(provider.id)
        .bind(&profile.account_id)
        .bind(user_id)
        .bind(&tokens.access)
        .bind(&tokens.refresh)
        .bind(&tokens.id)
        .bind(tokens.access_expires)
        .bind(tokens.refresh_expires)
        .bind(&tokens.scope)
        .execute(db)
        .await
        .map(drop)
}

/// Adds a provider to the account that asked for it on its Account page.
async fn link_to(ctx: &mut Ctx, provider: &Provider, tokens: &Tokens, profile: &Profile, user_id: &str) -> Result<Finished> {
    let db = ctx.app.db.clone();
    // Still signed in as the same person.
    if sessions::read(ctx).await?.is_none_or(|s| s.user_id != user_id) {
        return Ok(Err("account_not_linked".into()));
    }
    if !profile.email_verified {
        return Ok(Err("unable_to_link_account".into()));
    }
    Ok(match owner(&db, provider, profile).await? {
        Some((_, owner)) if owner != user_id => Err("account_already_linked_to_different_user".into()),
        found => {
            save_account(&db, found.as_ref().map(|(id, _)| id.as_str()), provider, tokens, profile, user_id).await?;
            Ok(())
        }
    })
}

async fn sign_in(ctx: &mut Ctx, provider: &Provider, tokens: &Tokens, profile: &Profile) -> Result<Finished> {
    let db = ctx.app.db.clone();
    if profile.email.is_empty() {
        return Ok(Err("email_not_found".into()));
    }
    let mut is_new = false;
    let user = if let Some((id, user_id)) = owner(&db, provider, profile).await? {
        save_account(&db, Some(&id), provider, tokens, profile, &user_id).await?;
        User::by_id(&db, &user_id).await?
    } else if let Some(user) = User::by_email(&db, &profile.email).await? {
        // Joined by email only when both sides proved it. A company login is set up by an admin and could
        // say any email: it is added from the Account page. An account nobody proved the email of (made
        // from an invite link) is not joined either: whoever held the link chose its password.
        if !profile.email_verified || !user.email_verified || !LINK_BY_EMAIL.contains(&provider.id) {
            return Ok(Err("account_not_linked".into()));
        }
        save_account(&db, None, provider, tokens, profile, &user.id).await?;
        Some(user)
    } else {
        // Members of an allowed GitHub organization may sign up.
        let s = &provider.settings;
        let is_open = s["allowSignUp"] == true || !provider.orgs().is_empty();
        if !is_open || !provider.trusts_emails() {
            return Ok(Err("signup_disabled".into()));
        }
        // An allowed domain counts only for an address the provider checked: a new GitHub account can show
        // any address. What a company login's emails mean is for the admin who set it up.
        if !domain_allowed(&provider.domains(), &profile.email) || (!provider.domains().is_empty() && provider.id != "oidc" && !profile.email_verified) {
            return Ok(Err("unable_to_create_user".into()));
        }
        is_new = true;
        let id = ids::token(32);
        let name = if profile.name.is_empty() { &profile.email } else { &profile.name };
        let mut tx = db.begin().await?;
        sqlx::query("insert into \"user\" (id, name, email, email_verified, image) values ($1, $2, $3, $4, $5)")
            .bind(&id)
            .bind(name)
            .bind(profile.email.to_lowercase())
            .bind(profile.email_verified)
            .bind(&profile.image)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        save_account(&db, None, provider, tokens, profile, &id).await?;
        User::by_id(&db, &id).await?
    };
    let Some(mut user) = user else { return Ok(Err("unable_to_create_user".into())) };
    if profile.email_verified && !user.email_verified && user.email == profile.email.to_lowercase() {
        sqlx::query("update \"user\" set email_verified = true, updated_at = now() where id = $1").bind(&user.id).execute(&db).await?;
        user.email_verified = true;
    }
    if user.two_factor_enabled && !two_factor::is_trusted(ctx, &user.id).await? {
        let found = FromProvider { user_id: user.id.clone(), provider_id: provider.id.into(), github_orgs: profile.github_orgs.clone() };
        two_factor::ask(ctx, &user.id, Some(&found)).await?;
        return Ok(Err(Failure("two_factor_required".into(), Some("Enter the code from your authenticator app.".into()))));
    }
    // With rules for GitHub organizations, membership there decides: on every sign-in, not only the first.
    if is_new || !provider.orgs().is_empty() {
        join(&ctx.app, &provider.settings, provider.id, &user.id, &profile.github_orgs).await?;
    }
    // Confirming it is you on the Account page: the new session takes the old one's place.
    let before: Option<Session> = match ctx.jar.get(cookies::SESSION) {
        Some(token) => sessions::by_token(&db, &token).await?.filter(|s| s.user_id == user.id),
        None => None,
    };
    sessions::start(ctx, &user.id, New { replaces: before.as_ref(), ..New::default() }).await?;
    Ok(Ok(()))
}

/// The same for a sign-in that first needed a code.
pub async fn join_after_code(app: &App, user_id: &str, found: &FromProvider) -> Result<()> {
    let settings = settings::get(&app.db, "signIn").await?.unwrap_or_default()["providers"][&found.provider_id].clone();
    if found.user_id == user_id && !list(&settings["allowedOrgs"]).is_empty() {
        join(app, &settings, &found.provider_id, user_id, &found.github_orgs).await?;
    }
    Ok(())
}

/// Adds someone to the organizations a sign-in gives them: one per matching GitHub organization, or the
/// provider's own.
async fn join(app: &App, p: &Value, provider_id: &str, user_id: &str, github_orgs: &[String]) -> Result<()> {
    let default = (text(p, "defaultOrganizationId"), text(p, "defaultRole"), p["defaultRoleId"].as_str());
    let rules: Vec<(&str, &str, Option<&str>, String)> = if provider_id == "github" && !list(&p["allowedOrgs"]).is_empty() {
        let why = |org: &str| format!("as a member of the {org} GitHub organization");
        match p["githubOrgs"].as_array().filter(|r| !r.is_empty()) {
            Some(rules) => rules
                .iter()
                .filter(|r| github_orgs.iter().any(|o| o == text(r, "org")))
                .map(|r| (text(r, "organizationId"), text(r, "role"), r["roleId"].as_str(), why(text(r, "org"))))
                .collect(),
            None => github_orgs.iter().map(|org| (default.0, default.1, default.2, why(org))).collect(),
        }
    } else {
        vec![(default.0, default.1, default.2, "through sign-in".into())]
    };
    for (organization_id, role, role_id, why) in rules {
        let role = if role == "admin" { "admin" } else { "member" };
        let joined: Option<String> = sqlx::query_scalar(
            "with new as (insert into member (id, organization_id, user_id, role, role_id) select $1, id, $3, $4, $5 from organization where id = $2 on conflict do nothing returning organization_id)
             select o.name from organization o join new on new.organization_id = o.id",
        )
        .bind(ids::new_id())
        .bind(organization_id)
        .bind(user_id)
        .bind(role)
        .bind(role_id.filter(|_| role == "member"))
        .fetch_optional(&app.db)
        .await?;
        if let Some(name) = joined {
            let entry = activity::Entry {
                user_id: Some(user_id),
                organization_id: Some(organization_id),
                action: "member.joined",
                message: format!("Joined {name} {why}"),
                ..activity::Entry::default()
            };
            activity::log(&app.db, entry).await;
        }
    }
    Ok(())
}

pub async fn accounts(mut ctx: Ctx) -> Result<Reply> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Account {
        id: String,
        account_id: String,
        provider_id: String,
        user_id: String,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        #[serde(serialize_with = "iso")]
        updated_at: DateTime<Utc>,
        scopes: Vec<String>,
    }
    let me = ctx.session().await?;
    let all: Vec<Account> = sqlx::query_as(
        "select id, account_id, provider_id, user_id, created_at, updated_at, array_remove(string_to_array(coalesce(scope, ''), ','), '') as scopes from account where user_id = $1 order by created_at",
    )
    .bind(&me.user_id)
    .fetch_all(&ctx.app.db)
    .await?;
    Ok(ctx.json(json!(all)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unlink {
    account_id: String,
}

pub async fn unlink(mut ctx: Ctx, Input(input): Input<Unlink>) -> Result<Reply> {
    let me = ctx.fresh_session().await?;
    let db = ctx.app.db.clone();
    let rows: Vec<(String, String)> = sqlx::query_as("select id, provider_id from account where user_id = $1").bind(&me.user_id).fetch_all(&db).await?;
    if !rows.iter().any(|(id, _)| *id == input.account_id) {
        return Err(Refused::bad("ACCOUNT_NOT_FOUND", "Account not found"));
    }
    if rows.len() == 1 {
        return Err(Refused::bad("FAILED_TO_UNLINK_LAST_ACCOUNT", "You can't unlink your last account"));
    }
    // Without password sign-in, at least one provider that is still on stays.
    if !password_allowed(&ctx.app).await? {
        let saved = settings::get(&db, "signIn").await?.unwrap_or_default();
        let stays = rows.iter().any(|(id, provider)| *id != input.account_id && providers::is_active(provider, &saved["providers"][provider]));
        if !stays {
            return Err(Refused::bad("LAST_WAY_IN", "Password sign-in is off, so this is your last way in. Link another provider first."));
        }
    }
    sqlx::query("delete from account where id = $1 and user_id = $2").bind(&input.account_id).bind(&me.user_id).execute(&db).await?;
    Ok(ctx.json(json!({ "status": true })))
}
