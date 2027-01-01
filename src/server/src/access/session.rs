//! Who is signed in to the dashboard. Sessions are made by better-auth; this reads its cookie and table, so a sign-in
//! on either server holds on both.

use std::sync::Arc;

use axum::{
    extract::{FromRequestParts, Request, State},
    http::{HeaderMap, HeaderValue, header, request::Parts},
    middleware::Next,
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, TimeDelta, Utc};
use cookie::{Cookie, SameSite};
use hmac::{Hmac, Mac};
use percent_encoding::percent_decode_str;
use sha2::Sha256;
use sqlx::{FromRow, PgPool};

use crate::{
    Shared,
    access::{
        auth::{is_instance_admin, role_permissions},
        permissions::{self, BUILTIN_ROLES, Permission, Permissions},
    },
    common::{
        error::{Error, Result},
        settings,
    },
};

const LIFETIME: TimeDelta = TimeDelta::days(30);
/// A session in use is extended at most this often.
const EXTEND_AFTER: TimeDelta = TimeDelta::days(1);

tokio::task_local! {
    /// Who the work of this task is done for, when no browser session asks: an API token, or the AI agent.
    pub static ACTING: Member;
}

/// Starts the `session_id` of an API token.
pub const API: &str = "api:";
/// The `session_id` of the AI agent, and that of a call for which the person typed their password.
pub const AGENT: &str = "agent";
pub const AGENT_PROVEN: &str = "agent:proven";

/// The signed-in person in the organization they have open.
#[derive(Debug, Clone)]
pub struct Member {
    pub session_id: String,
    pub user: User,
    pub org: Organization,
    /// owner, admin or member, as better-auth knows it.
    pub role: String,
    /// owner, admin, developer, viewer or a custom role id.
    pub role_id: String,
    pub role_name: String,
    pub permissions: Permissions,
    /// None means every project.
    pub project_ids: Option<Vec<String>>,
    /// Owner or admin of the organization.
    pub is_admin: bool,
    pub is_instance_admin: bool,
    pub is_root: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct User {
    #[sqlx(rename = "user_id")]
    pub id: String,
    pub name: String,
    pub email: String,
    pub image: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Organization {
    pub id: String,
    pub name: String,
    pub logo: Option<String>,
    pub slug: String,
}

impl Member {
    /// Adds servers and SSH keys: the instance's in Root, else the organization's own.
    pub fn can_add_servers(&self) -> bool {
        if self.is_root { self.is_instance_admin } else { self.is_admin }
    }

    pub fn can_access_project(&self, id: &str) -> bool {
        self.project_ids.as_ref().is_none_or(|ids| ids.iter().any(|p| p == id))
    }
    pub fn can(&self, p: Permission) -> bool {
        self.permissions.contains(&p)
    }

    /// Refuses the request without this permission.
    pub fn need(&self, p: Permission) -> Result<()> {
        if self.can(p) {
            return Ok(());
        }
        Err(Error::Missing { message: format!("Your role cannot {}.", p.info().2), missing: vec![p.id()] })
    }

    /// For what covers every project: also refuses members limited to some.
    pub fn need_everywhere(&self, p: Permission) -> Result<()> {
        if self.project_ids.is_some() {
            return Err(Error::Missing { message: format!("Your role cannot {}.", p.info().2), missing: vec![p.id()] });
        }
        self.need(p)
    }
}

impl<S: Sync> FromRequestParts<S> for Member {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        parts.extensions.get::<Arc<Self>>().map(|m| Self::clone(m)).ok_or_else(signed_out)
    }
}

fn signed_out() -> Error {
    Error::unauthorized("Unauthorized")
}

#[derive(FromRow)]
struct SessionRow {
    id: String,
    expires_at: DateTime<Utc>,
    active_organization_id: Option<String>,
    #[sqlx(flatten)]
    user: User,
}

/// The session cookie of a request, as sent and opened.
struct Token {
    name: &'static str,
    raw: String,
    value: String,
    /// "Remember me" was off: the session is not extended.
    short: bool,
}

/// Runs before the dashboard's own routes: needs a session and an organization.
pub async fn require_member(State(app): State<Shared>, mut req: Request, next: Next) -> Result<Response> {
    let token = token_of(req.headers(), &app.auth_secret).ok_or_else(signed_out)?;
    let session = find(&app.db, &token.value).await?.ok_or_else(signed_out)?;
    let extend = !token.short && session.expires_at - LIFETIME + EXTEND_AFTER <= Utc::now();
    let id = session.id.clone();
    req.extensions_mut().insert(Arc::new(member_of(&app.db, session).await?));
    let mut res = next.run(req).await;
    if extend {
        sqlx::query("update session set expires_at = $1, updated_at = now() where id = $2").bind(Utc::now() + LIFETIME).bind(id).execute(&app.db).await?;
        res.headers_mut().append(header::SET_COOKIE, session_cookie(&token)?);
    }
    Ok(res)
}

/// The member of a request, where no route was matched before.
pub async fn member(app: &crate::App, headers: &HeaderMap) -> Result<Member> {
    if let Ok(me) = ACTING.try_with(Clone::clone) {
        return Ok(me);
    }
    let token = token_of(headers, &app.auth_secret).ok_or_else(signed_out)?;
    let session = find(&app.db, &token.value).await?.ok_or_else(signed_out)?;
    member_of(&app.db, session).await
}

/// Who is signed in, whatever their organization.
pub async fn user_id(app: &crate::App, headers: &HeaderMap) -> Result<Option<String>> {
    match token_of(headers, &app.auth_secret) {
        Some(token) => Ok(find(&app.db, &token.value).await?.map(|s| s.user.id)),
        None => Ok(None),
    }
}

/// Whether a request has a cookie that Serve signed. Its session may be over.
pub fn has_cookie(app: &crate::App, headers: &HeaderMap) -> bool {
    token_of(headers, &app.auth_secret).is_some()
}

/// Whether a request carries a valid session, for the sign-in page.
pub async fn signed_in(app: &crate::App, headers: &HeaderMap) -> Result<bool> {
    match token_of(headers, &app.auth_secret) {
        Some(token) => Ok(find(&app.db, &token.value).await?.is_some()),
        None => Ok(false),
    }
}

async fn find(db: &PgPool, token: &str) -> Result<Option<SessionRow>> {
    Ok(sqlx::query_as(
        "select s.id as id, s.expires_at, s.active_organization_id, u.id as user_id, u.name, u.email, u.image
         from session s join \"user\" u on u.id = s.user_id where s.token = $1 and s.expires_at > now()",
    )
    .bind(token)
    .fetch_optional(db)
    .await?)
}

async fn member_of(db: &PgPool, session: SessionRow) -> Result<Member> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        org: Organization,
        role: String,
        role_id: Option<String>,
        project_ids: Option<Vec<String>>,
    }
    // The open organization; when the person is no longer in it, the first they joined.
    let row: Row = sqlx::query_as(
        "select o.id, o.name, o.logo, o.slug, m.role, m.role_id, m.project_ids from member m join organization o on o.id = m.organization_id
         where m.user_id = $1 order by (o.id = $2) desc nulls last, m.created_at limit 1",
    )
    .bind(&session.user.id)
    .bind(&session.active_organization_id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::go("/no-organization"))?;
    if session.active_organization_id.as_deref() != Some(&row.org.id) {
        sqlx::query("update session set active_organization_id = $1 where id = $2").bind(&row.org.id).bind(&session.id).execute(db).await?;
    }
    let role_id = permissions::effective_role_id(&row.role, row.role_id.as_deref());
    let is_admin = matches!(role_id, "owner" | "admin");
    // The role as it counts: a deleted custom role is Viewer.
    let (role_id, role_name) = match BUILTIN_ROLES.iter().find(|r| r.id == role_id) {
        Some(r) => (r.id.to_owned(), r.name.to_owned()),
        None => sqlx::query_as("select id, name from org_role where organization_id = $1 and id = $2 and builtin is null")
            .bind(&row.org.id)
            .bind(role_id)
            .fetch_optional(db)
            .await?
            .unwrap_or_else(|| ("viewer".into(), "Viewer".into())),
    };
    let permissions = role_permissions(db, &row.org.id, permissions::effective_role_id(&row.role, row.role_id.as_deref())).await?;
    Ok(Member {
        session_id: session.id,
        permissions,
        project_ids: row.project_ids.filter(|ids| !is_admin && !ids.is_empty()),
        is_instance_admin: is_instance_admin(db, &session.user.id).await?,
        is_root: settings::root_organization(db).await?.as_deref() == Some(&row.org.id),
        role: row.role,
        role_id,
        role_name,
        is_admin,
        org: row.org,
        user: session.user,
    })
}

/// The cookie is Secure (and named so) exactly when the browser came over HTTPS.
pub fn is_https(headers: &HeaderMap) -> bool {
    let proto = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next());
    proto.is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
}

fn token_of(headers: &HeaderMap, secret: &str) -> Option<Token> {
    let (name, short_name) =
        if is_https(headers) { ("__Secure-better-auth.session_token", "__Secure-better-auth.dont_remember") } else { ("better-auth.session_token", "better-auth.dont_remember") };
    let cookies: Vec<Cookie<'_>> =
        headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| Cookie::split_parse(v).filter_map(std::result::Result::ok)).collect();
    let raw = cookies.iter().find(|c| c.name() == name)?.value().to_owned();
    let value = open(&raw, secret)?;
    Some(Token { name, raw, value, short: cookies.iter().any(|c| c.name() == short_name) })
}

/// Opens `<value>.<base64 HMAC-SHA256 of it>`, percent-encoded. None when the signature is not ours.
pub fn open(raw: &str, secret: &str) -> Option<String> {
    let decoded = percent_decode_str(raw).decode_utf8().ok()?;
    let (value, signature) = decoded.rsplit_once('.')?;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(value.as_bytes());
    // Compares in constant time.
    mac.verify_slice(&STANDARD.decode(signature).ok()?).ok()?;
    Some(value.to_owned())
}

fn session_cookie(token: &Token) -> Result<HeaderValue> {
    let cookie = Cookie::build((token.name, token.raw.as_str()))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(token.name.starts_with("__Secure-"))
        .max_age(cookie::time::Duration::seconds(LIFETIME.num_seconds()));
    HeaderValue::from_str(&cookie.to_string()).map_err(|_| signed_out())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made by better-call's signCookieValue with the secret "test-secret".
    const COOKIE: &str = "abcDEF123.VCLIyb70rbweuP0Dk8rzUr64%2B5FR56lX0%2BaIHFz0Zj0%3D";

    #[test]
    fn opens_only_cookies_signed_with_the_secret() {
        assert_eq!(open(COOKIE, "test-secret").as_deref(), Some("abcDEF123"));
        assert_eq!(open(COOKIE, "other"), None);
        assert_eq!(open(&COOKIE.replace("abc", "abd"), "test-secret"), None);
        assert_eq!(open("abcDEF123", "test-secret"), None);
        assert_eq!(open("abcDEF123.", "test-secret"), None);
    }

    #[test]
    fn reads_the_secure_cookie_only_over_https() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_str(&format!("a=b; __Secure-better-auth.session_token={COOKIE}")).unwrap());
        assert!(token_of(&h, "test-secret").is_none());
        h.insert("x-forwarded-proto", HeaderValue::from_static("https, http"));
        let token = token_of(&h, "test-secret").unwrap();
        let set = session_cookie(&token).unwrap();
        assert_eq!(set.to_str().unwrap(), format!("__Secure-better-auth.session_token={COOKIE}; HttpOnly; SameSite=Lax; Secure; Path=/; Max-Age=2592000"));
    }
}
