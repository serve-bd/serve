//! Signing in: /api/auth. The addresses, answers, cookies and rows are better-auth's (which Serve used
//! before), so sessions, authenticator apps and passkeys made then keep working.

mod cookies;
mod passkey;
mod password;
mod providers;
mod screens;
mod sessions;
mod sso;
mod two_factor;

use std::{collections::BTreeSet, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{FromRequest, FromRequestParts, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use url::Url;

use self::cookies::Jar;
pub use self::screens::routes as screens;
pub use self::{
    password::{confirm as confirm_password, hash as hash_password},
    providers::{ALL as PROVIDERS, is_single_tenant},
    sessions::{Session, User, kept},
};
use crate::{
    App, Shared,
    access::{session::is_https, visitor},
    common::settings,
    gateway::is_own_page,
};

pub fn routes(app: Shared) -> Router<Shared> {
    Router::new()
        .route("/sign-in/email", post(password::sign_in))
        .route("/sign-out", post(sessions::sign_out))
        .route("/get-session", get(sessions::current))
        .route("/list-sessions", get(sessions::list))
        .route("/revoke-session", post(sessions::revoke))
        .route("/revoke-sessions", post(sessions::revoke_all))
        .route("/revoke-other-sessions", post(sessions::revoke_others))
        .route("/request-password-reset", post(password::request_reset))
        .route("/reset-password/{token}", get(password::open_reset))
        .route("/reset-password", post(password::reset))
        .route("/change-password", post(password::change))
        .route("/update-user", post(sessions::update_user))
        .route("/list-accounts", get(sso::accounts))
        .route("/unlink-account", post(sso::unlink))
        .route("/link-social", post(sso::link))
        .route("/sign-in/social", post(sso::start))
        .route("/callback/{provider}", get(sso::callback).post(sso::posted_callback))
        .route("/two-factor/enable", post(two_factor::enable))
        .route("/two-factor/disable", post(two_factor::disable))
        .route("/two-factor/verify-totp", post(two_factor::verify_code))
        .route("/two-factor/verify-backup-code", post(two_factor::verify_backup_code))
        .route("/two-factor/generate-backup-codes", post(two_factor::new_backup_codes))
        .route("/passkey/generate-register-options", get(passkey::register_options))
        .route("/passkey/verify-registration", post(passkey::register))
        .route("/passkey/generate-authenticate-options", get(passkey::sign_in_options))
        .route("/passkey/verify-authentication", post(passkey::sign_in))
        .route("/passkey/list-user-passkeys", get(passkey::list))
        .route("/passkey/update-passkey", post(passkey::rename))
        .route("/passkey/delete-passkey", post(passkey::delete))
        .route("/ok", get(async || Json(json!({ "ok": true }))))
        .fallback(async || Refused::new(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found"))
        .layer(middleware::from_fn_with_state(app, guard))
}

/// Why a request is refused: its code is for programs, its message for people.
#[derive(Debug)]
pub struct Refused {
    status: StatusCode,
    code: &'static str,
    message: String,
    /// Cookies that go anyway, like a pending sign-in that is over.
    jar: Option<Box<Jar>>,
}

pub type Result<T> = std::result::Result<T, Refused>;

impl Refused {
    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into(), jar: None }
    }

    fn bad(code: &'static str, message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    fn unauthorized(code: &'static str, message: &'static str) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, code, message)
    }

    fn forbidden(code: &'static str, message: &'static str) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, message)
    }

    fn too_many(message: &'static str) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, "TOO_MANY_REQUESTS", message)
    }

    fn with(mut self, jar: Jar) -> Self {
        self.jar = Some(Box::new(jar));
        self
    }
}

/// Anything unexpected is written to the log and says nothing to the visitor.
impl<E: Into<anyhow::Error>> From<E> for Refused {
    fn from(error: E) -> Self {
        tracing::error!("Sign-in failed: {:#}", error.into());
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_SERVER_ERROR", "Something went wrong. Try again.")
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let mut res = (self.status, Json(json!({ "code": self.code, "message": self.message }))).into_response();
        if let Some(jar) = self.jar {
            jar.write(res.headers_mut());
        }
        res
    }
}

/// An answer with the cookies it sets.
pub struct Reply {
    body: Body,
    jar: Jar,
}

enum Body {
    Json(Value),
    Redirect(String),
}

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        let mut res = match self.body {
            Body::Json(value) => Json(value).into_response(),
            Body::Redirect(to) => match HeaderValue::from_str(&to) {
                Ok(to) => (StatusCode::FOUND, [(header::LOCATION, to)]).into_response(),
                Err(_) => (StatusCode::FOUND, [(header::LOCATION, HeaderValue::from_static("/"))]).into_response(),
            },
        };
        self.jar.write(res.headers_mut());
        res
    }
}

/// The addresses the dashboard answers on: the install address, the dashboard's domain and this server's
/// public IP. Only these count as its own: emails link to one of them, and a sign-in or a password reset
/// only goes on to them. A request's own Host or Origin is never taken on trust.
#[derive(Debug, Clone)]
pub struct Addresses {
    pub hosts: BTreeSet<String>,
    pub origins: BTreeSet<String>,
    /// The install address.
    app: Url,
}

impl Addresses {
    pub async fn load(app: &App) -> crate::common::error::Result<Self> {
        let own = std::env::var("BETTER_AUTH_URL").ok().and_then(|u| Url::parse(&u).ok()).unwrap_or_else(|| Url::parse("http://localhost:3000").expect("a valid address"));
        let port = own.port().map(|p| format!(":{p}")).unwrap_or_default();
        let host = |name: &str| format!("{name}{port}");
        let mut hosts = BTreeSet::from([host(own.host_str().unwrap_or("localhost"))]);
        let mut origins = BTreeSet::from([own.origin().ascii_serialization()]);
        if let Some(domain) = settings::get(&app.db, "dashboardDomain").await?.as_ref().and_then(Value::as_str).filter(|d| !d.is_empty()) {
            hosts.insert(domain.into());
            origins.extend([format!("https://{domain}"), format!("http://{domain}")]);
        }
        let ip: Option<Option<String>> = sqlx::query_scalar("select public_ip from server where is_local").fetch_optional(&app.db).await?;
        if let Some(ip) = ip.flatten().filter(|ip| !ip.is_empty()) {
            hosts.insert(host(&ip));
            origins.insert(format!("{}://{}", own.scheme(), host(&ip)));
        }
        Ok(Self { hosts, origins, app: own })
    }

    /// The address a request came to: one of the dashboard's own, else the install address.
    fn host_of(&self, headers: &HeaderMap) -> Option<String> {
        let text = |name: HeaderName| headers.get(name).and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next()).map(|v| v.trim().to_owned());
        let host = text(HeaderName::from_static("x-forwarded-host")).or_else(|| text(header::HOST))?;
        self.hosts.contains(&host).then_some(host)
    }

    /// The start of links made for this request.
    fn base(&self, headers: &HeaderMap) -> String {
        match self.host_of(headers) {
            Some(host) => format!("{}://{host}", if is_https(headers) { "https" } else { "http" }),
            None => self.app.origin().ascii_serialization(),
        }
    }

    /// The name passkeys of this request belong to: they only work there.
    fn name(&self, headers: &HeaderMap) -> String {
        let host = self.host_of(headers).unwrap_or_else(|| self.app.host_str().unwrap_or("localhost").to_owned());
        let name = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => &host,
        };
        name.trim_matches(['[', ']']).to_owned()
    }

    /// Whether a sign-in may go on to an address: a path here, or one of the dashboard's own.
    fn allows(&self, url: &str) -> bool {
        if let Some(rest) = url.strip_prefix('/') {
            // "//host", "/\host" and their encoded forms leave this site.
            let first = rest.get(..3).unwrap_or(rest).to_lowercase();
            let leaves = rest.starts_with(['/', '\\']) || matches!(first.as_str(), "%2f" | "%5c");
            return !leaves && !rest.contains(['\\', '\r', '\n', '\t']);
        }
        Url::parse(url).is_ok_and(|u| self.origins.contains(&u.origin().ascii_serialization()))
    }
}

/// A request to one of these routes: who asks, from where, and the cookies it sends.
pub struct Ctx {
    pub app: Shared,
    pub headers: HeaderMap,
    pub jar: Jar,
    pub addresses: Addresses,
    /// The visitor's address, for limits and the list of devices.
    pub ip: Option<String>,
}

impl FromRequestParts<Shared> for Ctx {
    type Rejection = Refused;
    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self> {
        let ip = visitor::address(app, &parts.headers).await.map(|ip| ip.to_string());
        Ok(Self::new(app.clone(), parts.headers.clone(), ip).await?)
    }
}

impl Ctx {
    pub async fn new(app: Shared, headers: HeaderMap, ip: Option<String>) -> crate::common::error::Result<Self> {
        let addresses = Addresses::load(&app).await?;
        let jar = Jar::new(&headers, &app.auth_secret);
        Ok(Self { app, headers, jar, addresses, ip })
    }

    fn json(self, body: Value) -> Reply {
        Reply { body: Body::Json(body), jar: self.jar }
    }

    fn redirect(self, to: impl Into<String>) -> Reply {
        Reply { body: Body::Redirect(to.into()), jar: self.jar }
    }

    fn who(&self) -> &str {
        self.ip.as_deref().unwrap_or("unknown")
    }

    /// Who is signed in, if anyone.
    pub async fn signed_in(&mut self) -> Result<Option<(Session, User)>> {
        let Some(session) = sessions::read(self).await? else { return Ok(None) };
        let user = User::by_id(&self.app.db, &session.user_id).await?;
        Ok(user.map(|user| (session, user)))
    }

    /// The signed-in person; refused without a session.
    async fn session(&mut self) -> Result<Session> {
        sessions::read(self).await?.ok_or_else(|| Refused::unauthorized("UNAUTHORIZED", "Unauthorized"))
    }

    /// The same, signed in less than a day ago: for changes to how this account signs in.
    async fn fresh_session(&mut self) -> Result<Session> {
        let session = self.session().await?;
        if chrono::Utc::now() - session.created_at >= chrono::Duration::days(1) {
            return Err(Refused::forbidden("SESSION_NOT_FRESH", "Session is not fresh"));
        }
        Ok(session)
    }

    fn check_url(&self, url: Option<&str>, code: &'static str, message: &'static str) -> Result<()> {
        match url {
            Some(url) if !self.addresses.allows(url) => Err(Refused::forbidden(code, message)),
            _ => Ok(()),
        }
    }
}

/// The same for an action that signs someone in or needs to know who does.
pub async fn context(app: Shared, headers: HeaderMap) -> crate::common::error::Result<Ctx> {
    let ip = visitor::address(&app, &headers).await.map(|ip| ip.to_string());
    Ctx::new(app, headers, ip).await
}

pub async fn start_session(ctx: &mut Ctx, user_id: &str) -> Result<()> {
    sessions::start(ctx, user_id, sessions::New::default()).await.map(drop)
}

/// The providers that are on: their id and how people know them.
pub fn active_providers(sign_in: &Value) -> Vec<Value> {
    providers::ALL
        .into_iter()
        .filter(|id| providers::is_active(id, &sign_in["providers"][*id]))
        .map(|id| json!({ "id": id, "label": providers::label(id, &sign_in["providers"][id]) }))
        .collect()
}

/// Email and password may be turned off in Settings → Sign-in; SERVE_ALLOW_PASSWORD_LOGIN=1 forces them back on.
pub async fn password_allowed(app: &App) -> crate::common::error::Result<bool> {
    if std::env::var("SERVE_ALLOW_PASSWORD_LOGIN").is_ok_and(|v| v == "1") {
        return Ok(true);
    }
    Ok(settings::get(&app.db, "signIn").await?.is_none_or(|s| s["passwordEnabled"] != false))
}

/// A JSON body, whatever it says it is not: a form on another site cannot send JSON.
pub struct Input<T>(pub T);

impl<T: DeserializeOwned> FromRequest<Shared> for Input<T> {
    type Rejection = Refused;
    async fn from_request(req: Request, app: &Shared) -> Result<Self> {
        let is_json = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("application/json"));
        let bytes = Bytes::from_request(req, app).await.map_err(|_| Refused::new(StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE", "The request is too large."))?;
        if !is_json && !bytes.is_empty() {
            return Err(Refused::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "UNSUPPORTED_MEDIA_TYPE", "Send JSON."));
        }
        let bytes = if bytes.is_empty() { Bytes::from_static(b"{}") } else { bytes };
        serde_json::from_slice(&bytes).map(Self).map_err(|e| Refused::new(StatusCode::BAD_REQUEST, "VALIDATION_ERROR", format!("The request is not valid: {e}")))
    }
}

/// Before every route: requests from other sites are refused, and too many from one address.
async fn guard(State(app): State<Shared>, req: Request, next: Next) -> Response {
    let (method, headers, path) = (req.method().clone(), req.headers().clone(), req.uri().path().to_owned());
    match check(&app, &method, &headers, &path).await {
        Ok(()) => {
            let mut res = next.run(req).await;
            res.headers_mut().entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
            res
        }
        Err(refused) => refused.into_response(),
    }
}

/// Refuses a change that another site's page asks for in the visitor's name.
pub async fn check_origin(app: &App, headers: &HeaderMap) -> Result<()> {
    let text = |name: HeaderName| headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty());
    let site = text(HeaderName::from_static("sec-fetch-site"));
    let from = text(header::ORIGIN).or_else(|| text(header::REFERER));
    // A browser always says where a request comes from. A program without cookies has nothing to steal.
    if headers.contains_key(header::COOKIE) || site.is_some() || from.is_some() {
        let origin = from.filter(|o| *o != "null").and_then(|o| Url::parse(o).ok()).map(|u| u.origin().ascii_serialization());
        let own = match origin {
            // The address it came to may be one that Serve does not know: a tunnel, a router in front, another name.
            Some(origin) => is_own_page(headers, &origin) || Addresses::load(app).await?.origins.contains(&origin),
            // Some browsers hide the origin of requests a page sends to its own site.
            None => site == Some("same-origin"),
        };
        if !own {
            return Err(Refused::forbidden("INVALID_ORIGIN", "Invalid origin"));
        }
    }
    Ok(())
}

async fn check(app: &App, method: &Method, headers: &HeaderMap, path: &str) -> Result<()> {
    if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) && !path.starts_with("/callback/") {
        check_origin(app, headers).await?;
    }
    let (max, seconds) = match path {
        "/request-password-reset" => (5, 15 * 60),
        "/reset-password" => (10, 15 * 60),
        "/sign-in/email" => (10, 60),
        "/change-password" => (3, 10),
        p if p.starts_with("/two-factor/") => (3, 10),
        _ => (100, 60),
    };
    let ip = visitor::address(app, headers).await.map_or_else(|| "unknown".into(), |ip| ip.to_string());
    if app.attempts.too_many(format!("auth:{path}|{ip}"), max, Duration::from_secs(seconds)) {
        return Err(Refused::too_many("Too many requests. Please try again later."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_goes_on_only_here() {
        let own = Addresses { hosts: ["a.test".to_owned()].into(), origins: ["https://a.test".to_owned()].into(), app: Url::parse("https://a.test").unwrap() };
        for (url, ok) in [
            ("/projects?x=1#y", true),
            ("https://a.test/x", true),
            ("//evil.test", false),
            ("/\\evil.test", false),
            ("/%2Fevil.test", false),
            ("/%5cevil.test", false),
            ("/\t/evil.test", false),
            ("https://a.test.evil.test/", false),
            ("https://a.test@evil.test/", false),
            ("http://a.test/", false),
            ("javascript:alert(1)", false),
            ("projects", false),
            ("", false),
        ] {
            assert_eq!(own.allows(url), ok, "{url}");
        }
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("evil.test"));
        assert_eq!((own.base(&h).as_str(), own.name(&h).as_str()), ("https://a.test", "a.test"));
    }
}
