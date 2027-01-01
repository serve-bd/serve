//! Everything that stands in front of the routes: who the visitor is, status pages on their own domain, requests of other
//! sites, and the headers of every answer.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use serde_json::json;
use sqlx::PgPool;
use tokio::{sync::RwLock, time::Instant};
use tower::ServiceExt;
use tower_http::{compression::CompressionLayer, set_header::SetResponseHeaderLayer};

use crate::{
    Shared,
    access::gate,
    actions, api,
    config::Config,
    dashboard::{self, pages},
    routes, servers, sign_in, status,
};

struct Gateway {
    app: Shared,
    routes: Router,
    status_hosts: StatusHosts,
    /// The address that Serve was installed with.
    own_url: Option<String>,
}

/// Routes that go by a token or a signature, and never by the session's cookie. (Sign-in checks where a request comes
/// from on its own.)
const NOT_SESSION: [&str; 12] = ["v1", "mcp", "oauth", "webhooks", "deploy-hooks", "servers/join", "agent", "auth", "github", "cli/login", "ci/login", "gate"];

/// Whether another site's page asks for a change in the visitor's name. A browser says where a request comes from,
/// and sends the cookie also with a form of another site. A program says nothing, and has no cookie by surprise.
fn is_cross_site(method: &Method, path: &str, headers: &HeaderMap, own: Option<&str>) -> bool {
    let is_under = |p: &str| path.strip_prefix("/api/").and_then(|r| r.strip_prefix(p)).is_some_and(|r| r.is_empty() || r.starts_with('/'));
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) || !path.starts_with("/api/") || NOT_SESSION.iter().any(|p| is_under(p)) {
        return false;
    }
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if matches!(text("sec-fetch-site"), Some("cross-site" | "same-site")) {
        return true;
    }
    let Some(origin) = text("origin") else { return false };
    if own.is_some_and(|o| o.trim_end_matches('/') == origin) {
        return false;
    }
    !is_own_page(headers, origin)
}

/// Whether a page is at the address it asks. A browser writes both, and a page cannot change them.
pub fn is_own_page(headers: &HeaderMap, origin: &str) -> bool {
    let Some((_, from)) = origin.split_once("://") else { return false };
    let host = |h: &str| h.trim().to_lowercase().trim_end_matches(":80").trim_end_matches(":443").to_owned();
    // The address that the browser asked: proxies and tunnels keep it in one of these.
    let asked = ["x-forwarded-host", "host"].into_iter().filter_map(|name| headers.get(name)?.to_str().ok());
    asked.flat_map(|h| h.split(',')).any(|h| host(h) == host(from))
}

/// Queries and values typed in a database's Data tab are in an action's body: room for a big migration or dump. A larger
/// one: Backups → Import.
const MOST_ACTION: usize = 16 * 1024 * 1024;
const FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

pub fn router(app: Shared, config: &Config) -> anyhow::Result<Router> {
    let gateway = Gateway { routes: all(app.clone(), config.web_dir.as_deref())?, app, status_hosts: StatusHosts::default(), own_url: std::env::var("BETTER_AUTH_URL").ok() };
    Ok(Router::new().fallback(handle).with_state(Arc::new(gateway)))
}

fn all(app: Shared, web_dir: Option<&str>) -> anyhow::Result<Router> {
    let set = |name: HeaderName, value: &'static str| SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value));
    let mut router = Router::new()
        .nest("/api/app", dashboard::routes(app.clone()))
        .nest("/api/auth", sign_in::routes(app.clone()))
        .route("/api/app/actions/{module}/{name}", post(actions::answer).layer(DefaultBodyLimit::max(MOST_ACTION)))
        .route("/api/v1", any(api_v1))
        .route("/api/v1/", any(api_v1))
        .route("/api/v1/{*path}", any(api_v1))
        .nest("/api", dashboard::other_routes(app.clone()))
        .merge(gate::routes())
        .merge(routes::routes(app.clone()))
        .merge(servers::routes::routes())
        .route("/api/{*path}", any(nothing));
    router = match web_dir {
        Some(dir) => router.merge(pages::router(app.clone(), dir)?).merge(status::routes::routes(std::fs::read_to_string(std::path::Path::new(dir).join("status.html"))?)),
        None => router.fallback(nothing),
    };
    Ok(router
        .layer(CompressionLayer::new())
        // No other site may frame the dashboard (clickjacking).
        .layer(set(header::X_FRAME_OPTIONS, "DENY"))
        .layer(SetResponseHeaderLayer::if_not_present(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("frame-ancestors 'none'")))
        .layer(set(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(set(header::REFERRER_POLICY, "strict-origin-when-cross-origin"))
        .with_state(app))
}

async fn nothing() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response()
}

async fn handle(State(g): State<Arc<Gateway>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, mut req: Request) -> Response {
    // Without a proxy in front, the visitor is who connects, whatever they say. A proxy is on this machine
    // or on its Docker network: it never has a public address.
    let peer = peer.ip().to_canonical();
    if (is_public(peer) || !req.headers().contains_key(FORWARDED_FOR))
        && let Ok(ip) = HeaderValue::from_str(&peer.to_string())
    {
        req.headers_mut().insert(FORWARDED_FOR, ip);
    }
    // A status page's own domain has that page and nothing else: the dashboard is never reached there.
    if let Some(slug) = g.status_hosts.slug(&g.app.db, req.headers()).await
        && !pages::is_file(req.uri().path())
    {
        let rest = req.uri().path_and_query().map_or("/", |p| p.as_str());
        let Ok(uri) = format!("/status/{slug}{rest}").parse() else { return StatusCode::BAD_REQUEST.into_response() };
        *req.uri_mut() = uri;
    } else if is_cross_site(req.method(), req.uri().path(), req.headers(), g.own_url.as_deref()) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Cross-site request refused." }))).into_response();
    }
    g.routes.clone().oneshot(req).await.into_response()
}

async fn api_v1(State(app): State<Shared>, req: Request) -> Response {
    let path = req.uri().path().trim_start_matches("/api/v1").to_owned();
    api::router::handle(&app, &path, req, api::router::As::Bearer).await
}

/// Whether an address is one on the internet.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || (ip.octets()[0] == 100 && ip.octets()[1] & 0xC0 == 64)),
        IpAddr::V6(ip) => !(ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()),
    }
}

/// Domains of public status pages: such a host shows its page only, never the API.
#[derive(Default)]
struct StatusHosts(RwLock<Option<(Instant, HashMap<String, String>)>>);

const STATUS_HOSTS_TTL: Duration = Duration::from_secs(10);

impl StatusHosts {
    /// The page of the host that is asked for.
    async fn slug(&self, db: &PgPool, headers: &HeaderMap) -> Option<String> {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).map(host_name)?;
        if let Some((at, hosts)) = &*self.0.read().await
            && at.elapsed() < STATUS_HOSTS_TTL
        {
            return hosts.get(&host).cloned();
        }
        let mut cached = self.0.write().await;
        if cached.as_ref().is_none_or(|(at, _)| at.elapsed() >= STATUS_HOSTS_TTL) {
            let rows = sqlx::query_as::<_, (String, String)>("select lower(domain), slug from status_page where domain is not null").fetch_all(db).await;
            match rows {
                Ok(rows) => *cached = Some((Instant::now(), rows.into_iter().collect())),
                Err(e) => tracing::warn!("Cannot read the status page domains: {e}"),
            }
        }
        cached.as_ref().and_then(|(_, hosts)| hosts.get(&host).cloned())
    }
}

/// A Host header as names are compared: lower case, no port, no final dot.
pub fn host_name(raw: &str) -> String {
    let host = raw.trim().to_lowercase();
    let host = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => &host,
    };
    host.strip_suffix('.').unwrap_or(host).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_sites_change_nothing() {
        let asks = |method: Method, path: &str, all: &[(&'static str, &str)]| {
            let headers = all.iter().map(|(k, v)| (HeaderName::from_static(k), HeaderValue::from_str(v).unwrap())).collect();
            is_cross_site(&method, path, &headers, Some("https://serve.test/"))
        };
        let bad = [("sec-fetch-site", "cross-site"), ("host", "serve.test")];
        assert!(asks(Method::POST, "/api/services/a/exec", &bad) && asks(Method::DELETE, "/api/x", &[("sec-fetch-site", "same-site")]));
        assert!(!asks(Method::GET, "/api/services/a/exec", &bad) && !asks(Method::POST, "/api/v1/projects", &bad) && !asks(Method::POST, "/api/webhooks/git/a", &bad));
        assert!(asks(Method::POST, "/api/v1x", &bad));
        assert!(
            asks(Method::POST, "/api/x", &[("origin", "https://evil.test"), ("host", "serve.test")]) && asks(Method::POST, "/api/x", &[("origin", "null"), ("host", "serve.test")])
        );
        for host in [("host", "a.test:443"), ("x-forwarded-host", "b.test, A.test")] {
            assert!(!asks(Method::POST, "/api/x", &[("origin", "https://a.test"), host]));
        }
        assert!(!asks(Method::POST, "/api/x", &[("origin", "https://serve.test"), ("host", "10.0.0.1")]) && !asks(Method::POST, "/api/x", &[]));
    }

    #[test]
    fn reads_the_host_like_node() {
        assert_eq!(host_name("Status.Example.com:8443"), "status.example.com");
        assert_eq!(host_name("status.example.com."), "status.example.com");
        assert_eq!(host_name("localhost"), "localhost");
    }
}
