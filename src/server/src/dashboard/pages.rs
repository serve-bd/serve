//! The dashboard of web/: one HTML file for all of its pages, and its scripts and styles.

use std::{path::Path, sync::LazyLock};

use anyhow::Context;
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, get_service},
};
use serde_json::{Value, json};
use tower_http::{
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

use crate::{
    Shared,
    access::session,
    common::{net, settings},
};

/// The dashboard's pages, as in web/src/routes.tsx. Another address is answered with the same page and "not found".
const KNOWN: &[&str] = &[
    "/login",
    "/projects",
    "/",
    "/projects/{project}",
    "/projects/{project}/tasks",
    "/projects/{project}/backups",
    "/projects/{project}/usage",
    "/projects/{project}/activity",
    "/projects/{project}/domains",
    "/projects/{project}/uptime",
    "/projects/{project}/deployments",
    "/projects/{project}/settings",
    "/projects/{project}/settings/variables",
    "/projects/{project}/settings/environments",
    "/projects/{project}/settings/deploys",
    "/projects/{project}/settings/danger",
    "/projects/{project}/services/{id}/deployments",
    "/projects/{project}/services/{id}/deployments/{deployment}",
    "/projects/{project}/services/{id}/tasks",
    "/projects/{project}/services/{id}/previews",
    "/projects/{project}/services/{id}/metrics",
    "/projects/{project}/services/{id}/logs",
    "/projects/{project}/services/{id}/console",
    "/projects/{project}/services/{id}/files",
    "/projects/{project}/services/{id}/settings",
    "/projects/{project}/services/{id}/settings/{section}",
    "/projects/{project}/services/{id}/domains",
    "/projects/new",
    "/projects/{project}/new",
    "/projects/{project}/services/{id}",
    "/projects/{project}/services/{id}/security",
    "/projects/{project}/services/{id}/branches",
    "/projects/{project}/services/{id}/variables",
    "/projects/{project}/services/{id}/backups",
    "/projects/{project}/services/{id}/backups/import",
    "/projects/{project}/services/{id}/backups/auto",
    "/projects/{project}/services/{id}/users",
    "/projects/{project}/services/{id}/data",
    "/servers",
    "/servers/new",
    "/servers/{id}",
    "/servers/{id}/services",
    "/servers/{id}/metrics",
    "/servers/{id}/domains",
    "/servers/{id}/network",
    "/servers/{id}/sharing",
    "/servers/{id}/proxy",
    "/servers/{id}/resources",
    "/servers/{id}/builds",
    "/servers/{id}/terminal",
    "/servers/{id}/files",
    "/servers/{id}/cleanup",
    "/servers/{id}/updates",
    "/servers/{id}/security",
    "/servers/{id}/alerts",
    "/servers/{id}/danger",
    "/templates",
    "/templates/new",
    "/templates/{id}",
    "/setup",
    "/invite/{id}",
    "/forgot-password",
    "/reset-password",
    "/cli/login",
    "/gate",
    "/oauth/authorize",
    "/onboarding",
    "/no-organization",
    "/account",
    "/terminal",
    "/files",
    "/status-pages",
    "/status-pages/{id}",
    "/integrations/git",
    "/integrations/dns",
    "/integrations/secrets",
    "/integrations/log-drains",
    "/integrations/ai",
    "/integrations/tailscale",
    "/integrations/cloudflare",
    "/integrations/cloudflare/{account}",
    "/integrations/cloudflare/{account}/{zone}",
    "/integrations/notifications/new/{provider}",
    "/integrations/notifications/{id}",
    "/settings/security",
    "/settings/updates",
    "/settings/sign-in",
    "/agent",
    "/agent/{chat}",
    "/server",
    "/server/{*rest}",
    "/monitoring",
    "/activity",
    "/tags",
    "/organization",
    "/organization/members",
    "/organization/roles",
    "/organization/usage",
    "/organization/tokens",
    "/domains",
    "/certificates",
    "/shared-variables",
    "/private-networks",
    "/keys",
    "/keys/api-tokens",
    "/keys/ssh",
    "/settings/keys",
    "/settings",
    "/settings/dashboard",
    "/settings/jobs",
    "/settings/organizations/{id}",
    "/ai-tools",
    "/settings/branding",
    "/settings/organizations",
    "/settings/users",
    "/settings/email",
    "/settings/advanced",
    "/settings/backups",
    "/integrations/registries",
    "/integrations/storage",
    "/integrations/notifications",
    "/integrations/metrics",
];

/// Where the brand goes in index.html.
const BOOT: &str = "<!--boot-->";

#[derive(Clone)]
pub struct Pages {
    app: Shared,
    html: String,
}

fn is_known(path: &str) -> bool {
    // The matcher axum's own routes use.
    static PATHS: LazyLock<matchit::Router<()>> = LazyLock::new(|| {
        let mut paths = matchit::Router::new();
        for path in KNOWN {
            paths.insert(*path, ()).expect("two paths are the same");
        }
        paths
    });
    PATHS.at(path).is_ok()
}

/// Files at the top, for browsers and editors.
const FILES: [&str; 4] = ["/icon.svg", "/favicon.ico", "/apple-touch-icon.png", "/schema/serve.json"];

/// Files that every host has: the scripts and styles, and the icons.
pub fn is_file(path: &str) -> bool {
    path.starts_with("/assets/") || FILES.contains(&path)
}

pub fn router(app: Shared, dir: &str) -> anyhow::Result<Router<Shared>> {
    let dir = Path::new(dir);
    let index = dir.join("index.html");
    let html = std::fs::read_to_string(&index).with_context(|| format!("Cannot read {} (build web/ first)", index.display()))?;
    anyhow::ensure!(html.contains(BOOT), "{} has no {BOOT}", index.display());
    // Names carry a hash of the content, so a file never changes. A missing one may come back (another release).
    let forever = SetResponseHeaderLayer::if_not_present(header::CACHE_CONTROL, |res: &Response<_>| {
        res.status().is_success().then(|| HeaderValue::from_static("public, max-age=31536000, immutable"))
    });
    let assets = get_service(ServeDir::new(dir.join("assets"))).layer(forever);
    let mut router = Router::new().nest_service("/assets", assets);
    for file in FILES {
        router = router.route_service(file, ServeFile::new(dir.join(&file[1..])));
    }
    Ok(router.fallback_service(get(page).with_state(Pages { app, html })))
}

/// Pages for people without a session.
fn is_open(path: &str) -> bool {
    ["/login", "/setup", "/invite", "/forgot-password", "/reset-password", "/gate"].iter().any(|p| path.strip_prefix(p).is_some_and(|r| r.is_empty() || r.starts_with('/')))
}

async fn page(State(p): State<Pages>, uri: Uri, headers: HeaderMap) -> Response {
    // Only a first look: what the page asks for checks the session for real.
    if !is_open(uri.path()) && !session::has_cookie(&p.app, &headers) {
        // The query comes along: /cli/login?code=… must still have its code after signing in.
        let next = uri.path_and_query().map_or("/", |p| p.as_str());
        let to = if next == "/" { "/login".into() } else { format!("/login?next={}", net::component(next)) };
        return Redirect::temporary(&to).into_response();
    }
    // Without the database the page still opens and says what is wrong.
    let brand = brand(&p.app).await.unwrap_or_else(|_| json!({ "name": null, "config": null }));
    // `<` must not end the script element.
    let boot = format!(r#"<script id="boot" type="application/json">{}</script>"#, brand.to_string().replace('<', "\\u003c"));
    let status = if is_known(uri.path()) { StatusCode::OK } else { StatusCode::NOT_FOUND };
    (status, [(header::CACHE_CONTROL, "no-cache")], Html(p.html.replacen(BOOT, &boot, 1))).into_response()
}

async fn brand(app: &Shared) -> crate::common::error::Result<Value> {
    let s = settings::many(&app.db, &["instanceName", "branding"].map(str::to_owned)).await?;
    Ok(json!({ "name": s.get("instanceName"), "config": s.get("branding") }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages() {
        assert!(is_known("/projects") && is_known("/settings/organizations/abc"));
        assert!(is_known("/projects/abc") && !is_known("/projects/abc/nothing") && !is_known("/settings/organizations/abc/x") && is_known("/"));
        assert!(is_open("/invite/abc") && is_open("/login") && !is_open("/loginx") && !is_open("/"));
        assert!(is_file("/assets/a.js") && is_file("/schema/serve.json") && !is_file("/index.html"));
    }
}
