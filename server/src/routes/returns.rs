//! Where GitHub, GitLab, Gitea, Bitbucket and Cloudflare send the browser back to after someone agreed there.

use std::collections::HashMap;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

use super::Query;
use crate::{
    App, Shared,
    access::{
        auth::role_permissions,
        permissions::{self, Permission},
        session,
    },
    cloudflare,
    common::{
        activity::{self, Entry},
        error::Result,
        ids::new_id,
        net, settings,
    },
    git::{
        self, Login, OauthApp,
        github::{self, Secret, Setup},
        providers::Access,
        status,
    },
};

type Params = Query<HashMap<String, String>>;

fn get<'a>(q: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    q.get(name).map(String::as_str).filter(|v| !v.is_empty())
}

fn go(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response()
}

/// A page of the dashboard with what happened in its address.
fn back(base: &str, page: &str, name: &str, value: &str) -> Response {
    go(&format!("{}/integrations/{page}?{name}={}", base.trim_end_matches('/'), net::component(value)))
}

/// Whether someone may manage an organization's connections now.
async fn may_manage(app: &App, organization_id: &str, user_id: &str) -> Result<bool> {
    let row: Option<(String, Option<String>)> =
        sqlx::query_as("select role, role_id from member where organization_id = $1 and user_id = $2").bind(organization_id).bind(user_id).fetch_optional(&app.db).await?;
    let Some((role, role_id)) = row else { return Ok(false) };
    let all = role_permissions(&app.db, organization_id, permissions::effective_role_id(&role, role_id.as_deref())).await?;
    Ok(all.contains(&Permission::IntegrationsManage))
}

async fn note(app: &App, user_id: &str, organization_id: &str, action: &str, message: String) {
    activity::log(&app.db, Entry { user_id: Some(user_id), organization_id: Some(organization_id), action, message, ..Entry::default() }).await;
}

/* GitHub Apps */

/// The setup that this browser started, for someone who may still do that. Err: why not.
async fn started(app: &App, headers: &HeaderMap, state: Option<&str>) -> Result<std::result::Result<Setup, &'static str>> {
    let Some(s) = state.and_then(|s| git::signed::<Setup>(app, github::STATE, s)) else { return Ok(Err("This link has expired. Start again from Git providers.")) };
    if session::user_id(app, headers).await?.as_ref() != Some(&s.user_id) {
        return Ok(Err("Sign in with the account that started the GitHub setup."));
    }
    if !may_manage(app, &s.organization_id, &s.user_id).await? {
        return Ok(Err("Your role cannot manage integrations."));
    }
    Ok(Ok(s))
}

/// After GitHub made the app.
pub async fn github_made(State(app): State<Shared>, headers: HeaderMap, Query(q): Params) -> Result<Response> {
    let base = settings::public_base_url(&app.db).await?;
    let no = |why: &str| Ok(back(&base, "git", "error", why));
    let s = match started(&app, &headers, get(&q, "state")).await? {
        Ok(s) => s,
        Err(why) => return no(why),
    };
    let Some(code) = get(&q, "code") else { return no("GitHub did not return an app code.") };
    let made = match github::convert(code).await {
        Ok(made) => made,
        Err(e) => return no(&format!("{e:#}")),
    };
    let text = |k: &str| made[k].as_str().unwrap_or_default().to_owned();
    let (slug, page) = (text("slug"), text("html_url"));
    let account = made["owner"]["login"].as_str().map(str::to_owned);
    // GitHub makes it on the person's own account when they are no owner of the organization.
    if let (Some(wanted), Some(on)) = (&s.owner, &account)
        && !wanted.eq_ignore_ascii_case(on)
    {
        return no(&format!(
            "GitHub created the app on {on}, not {wanted}, because only owners of {wanted} can create apps for it. Delete it in GitHub (Settings → Developer settings → GitHub Apps → {slug} → Advanced), then ask an owner of {wanted} to connect it, or ask to be made an owner."
        ));
    }
    let secret = Secret {
        app_id: made["id"].as_i64().unwrap_or_default(),
        slug: slug.clone(),
        html_url: page.clone(),
        pem: text("pem"),
        webhook_secret: text("webhook_secret"),
        client_id: text("client_id"),
        client_secret: text("client_secret"),
        installation_id: None,
        account: account.clone(),
    };
    let sealed = app.cipher.encrypt(&serde_json::to_string(&secret).map_err(anyhow::Error::from)?);
    sqlx::query("insert into git_credential (id, organization_id, name, provider, secret, public_info) values ($1, $2, $3, 'github-app', $4, $5) on conflict do nothing")
        .bind(&s.credential_id)
        .bind(&s.organization_id)
        .bind(format!("GitHub App · {}", account.as_ref().unwrap_or(&slug)))
        .bind(sealed)
        .bind(&slug)
        .execute(&app.db)
        .await?;
    note(&app, &s.user_id, &s.organization_id, "github.app.created", format!("Created GitHub App {slug}")).await;
    // On to the choice of repositories.
    let next = Setup { owner: None, ..s };
    let state = git::sign(&app, github::STATE, json!(next), 60);
    Ok(go(&format!("{page}/installations/new?state={}", net::component(&state))))
}

/// After the app was installed, or other repositories were chosen.
pub async fn github_installed(State(app): State<Shared>, headers: HeaderMap, Query(q): Params) -> Result<Response> {
    let base = settings::public_base_url(&app.db).await?;
    let no = |why: &str| Ok(back(&base, "git", "error", why));
    let Some(id) = get(&q, "installation_id").and_then(|i| i.parse::<i64>().ok()) else { return no("GitHub did not return an installation.") };
    let signed = get(&q, "state").and_then(|s| git::signed::<Setup>(&app, github::STATE, s)).is_some();
    let logins = if signed {
        let s = match started(&app, &headers, get(&q, "state")).await? {
            Ok(s) => s,
            Err(why) => return no(why),
        };
        Login::of(&app, &s.credential_id, &s.organization_id).await?.into_iter().collect()
    } else {
        // It was changed at GitHub. Nothing ties such a link to this person, and someone else may have sent it: below, only
        // an installation on the app's own account is taken.
        let Ok(me) = session::member(&app, &headers).await else { return no("Sign in to finish the GitHub setup.") };
        if !me.can(Permission::IntegrationsManage) {
            return no("You need permission to manage integrations.");
        }
        let ids: Vec<String> =
            sqlx::query_scalar("select id from git_credential where organization_id = $1 and provider = 'github-app'").bind(&me.org.id).fetch_all(&app.db).await?;
        let mut all = Vec::new();
        for id in ids {
            all.extend(Login::find(&app, &id).await?);
        }
        all
    };
    for login in logins {
        let Ok(mut secret) = Secret::read(&app, &login) else { continue };
        // One of another app says "not found".
        let Ok(found) = secret.installation(id).await else { continue };
        let account = found["account"]["login"].as_str().unwrap_or_default().to_owned();
        if !signed && !secret.takes(&found) {
            return no(&format!("To connect {account}, install the app from Git providers in Serve."));
        }
        secret.installation_id = Some(id);
        secret.account = Some(account.clone());
        secret.save(&app, &login.id).await?;
        sqlx::query("update git_credential set name = $2, public_info = $3 where id = $1")
            .bind(&login.id)
            .bind(format!("GitHub · {account}"))
            .bind(&account)
            .execute(&app.db)
            .await?;
        github::forget_token(&login.id).await;
        status::forget_refusals(&app, &login.id).await?;
        return Ok(back(&base, "git", "connected", &account));
    }
    no("That installation does not belong to a GitHub App connected here.")
}

/* GitLab, Gitea, Forgejo and Bitbucket */

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asked {
    app_id: String,
    organization_id: String,
    user_id: String,
}

pub async fn git(State(app): State<Shared>, Path(provider): Path<String>, headers: HeaderMap, Query(q): Params) -> Result<Response> {
    let base = match git::oauth_base(&app).await? {
        Ok(base) => base,
        Err(_) => settings::public_base_url(&app.db).await?,
    };
    let no = |why: &str| Ok(back(&base, "git", "error", why));
    let Some(s) = get(&q, "state").and_then(|s| git::signed::<Asked>(&app, "git-oauth", s)) else { return no("This link has expired. Start the connection again.") };
    if session::user_id(&app, &headers).await?.as_ref() != Some(&s.user_id) {
        return no("Sign in with the account that started the connection.");
    }
    if !may_manage(&app, &s.organization_id, &s.user_id).await? {
        return no("You need permission to manage integrations.");
    }
    let Some(own) = OauthApp::find(&app, &s.app_id).await?.filter(|a| a.organization_id == s.organization_id && a.provider == provider) else {
        return no("The OAuth app no longer exists.");
    };
    if let Some(why) = get(&q, "error_description").or_else(|| get(&q, "error")) {
        return no(&format!("{}: {why}", own.name));
    }
    let Some(code) = get(&q, "code") else { return no(&format!("{} did not return an authorization code.", own.name)) };
    let signed_in = async {
        let tokens = own.exchange(&app, code, &own.redirect_uri(&base)).await?;
        let access = Access { provider: &own.provider, token: &tokens.access_token, base: own.base_url.as_deref(), is_oauth: true, organization_id: &own.organization_id };
        let login = access.owner(&app).await?;
        anyhow::Ok((login, serde_json::to_string(&tokens)?))
    };
    let (login, tokens) = match signed_in.await {
        Ok(done) => done,
        Err(e) => return no(&format!("Could not connect {}: {e:#}", own.name)),
    };
    let sealed = app.cipher.encrypt(&tokens);
    // One connection for each app: connecting again brings new tokens.
    let old: Option<String> =
        sqlx::query_scalar("update git_credential set secret = $2, public_info = $3, name = $4, base_url = $5, updated_at = now() where oauth_app_id = $1 returning id")
            .bind(&own.id)
            .bind(&sealed)
            .bind(&login)
            .bind(&own.name)
            .bind(&own.base_url)
            .fetch_optional(&app.db)
            .await?;
    match old {
        Some(id) => status::forget_refusals(&app, &id).await?,
        None => {
            sqlx::query("insert into git_credential (id, organization_id, name, provider, secret, public_info, base_url, oauth_app_id) values ($1, $2, $3, $4, $5, $6, $7, $8)")
                .bind(new_id())
                .bind(&s.organization_id)
                .bind(&own.name)
                .bind(&own.provider)
                .bind(&sealed)
                .bind(&login)
                .bind(&own.base_url)
                .bind(&own.id)
                .execute(&app.db)
                .await?;
        }
    }
    note(&app, &s.user_id, &s.organization_id, "git.oauth.connected", format!("Connected {} as {login}", own.name)).await;
    Ok(back(&base, "git", "connected", &login))
}

/* Cloudflare */

pub async fn cloudflare(State(app): State<Shared>, headers: HeaderMap, Query(q): Params) -> Result<Response> {
    let Some(s) = get(&q, "state").and_then(|s| cloudflare::started(&app, s)) else {
        return Ok(back(&settings::public_base_url(&app.db).await?, "cloudflare", "error", "This sign-in has expired. Start it again."));
    };
    // The address that it started from: the browser is signed in there.
    let base = s.origin();
    let no = |why: &str| Ok(back(&base, "cloudflare", "error", why));
    // Only who started it: a link with someone else's code must not connect their account to this organization.
    if session::user_id(&app, &headers).await?.as_ref() != Some(&s.user_id) {
        return no("Sign in with the account that started the connection.");
    }
    if !may_manage(&app, &s.organization_id, &s.user_id).await? {
        return no("You need permission to manage integrations.");
    }
    match get(&q, "error") {
        Some("access_denied") => return no("Cloudflare access was not allowed."),
        Some(e) => return no(&format!("Cloudflare: {}", get(&q, "error_description").unwrap_or(e))),
        None => {}
    }
    let Some(code) = get(&q, "code") else { return no("Cloudflare did not return a sign-in code.") };
    let signed_in = async {
        let tokens = cloudflare::exchange(code, &s.verifier).await?;
        let found = cloudflare::reachable(&cloudflare::client(&tokens.access_token)).await?;
        anyhow::Ok((tokens, found))
    };
    let (tokens, found) = match signed_in.await {
        Ok(done) => done,
        Err(e) => return no(&format!("Could not connect Cloudflare: {e:#}")),
    };
    if found.iter().all(|a| a.zones == 0) {
        return no("The Cloudflare account you picked has no domains. Pick an account with your domains.");
    }
    let (secret, refresh) = (app.cipher.encrypt(&tokens.access_token), tokens.refresh_token.as_ref().map(|t| app.cipher.encrypt(t)));
    if let Some(id) = &s.account_id {
        // A card that connects again: its login gets the new access, and so each card on it works again.
        let row: Option<(String, Option<String>, String)> =
            sqlx::query_as("select name, cf_account_id, credential_id from cloudflare_account where id = $1 and organization_id = $2")
                .bind(id)
                .bind(&s.organization_id)
                .fetch_optional(&app.db)
                .await?;
        let Some((name, number, credential)) = row else { return no("That Cloudflare account was disconnected. Connect it again.") };
        // Its tunnels live in one account of Cloudflare: another one would break them.
        if number.is_some_and(|n| !found.iter().any(|a| a.id == n)) {
            return no(&format!("You allowed a different Cloudflare account. Sign in again and pick the account of {name}."));
        }
        sqlx::query("update cloudflare_credential set auth_type = 'oauth', secret = $2, refresh_token = coalesce($3, refresh_token), token_expires_at = $4, updated_at = now() where id = $1")
            .bind(&credential)
            .bind(secret)
            .bind(refresh)
            .bind(tokens.expires_at())
            .execute(&app.db)
            .await?;
        cloudflare::link(&app, &s.organization_id, &credential, true, &found, None).await?;
        note(&app, &s.user_id, &s.organization_id, "cloudflare.connected", format!("Renewed Cloudflare access for {name}")).await;
        return Ok(back(&base, "cloudflare", "connected", &name));
    }
    let credential = new_id();
    sqlx::query("insert into cloudflare_credential (id, organization_id, auth_type, secret, refresh_token, token_expires_at) values ($1, $2, 'oauth', $3, $4, $5)")
        .bind(&credential)
        .bind(&s.organization_id)
        .bind(secret)
        .bind(refresh)
        .bind(tokens.expires_at())
        .execute(&app.db)
        .await?;
    let linked = cloudflare::link(&app, &s.organization_id, &credential, true, &found, None).await?;
    let names = linked.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
    note(&app, &s.user_id, &s.organization_id, "cloudflare.connected", format!("Connected Cloudflare {names} by signing in")).await;
    Ok(back(&base, "cloudflare", "connected", &names))
}
