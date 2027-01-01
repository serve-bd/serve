//! Pages around the sign-in, that the web app reads from /api/app: the first account, invitations, the login wall's own
//! sign-in, and letting the CLI or an app in.

use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use super::{Session, User, context};
use crate::{
    App, Shared,
    access::{
        auth::is_instance_admin,
        gate::{Target, safe_path},
        oauth,
        permissions::{Permission, effective_role_id},
    },
    actions::connect::{access, cli_code},
    api::{iso_text, org::organization_roles},
    common::{
        error::{Answer, Error, Result},
        net, settings,
    },
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/app/public/setup", get(setup))
        .route("/api/app/public/invite/{id}", get(invite))
        .route("/api/app/public/forgot-password", get(forgot_password))
        .route("/api/app/public/gate", get(gate))
        .route("/api/app/page/cli-login", get(cli_login))
        .route("/api/app/page/oauth-authorize", get(authorize))
        .route("/api/app/page/no-organization", get(no_organization))
}

async fn signed_in(app: &Shared, headers: &HeaderMap) -> Result<Option<(Session, User)>> {
    context(app.clone(), headers.clone()).await?.signed_in().await.map_err(|e| Error::Internal(anyhow::anyhow!("{}", e.message())))
}

/// The sign-in page, and back to this one after it.
fn sign_in_first(back: &str) -> Error {
    Error::go(format!("/login?next={}", net::component(back)))
}

async fn setup(State(app): State<Shared>) -> Answer {
    let used: bool = sqlx::query_scalar("select exists (select 1 from \"user\")").fetch_one(&app.db).await?;
    if used { Err(Error::go("/login")) } else { Ok(Json(json!({ "view": {} }))) }
}

async fn forgot_password(State(app): State<Shared>, headers: HeaderMap) -> Answer {
    if signed_in(&app, &headers).await?.is_some() {
        return Err(Error::go("/"));
    }
    Ok(Json(json!({ "view": { "emailEnabled": settings::email_configured(&app.db).await? } })))
}

async fn invite(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<String>) -> Answer {
    let row: Option<(String, Option<String>, Option<String>, String, String, String, bool)> = sqlx::query_as(
        "select i.email, i.role, i.role_id, o.id, o.name, u.name, exists (select 1 from \"user\" x where x.email = lower(i.email))
         from invitation i join organization o on o.id = i.organization_id join \"user\" u on u.id = i.inviter_id
         where i.id = $1 and i.status = 'pending' and i.expires_at > now()",
    )
    .bind(&id)
    .fetch_optional(&app.db)
    .await?;
    let Some((email, role, role_id, org_id, organization, inviter, has_account)) = row else {
        return Ok(Json(json!({ "view": { "invite": null, "signedInAs": null, "hasAccount": false } })));
    };
    // The stored role is only owner, admin or member: the others are in the role's id.
    let role = role.unwrap_or_else(|| "member".into());
    let role_id = effective_role_id(&role, role_id.as_deref());
    let name = organization_roles(&app.db, &org_id).await?.into_iter().find(|r| r.id == role_id).map_or(role.clone(), |r| r.name);
    Ok(Json(json!({ "view": {
        "invite": { "id": id, "email": email, "organization": organization, "inviter": inviter, "role": name },
        "signedInAs": signed_in(&app, &headers).await?.map(|(_, u)| u.email),
        "hasAccount": has_account,
    } })))
}

#[derive(Deserialize)]
struct Wall {
    #[serde(default)]
    s: String,
    #[serde(default)]
    h: String,
    #[serde(default)]
    p: String,
}

/// The login wall's sign-in step. A member who may reach the app goes straight back to it; guests sign in with the email
/// and password that the app lists. Guests have no account here, so the team's sign-in is a link from this page.
async fn gate(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<Wall>) -> Answer {
    let show = |gate: Value| Ok(Json(json!({ "view": { "gate": gate } })));
    let target = if q.s.is_empty() || q.h.is_empty() { None } else { Target::find(&app, &q.s, &q.h).await? };
    let Some(target) = target else { return show(json!({ "step": "invalid" })) };
    let who = signed_in(&app, &headers).await?;
    if let Some((session, user)) = &who
        && let Some(back) = target.member_ticket(&app, &q.s, &q.h, &safe_path(&q.p), &user.id, &session.id).await?
    {
        return Err(Error::go(back));
    }
    let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("s", &q.s).append_pair("h", &q.h).append_pair("p", &q.p).finish();
    let login = format!("/login?next={}", net::component(&format!("/gate?{query}")));
    if target.has_guests() {
        let team = (target.team && who.is_none()).then_some(login);
        return show(json!({ "step": "guest", "name": target.name, "s": q.s, "h": q.h, "p": q.p, "teamHref": team }));
    }
    let Some((_, user)) = who else { return Err(Error::go(login)) };
    show(json!({ "step": "refused", "name": target.name, "email": user.email }))
}

async fn no_organization(State(app): State<Shared>, headers: HeaderMap) -> Answer {
    let (_, user) = signed_in(&app, &headers).await?.ok_or(Error::go("/login"))?;
    let has_one: bool = sqlx::query_scalar("select exists (select 1 from member where user_id = $1)").bind(&user.id).fetch_one(&app.db).await?;
    if has_one {
        return Err(Error::go("/"));
    }
    let can_create = settings::is_on(&app.db, "allowOrganizationCreation").await? || is_instance_admin(&app.db, &user.id).await?;
    Ok(Json(json!({ "view": { "canCreate": can_create } })))
}

/* Letting the CLI and apps in */

async fn organizations_of(app: &App, user_id: &str) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as("select o.id, o.name from member m join organization o on o.id = m.organization_id where m.user_id = $1 order by o.name")
        .bind(user_id)
        .fetch_all(&app.db)
        .await?)
}

/// The organization that is open, else the first.
fn first(all: &[Value], open: Option<&str>) -> Value {
    all.iter().find(|o| o["id"].as_str() == open && open.is_some()).or(all.first()).map_or(Value::Null, |o| o["id"].clone())
}

async fn api_is_on(app: &App) -> Result<bool> {
    Ok(settings::api(&app.db).await?.enabled)
}

#[derive(Deserialize)]
struct Shown {
    code: Option<String>,
}

async fn cli_login(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<Shown>) -> Answer {
    let show = |login: Value| Ok(Json(json!({ "view": { "login": login } })));
    let code = q.code.as_deref().and_then(cli_code);
    let Some((session, user)) = signed_in(&app, &headers).await? else {
        return Err(sign_in_first(&format!("/cli/login{}", code.map(|c| format!("?code={c}")).unwrap_or_default())));
    };
    // No code, or one that cannot be a code: a form to type it.
    let Some(code) = code else { return show(json!({ "step": "code", "wrong": q.code.is_some_and(|c| !c.is_empty()) })) };
    // Guessing codes is slowed down: the same limit as approving.
    if app.attempts.too_many(format!("cli-code:{}", user.id), 20, Duration::from_secs(60)) {
        return show(json!({ "step": "limited" }));
    }
    let row: Option<(String, Option<String>, DateTime<Utc>, String, DateTime<Utc>)> =
        sqlx::query_as("select client, ip, created_at, status, expires_at from cli_login where user_code = $1").bind(&code).fetch_optional(&app.db).await?;
    let (client, ip, at) = match row {
        None => return show(json!({ "step": "invalid" })),
        Some((_, _, _, status, _)) if status == "denied" => return show(json!({ "step": "answered" })),
        Some((_, _, _, status, until)) if status == "spent" || until <= Utc::now() => return show(json!({ "step": "invalid" })),
        Some((client, ip, at, status, _)) if status == "pending" => (client, ip, at),
        Some(_) => return show(json!({ "step": "answered" })),
    };
    let mut organizations = Vec::new();
    for (id, name) in organizations_of(&app, &user.id).await? {
        let can = access(&app, &id, &user.id).await?.is_some_and(|a| a.permissions.contains(&Permission::ServicesDeploy));
        organizations.push(json!({ "id": id, "name": name, "canDeploy": can }));
    }
    show(json!({
        "step": "ask", "client": client, "ip": ip, "createdAt": iso_text(at), "email": user.email, "code": code,
        "defaultOrganization": first(&organizations, session.active_organization_id.as_deref()), "organizations": organizations, "apiEnabled": api_is_on(&app).await?,
    }))
}

#[derive(Deserialize)]
struct Wanted {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
}

/// A person lets an app (an AI tool) use Serve through the MCP server.
async fn authorize(State(app): State<Shared>, headers: HeaderMap, uri: axum::http::Uri, Query(q): Query<Wanted>) -> Answer {
    let problem = |title: &str, description: &str| Ok(Json(json!({ "approval": null, "problem": { "title": title, "description": description } })));
    let Some((session, user)) = signed_in(&app, &headers).await? else {
        return Err(sign_in_first(&format!("/oauth/authorize?{}", uri.query().unwrap_or_default())));
    };
    let known: Option<(String, Vec<String>)> = sqlx::query_as("select name, redirect_uris from oauth_client where id = $1").bind(&q.client_id).fetch_optional(&app.db).await?;
    let Some((name, uris)) = known else {
        return problem("Unknown app", "This app is not registered with Serve, or it was removed. Start connecting again from the app.");
    };
    // Without a valid return address the answer cannot go back: it is shown here, and never sent anywhere.
    let back = match &uris[..] {
        [only] if q.redirect_uri.is_empty() => only.clone(),
        _ => q.redirect_uri.clone(),
    };
    let url = Url::parse(&back).ok().filter(|_| uris.contains(&back) && oauth::is_redirect(&back));
    let Some(url) = url else {
        return problem("Wrong return address", "The app asked to be sent back to an address it did not register. Start connecting again from the app.");
    };
    let state = Some(q.state).filter(|s| !s.is_empty());
    let refuse = |error: &str, why: Option<&str>| {
        let values = [("error", Some(error)), ("error_description", why), ("state", state.as_deref())];
        Error::go(oauth::with_values(url.clone(), values.into_iter().filter_map(|(k, v)| Some((k, v?)))))
    };
    if q.response_type != "code" {
        return Err(refuse("unsupported_response_type", None));
    }
    let good = q.code_challenge.len() == 43 && q.code_challenge.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if q.code_challenge_method != "S256" || !good {
        return Err(refuse("invalid_request", Some("PKCE with S256 is required.")));
    }
    let mut organizations = Vec::new();
    for (id, name) in organizations_of(&app, &user.id).await? {
        let a = access(&app, &id, &user.id).await?;
        let only = a.as_ref().and_then(|a| a.project_ids.clone());
        let projects: Vec<(String, String)> = sqlx::query_as("select id, name from project where organization_id = $1 and ($2::text[] is null or id = any($2)) order by name")
            .bind(&id)
            .bind(&only)
            .fetch_all(&app.db)
            .await?;
        let mut allowed: Vec<&str> = a.iter().flat_map(|a| &a.permissions).filter(|p| **p != Permission::AgentUse).map(|p| p.id()).collect();
        if a.is_some_and(|a| a.is_admin) {
            allowed.push("admin");
        }
        let projects: Vec<Value> = projects.into_iter().map(|(id, name)| json!({ "id": id, "name": name })).collect();
        organizations.push(json!({ "id": id, "name": name, "allowed": allowed, "limitedToProjects": only.is_some(), "projects": projects }));
    }
    // Where the answer goes, without its query: shown, so an app that only looks like another stands out.
    let host = url.host_str().map_or_else(|| format!("{}://", url.scheme()), |h| url.port().map_or_else(|| h.to_owned(), |p| format!("{h}:{p}")));
    let path = if url.path() == "/" { "" } else { url.path() };
    Ok(Json(json!({ "problem": null, "approval": {
        "appName": name, "email": user.email, "returnTo": format!("{host}{path}"),
        "request": { "clientId": q.client_id, "redirectUri": back, "state": state, "codeChallenge": q.code_challenge },
        "defaultOrganization": first(&organizations, session.active_organization_id.as_deref()), "organizations": organizations, "apiEnabled": api_is_on(&app).await?,
    } })))
}
