//! Sessions, and the short-lived values a sign-in leaves on the way.

use axum::http::header;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::{Ctx, Input, Refused, Reply, Result, cookies, providers};
use crate::{api::iso, common::ids::token};

/// 30 days; one that ends with the browser lives a day.
const LIFETIME: Duration = Duration::days(30);
const SHORT_LIFETIME: Duration = Duration::days(1);
/// A session in use is made longer once a day.
const EXTEND: Duration = Duration::days(1);

#[derive(Debug, Clone, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    pub name: String,
    pub email: String,
    pub email_verified: bool,
    pub image: Option<String>,
    #[serde(serialize_with = "iso")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "iso")]
    pub updated_at: DateTime<Utc>,
    pub two_factor_enabled: bool,
}

const USER: &str = "select id, name, email, email_verified, image, created_at, updated_at, two_factor_enabled from \"user\"";

impl User {
    pub async fn by_id(db: &PgPool, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{USER} where id = $1"))).bind(id).fetch_optional(db).await
    }

    pub async fn by_email(db: &PgPool, email: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{USER} where email = $1"))).bind(email.to_lowercase()).fetch_optional(db).await
    }
}

#[derive(Debug, Clone, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub token: String,
    pub user_id: String,
    #[serde(serialize_with = "iso")]
    pub expires_at: DateTime<Utc>,
    #[serde(serialize_with = "iso")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "iso")]
    pub updated_at: DateTime<Utc>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub active_organization_id: Option<String>,
}

const SESSION: &str = "select id, token, user_id, expires_at, created_at, updated_at, ip_address, user_agent, active_organization_id from session";

pub async fn by_token(db: &PgPool, token: &str) -> sqlx::Result<Option<Session>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{SESSION} where token = $1 and expires_at > now()"))).bind(token).fetch_optional(db).await
}

pub async fn end(db: &PgPool, token: &str) -> sqlx::Result<()> {
    sqlx::query("delete from session where token = $1").bind(token).execute(db).await.map(drop)
}

/// The session of a request, made longer when it is a day old. Its cookies go when it is over.
pub async fn read(ctx: &mut Ctx) -> Result<Option<Session>> {
    let Some(token) = ctx.jar.get(cookies::SESSION) else { return Ok(None) };
    let Some(mut session) = by_token(&ctx.app.db, &token).await? else {
        ctx.jar.sign_out();
        return Ok(None);
    };
    let now = Utc::now();
    if ctx.jar.get(cookies::SHORT).is_none() && session.expires_at - LIFETIME + EXTEND <= now {
        session.expires_at = now + LIFETIME;
        session.updated_at = now;
        sqlx::query("update session set expires_at = $2, updated_at = $3 where id = $1").bind(&session.id).bind(session.expires_at).bind(now).execute(&ctx.app.db).await?;
        ctx.jar.sign(cookies::SESSION, &token, Some(LIFETIME.num_seconds()));
    }
    Ok(Some(session))
}

/// What a new session is for.
#[derive(Default)]
pub struct New<'a> {
    /// Ends with the browser.
    pub short: bool,
    /// It takes the place of this one, with its open organization.
    pub replaces: Option<&'a Session>,
}

/// Signs someone in: a session and its cookie.
pub async fn start(ctx: &mut Ctx, user_id: &str, new: New<'_>) -> Result<Session> {
    let db = &ctx.app.db;
    let organization = match new.replaces.and_then(|s| s.active_organization_id.clone()) {
        Some(id) => Some(id),
        None => sqlx::query_scalar("select organization_id from member where user_id = $1 order by created_at limit 1").bind(user_id).fetch_optional(db).await?,
    };
    let now = Utc::now();
    let agent = ctx.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok());
    let session = Session {
        id: token(32),
        token: token(32),
        user_id: user_id.into(),
        expires_at: now + if new.short { SHORT_LIFETIME } else { LIFETIME },
        created_at: now,
        updated_at: now,
        ip_address: ctx.ip.clone(),
        user_agent: agent.map(|a| a.chars().take(500).collect()),
        active_organization_id: organization,
    };
    sqlx::query(
        "insert into session (id, token, user_id, expires_at, created_at, updated_at, ip_address, user_agent, active_organization_id) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(&session.id)
    .bind(&session.token)
    .bind(&session.user_id)
    .bind(session.expires_at)
    .bind(now)
    .bind(now)
    .bind(&session.ip_address)
    .bind(&session.user_agent)
    .bind(&session.active_organization_id)
    .execute(db)
    .await?;
    if let Some(old) = new.replaces {
        end(db, &old.token).await?;
    }
    ctx.jar.sign(cookies::SESSION, &session.token, (!new.short).then_some(LIFETIME.num_seconds()));
    // Node's copy is of the session before this one.
    ctx.jar.remove(cookies::SESSION_COPY);
    if new.short {
        ctx.jar.sign(cookies::SHORT, "true", None);
    }
    Ok(session)
}

/// A value kept for a while in the database, under a name only this visitor knows.
pub mod kept {
    use super::*;

    pub async fn put(db: &PgPool, name: &str, value: &str, lifetime: Duration) -> sqlx::Result<()> {
        sqlx::query("insert into verification (id, identifier, value, expires_at) values ($1, $2, $3, $4)")
            .bind(token(32))
            .bind(name)
            .bind(value)
            .bind(Utc::now() + lifetime)
            .execute(db)
            .await
            .map(drop)
    }

    pub async fn peek(db: &PgPool, name: &str) -> sqlx::Result<Option<String>> {
        sqlx::query_scalar("select value from verification where identifier = $1 and expires_at > now() order by created_at desc limit 1").bind(name).fetch_optional(db).await
    }

    /// Reads a value and removes it: of two at the same time, one gets it.
    pub async fn take(db: &PgPool, name: &str) -> sqlx::Result<Option<String>> {
        let rows: Vec<(String, bool)> = sqlx::query_as("delete from verification where identifier = $1 returning value, expires_at > now()").bind(name).fetch_all(db).await?;
        Ok(rows.into_iter().find(|(_, valid)| *valid).map(|(value, _)| value))
    }
}

pub async fn current(mut ctx: Ctx) -> Result<Reply> {
    let body = match read(&mut ctx).await? {
        Some(session) => {
            let user = User::by_id(&ctx.app.db, &session.user_id).await?;
            json!({ "session": session, "user": user })
        }
        None => Value::Null,
    };
    Ok(ctx.json(body))
}

pub async fn sign_out(mut ctx: Ctx) -> Result<Reply> {
    let session = match ctx.jar.get(cookies::SESSION) {
        Some(token) => {
            let session = by_token(&ctx.app.db, &token).await?;
            end(&ctx.app.db, &token).await?;
            session
        }
        None => None,
    };
    ctx.jar.sign_out();
    // A company login has its own session: its provider ends it.
    let url = match session {
        Some(s) => providers::sign_out_url(&ctx.app, &s.user_id).await,
        None => None,
    };
    let mut body = json!({ "success": true });
    if let Some(url) = url {
        body["url"] = url.into();
        body["redirect"] = true.into();
    }
    Ok(ctx.json(body))
}

pub async fn list(mut ctx: Ctx) -> Result<Reply> {
    let me = ctx.fresh_session().await?;
    let all: Vec<Session> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SESSION} where user_id = $1 and expires_at > now() order by created_at"))).bind(&me.user_id).fetch_all(&ctx.app.db).await?;
    Ok(ctx.json(json!(all)))
}

#[derive(Deserialize)]
pub struct Named {
    token: String,
}

pub async fn revoke(mut ctx: Ctx, Input(input): Input<Named>) -> Result<Reply> {
    let me = ctx.session().await?;
    sqlx::query("delete from session where token = $1 and user_id = $2").bind(&input.token).bind(&me.user_id).execute(&ctx.app.db).await?;
    Ok(ctx.json(json!({ "status": true })))
}

pub async fn revoke_all(mut ctx: Ctx) -> Result<Reply> {
    let me = ctx.session().await?;
    end_all(&ctx.app.db, &me.user_id).await?;
    Ok(ctx.json(json!({ "status": true })))
}

pub async fn end_all(db: &PgPool, user_id: &str) -> sqlx::Result<()> {
    sqlx::query("delete from session where user_id = $1").bind(user_id).execute(db).await.map(drop)
}

pub async fn revoke_others(mut ctx: Ctx) -> Result<Reply> {
    let me = ctx.session().await?;
    sqlx::query("delete from session where user_id = $1 and id <> $2").bind(&me.user_id).bind(&me.id).execute(&ctx.app.db).await?;
    Ok(ctx.json(json!({ "status": true })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    name: Option<String>,
    #[serde(default, deserialize_with = "given")]
    image: Option<Option<String>>,
}

/// Tells a field that is null (remove the picture) from one that is not there.
fn given<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::deserialize(d).map(Some)
}

pub async fn update_user(mut ctx: Ctx, Input(input): Input<Profile>) -> Result<Reply> {
    let me = ctx.session().await?;
    if input.name.is_none() && input.image.is_none() {
        return Err(Refused::bad("BAD_REQUEST", "No fields to update"));
    }
    sqlx::query("update \"user\" set name = coalesce($2, name), image = case when $3 then $4 else image end, updated_at = now() where id = $1")
        .bind(&me.user_id)
        .bind(&input.name)
        .bind(input.image.is_some())
        .bind(input.image.flatten())
        .execute(&ctx.app.db)
        .await?;
    ctx.jar.remove(cookies::SESSION_COPY);
    Ok(ctx.json(json!({ "status": true })))
}
