//! The login wall of an app ("Only my team", and guests). The proxy asks Serve about every request to the app.
//! Without a valid pass the visitor goes to the dashboard to sign in; someone who may see the app gets a ticket for a
//! minute back to the app, where `/__serve/gate` (which leads here) swaps it for a cookie of the app.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::{Query, State},
    http::{HeaderMap, HeaderName, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    App, Shared,
    access::permissions::effective_role_id,
    common::{crypto::same, settings},
};

const COOKIE: &str = "__serve_gate";
const PATH: &str = "/__serve/gate";
/// Serve's own checks send this with `key`: they look at the app, not at the wall.
pub const KEY_HEADER: &str = "x-serve-gate";
const TICKET: i64 = 60;
const PASS: i64 = 7 * 86_400;

/// What a ticket (k: "t") or a pass (k: "c") says. `i` is the session of Serve it came from: to sign out there closes
/// the wall too. A guest (`u` is "g:<id>") has the mark of the password in its place: a new password closes it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Paper {
    k: String,
    u: String,
    i: String,
    s: String,
    /// A ticket leads back: the app's host, the path, and whether it is HTTPS.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    h: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    p: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    x: bool,
    /// When it ends.
    #[serde(default)]
    e: i64,
}

impl Paper {
    fn sign(mut self, app: &App) -> String {
        self.e = Utc::now().timestamp() + if self.k == "t" { TICKET } else { PASS };
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&self).expect("it is plain text"));
        let proof = app.cipher.sign(&format!("gate.{body}"));
        format!("{body}.{proof}")
    }

    fn read(app: &App, text: &str, kind: &str) -> Option<Self> {
        let (body, proof) = text.split_once('.')?;
        if !same(proof, &app.cipher.sign(&format!("gate.{body}"))) {
            return None;
        }
        let paper: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
        (paper.k == kind && paper.e > Utc::now().timestamp()).then_some(paper)
    }
}

/// Another each day, and yesterday's still counts: one that was seen once does not open the wall for good.
pub fn key(app: &App, service_id: &str) -> String {
    key_of(app, service_id, 0)
}

fn key_of(app: &App, service_id: &str, days_ago: i64) -> String {
    app.cipher.sign(&format!("gate-monitor.{}.{service_id}", Utc::now().timestamp() / 86_400 - days_ago))
}

fn mark(app: &App, hash: &str) -> String {
    app.cipher.sign(&format!("gate-guest.{hash}"))[..16].to_owned()
}

/* Who may pass */

/// Whether someone may see a project of an organization.
async fn may_see(app: &App, organization_id: &str, project_id: &str, user_id: &str) -> sqlx::Result<bool> {
    let row: Option<(String, Option<String>, Option<Vec<String>>)> = sqlx::query_as("select role, role_id, project_ids from member where organization_id = $1 and user_id = $2")
        .bind(organization_id)
        .bind(user_id)
        .fetch_optional(&app.db)
        .await?;
    let Some((role, role_id, projects)) = row else { return Ok(false) };
    let is_admin = matches!(effective_role_id(&role, role_id.as_deref()), "owner" | "admin");
    Ok(is_admin || projects.is_none_or(|p| p.is_empty() || p.iter().any(|p| p == project_id)))
}

/// Whether a pass still opens the app. Kept for 30 seconds, since the proxy asks at every request: a removal, a
/// sign-out or a new password closes the wall in that time.
async fn is_open(app: &App, p: &Paper) -> sqlx::Result<bool> {
    static KNOWN: LazyLock<Mutex<HashMap<String, (bool, Instant)>>> = LazyLock::new(Mutex::default);
    let key = format!("{}:{}:{}", p.i, p.u, p.s);
    let known = KNOWN.lock().expect("nothing panics while it is held").get(&key).copied();
    if let Some((ok, _)) = known.filter(|(_, at)| at.elapsed() < Duration::from_secs(30)) {
        return Ok(ok);
    }
    let row: Option<(String, String, Option<Value>)> =
        sqlx::query_as("select p.id, p.organization_id, s.proxy from service s join project p on p.id = s.project_id where s.id = $1").bind(&p.s).fetch_optional(&app.db).await?;
    let ok = match row {
        None => false,
        Some((_, _, proxy)) if p.u.starts_with("g:") => {
            let guests = proxy.unwrap_or_default();
            let guest = guests["guests"].as_array().into_iter().flatten().find(|g| g["id"].as_str().is_some_and(|id| p.u[2..] == *id));
            guest.and_then(|g| g["hash"].as_str()).is_some_and(|h| same(&mark(app, h), &p.i))
        }
        Some((project, organization, proxy)) if proxy.as_ref().is_some_and(|x| x["login"] == true) => {
            let signed_in: bool =
                sqlx::query_scalar("select exists (select 1 from session where id = $1 and user_id = $2 and expires_at > now())").bind(&p.i).bind(&p.u).fetch_one(&app.db).await?;
            signed_in && may_see(app, &organization, &project, &p.u).await?
        }
        Some(_) => false,
    };
    let mut all = KNOWN.lock().expect("nothing panics while it is held");
    if all.len() > 10_000 {
        all.clear();
    }
    all.insert(key, (ok, Instant::now()));
    Ok(ok)
}

/// An app behind the wall.
pub struct Target {
    pub name: String,
    pub project_id: String,
    pub organization_id: String,
    https: bool,
    /// Members of the organization may pass.
    pub team: bool,
    guests: Vec<Value>,
}

impl Target {
    pub fn has_guests(&self) -> bool {
        !self.guests.is_empty()
    }

    /// The app behind a host, when it has a wall and the host is one of its names.
    pub async fn find(app: &App, service_id: &str, host: &str) -> sqlx::Result<Option<Self>> {
        let row: Option<(String, String, String, Option<Value>)> =
            sqlx::query_as("select s.name, p.id, p.organization_id, s.proxy from service s join project p on p.id = s.project_id where s.id = $1")
                .bind(service_id)
                .fetch_optional(&app.db)
                .await?;
        let Some((name, project_id, organization_id, proxy)) = row else { return Ok(None) };
        let proxy = proxy.unwrap_or_default();
        let (team, guests) = (proxy["login"] == true, proxy["guests"].as_array().cloned().unwrap_or_default());
        if !team && guests.is_empty() {
            return Ok(None);
        }
        let names: Vec<(String, bool)> =
            sqlx::query_as("select hostname, https or tunnel_id is not null from domain where service_id = $1 and coalesce(redirect_to, '') = '' order by created_at, id")
                .bind(service_id)
                .fetch_all(&app.db)
                .await?;
        let https = names.into_iter().find(|(n, _)| is_name_of(n, host)).map(|(_, https)| https);
        Ok(https.map(|https| Self { name, project_id, organization_id, https, team, guests }))
    }

    fn back(&self, app: &App, service_id: &str, host: &str, path: &str, user: String, session: String) -> String {
        let ticket = Paper { k: "t".into(), u: user, i: session, s: service_id.into(), h: host.into(), p: path.into(), x: self.https, e: 0 };
        format!("{}://{host}{PATH}?t={}", if self.https { "https" } else { "http" }, ticket.sign(app))
    }

    /// The way back to the app for a member who may see it.
    pub async fn member_ticket(&self, app: &App, service_id: &str, host: &str, path: &str, user_id: &str, session_id: &str) -> sqlx::Result<Option<String>> {
        let may = self.team && may_see(app, &self.organization_id, &self.project_id, user_id).await?;
        Ok(may.then(|| self.back(app, service_id, host, path, user_id.into(), session_id.into())))
    }
}

/// `*.` stands for one more part.
fn is_name_of(name: &str, host: &str) -> bool {
    match name.strip_prefix('*') {
        Some(rest) => host.strip_suffix(rest).is_some_and(|part| !part.is_empty() && !part.contains('.')),
        None => name == host,
    }
}

/// A guest's email and password: the way back to the app. A wrong one takes as long as a right one.
pub async fn guest_ticket(app: &App, service_id: &str, host: &str, path: &str, email: &str, password: &str) -> anyhow::Result<Option<String>> {
    /// Of no password.
    static NOBODY: LazyLock<String> = LazyLock::new(|| bcrypt::hash("serve-no-such-guest", 10).expect("the cost is fine"));
    let target = Target::find(app, service_id, host).await?;
    let email = email.trim().to_lowercase();
    let guest = target.as_ref().and_then(|t| t.guests.iter().find(|g| g["email"] == *email));
    let hash = guest.and_then(|g| g["hash"].as_str()).map(str::to_owned);
    let (typed, known) = (password.to_owned(), hash.clone());
    let ok = tokio::task::spawn_blocking(move || bcrypt::verify(typed, known.as_deref().unwrap_or(&NOBODY)).unwrap_or(false)).await?;
    let (Some(t), Some(g), Some(hash), true) = (&target, guest, hash, ok) else { return Ok(None) };
    Ok(Some(t.back(app, service_id, host, path, format!("g:{}", g["id"].as_str().unwrap_or_default()), mark(app, &hash))))
}

/// A page of this dashboard to go to next, or "/" for all that could lead elsewhere. Browsers read `\` as `/` and
/// leave tabs and line ends out, so `/\evil.com` would be another site.
pub fn safe_path(next: &str) -> String {
    let is_plain = next.starts_with('/') && !next.contains(|c: char| c == '\\' || c.is_ascii_control());
    let url = url::Url::parse("http://dashboard.invalid").ok().filter(|_| is_plain).and_then(|base| base.join(next).ok());
    match url {
        Some(u) if u.host_str() == Some("dashboard.invalid") && u.scheme() == "http" && u.port().is_none() => u[url::Position::BeforePath..].to_owned(),
        _ => "/".into(),
    }
}

/* What the proxy asks */

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/gate/check", get(check)).route("/api/gate/callback", get(callback))
}

#[derive(Deserialize)]
struct Asked {
    #[serde(default)]
    s: String,
    /// Traefik names the host here: a dashboard behind another proxy gets another X-Forwarded-Host.
    h: Option<String>,
    r: Option<String>,
}

/// 204 lets a request through. Else the visitor goes to sign in: by a 302, which Caddy and Traefik hand on, or by a
/// 401 with the address, since nginx hands on nothing else.
async fn check(State(app): State<Shared>, Query(q): Query<Asked>, headers: HeaderMap) -> crate::common::error::Result<Response> {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(sent) = text(KEY_HEADER)
        && (0..=1).any(|ago| same(sent, &key_of(&app, &q.s, ago)))
    {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let cookies = headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';'));
    let pass = cookies.filter_map(|c| c.trim().split_once('=')).find(|(name, _)| *name == COOKIE).and_then(|(_, v)| Paper::read(&app, v, "c"));
    if let Some(p) = pass.filter(|p| p.s == q.s)
        && is_open(&app, &p).await?
    {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let host = q.h.as_deref().or(text("x-serve-host")).or(text("x-forwarded-host")).unwrap_or_default();
    // A dashboard behind Traefik puts this check's own address there: then to the app's first page.
    let path = text("x-serve-uri").or(text("x-forwarded-uri")).filter(|p| !p.starts_with("/api/gate/")).unwrap_or("/");
    let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("s", &q.s).append_pair("h", host).append_pair("p", path).finish();
    let to = format!("{}/gate?{query}", settings::public_base_url(&app.db).await?);
    let status = if q.r.as_deref() == Some("401") { StatusCode::UNAUTHORIZED } else { StatusCode::FOUND };
    Ok((status, [(header::LOCATION, to), (header::CACHE_CONTROL, "no-store".into())]).into_response())
}

#[derive(Deserialize)]
struct Ticket {
    #[serde(default)]
    t: String,
}

/// Reached through the app's own host: the ticket becomes a cookie there.
async fn callback(State(app): State<Shared>, Query(q): Query<Ticket>) -> Response {
    let Some(t) = Paper::read(&app, &q.t, "t") else {
        return (StatusCode::BAD_REQUEST, "This sign-in link has expired. Open the app again.").into_response();
    };
    let to = format!("{}://{}{}", if t.x { "https" } else { "http" }, t.h, t.p);
    let secure = if t.x { "; Secure" } else { "" };
    let pass = Paper { k: "c".into(), u: t.u, i: t.i, s: t.s, ..Paper::default() }.sign(&app);
    let cookie = format!("{COOKIE}={pass}; Path=/; Max-Age={PASS}; HttpOnly; SameSite=Lax{secure}");
    let headers: [(HeaderName, String); 3] = [(header::LOCATION, to), (header::SET_COOKIE, cookie), (header::CACHE_CONTROL, "no-store".into())];
    (StatusCode::FOUND, headers).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn papers() {
        let app = App::for_tests("postgres://x@127.0.0.1:1/x");
        let ticket = Paper { k: "t".into(), u: "u".into(), i: "i".into(), s: "s".into(), h: "a.test".into(), p: "/x".into(), x: true, e: 0 }.sign(&app);
        assert_eq!(Paper::read(&app, &ticket, "t").unwrap().h, "a.test");
        assert!(Paper::read(&app, &ticket, "c").is_none() && Paper::read(&app, &format!("{ticket}.x"), "t").is_none() && Paper::read(&app, "a.b", "t").is_none());
        let other = Paper { e: 0, ..Paper::read(&app, &ticket, "t").unwrap() };
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&other).unwrap());
        assert!(Paper::read(&app, &format!("{body}.{}", app.cipher.sign(&format!("gate.{body}"))), "t").is_none());
    }

    #[test]
    fn names_and_paths() {
        assert!(is_name_of("*.a.test", "x.a.test") && !is_name_of("*.a.test", "x.y.a.test") && !is_name_of("*.a.test", "a.test") && is_name_of("a.test", "a.test"));
        for (next, safe) in
            [("/a?b=c#d", "/a?b=c#d"), ("//evil.test", "/"), ("/\\evil.test", "/"), ("/\t/evil.test", "/"), ("https://evil.test", "/"), ("", "/"), ("/a/../b", "/b")]
        {
            assert_eq!(safe_path(next), safe, "{next}");
        }
    }
}
