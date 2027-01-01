//! How apps such as Claude connect to the MCP server with a button: OAuth 2.1. An app registers itself, a person
//! agrees on /oauth/authorize (`actions::connect`), and the code is traded for an API token like any other: it is in
//! the list of tokens, and revoking it ends the connection.

use std::{collections::HashMap, time::Duration};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use url::{Url, form_urlencoded};

use crate::{
    App, Shared,
    access::{session::is_https, visitor},
    actions::tokens::new_token,
    common::{
        activity::{self, Entry},
        crypto::{same, sha256_hex},
        error::Result,
        ids::{self, new_id},
        settings,
    },
    sign_in::Addresses,
};

/// Apps that registered and never connected, within a day: anyone may register.
const MOST_UNUSED: i64 = 500;
const UNUSED: &str = "not exists (select 1 from api_token t where t.oauth_client_id = oauth_client.id)";

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/.well-known/oauth-protected-resource", get(resource))
        .route("/.well-known/oauth-protected-resource/{*rest}", get(resource))
        .route("/.well-known/oauth-authorization-server", get(server))
        .route("/.well-known/oauth-authorization-server/{*rest}", get(server))
        .route("/api/oauth/register", post(register).options(asked))
        .route("/api/oauth/token", post(token).options(asked))
}

/// The address that an app reached Serve at, when it is one of the dashboard's own or this machine. A host that a request
/// names is never taken on trust.
pub async fn base_for(app: &App, headers: &HeaderMap) -> Result<String> {
    let text = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next()).map(str::trim).filter(|v| !v.is_empty());
    if let Some(host) = text("x-forwarded-host").or_else(|| text("host")) {
        let name = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(n, _)| n);
        if matches!(name, "localhost" | "127.0.0.1" | "[::1]") || Addresses::load(app).await?.hosts.contains(host) {
            return Ok(format!("{}://{host}", if is_https(headers) { "https" } else { "http" }));
        }
    }
    Ok(settings::public_base_url(&app.db).await?.trim_end_matches('/').to_owned())
}

/// What a request without a token is told: where an app reads how to connect.
pub fn challenge(base: &str) -> String {
    format!("Bearer realm=\"serve\", resource_metadata=\"{base}/.well-known/oauth-protected-resource\"")
}

/// For scripts of any page: there is no cookie in this.
fn open(status: u16, body: &Value) -> Response {
    let mut res = (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST), Json(body)).into_response();
    for (k, v) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "content-type, authorization"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "POST"),
        (header::CACHE_CONTROL, "no-store"),
        (header::PRAGMA, "no-cache"),
    ] {
        res.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    res
}

async fn asked() -> Response {
    let mut res = open(204, &Value::Null);
    *res.body_mut() = Body::empty();
    res
}

async fn resource(State(app): State<Shared>, headers: HeaderMap) -> Result<Response> {
    let base = base_for(&app, &headers).await?;
    Ok(open(200, &json!({ "resource": format!("{base}/api/mcp"), "resource_name": "Serve", "authorization_servers": [base], "bearer_methods_supported": ["header"] })))
}

async fn server(State(app): State<Shared>, headers: HeaderMap) -> Result<Response> {
    let base = base_for(&app, &headers).await?;
    Ok(open(
        200,
        &json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/oauth/authorize"),
            "token_endpoint": format!("{base}/api/oauth/token"),
            "registration_endpoint": format!("{base}/api/oauth/register"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "service_documentation": "https://serve.bd/docs/ai-tools/",
        }),
    ))
}

/* Registering */

/// Where an app may be sent back to: https, http on this machine only, or a desktop app's own scheme.
pub fn is_redirect(uri: &str) -> bool {
    const SCHEMES: [&str; 7] = ["cursor", "vscode", "vscode-insiders", "windsurf", "claude", "claude-desktop", "zed"];
    let Ok(u) = Url::parse(uri) else { return false };
    if uri.len() > 2000 || u.fragment().is_some() || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    match u.scheme() {
        "https" => true,
        "http" => matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        s => SCHEMES.contains(&s),
    }
}

/// An address with values set, not added: one of its own with the same name goes.
pub fn with_values<'a>(mut url: Url, values: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let values: Vec<(&str, &str)> = values.collect();
    let kept: Vec<(String, String)> = url.query_pairs().filter(|(k, _)| !values.iter().any(|v| v.0 == k)).map(|(k, v)| (k.into(), v.into())).collect();
    url.query_pairs_mut().clear().extend_pairs(kept).extend_pairs(values);
    url.into()
}

async fn register(State(app): State<Shared>, headers: HeaderMap, body: Body) -> Result<Response> {
    let bad = |error: &str, why: &str| Ok(open(400, &json!({ "error": error, "error_description": why })));
    let ip = visitor::address(&app, &headers).await.map_or_else(|| "unknown".to_owned(), |i| i.to_string());
    if app.attempts.too_many(format!("oauth-register:{ip}"), 30, Duration::from_secs(3600)) {
        return Ok(open(429, &json!({ "error": "too_many_requests", "error_description": "Too many registrations. Try again later." })));
    }
    let data: Value = to_bytes(body, 64 * 1024).await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let uris: Vec<&str> = data["redirect_uris"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let count = data["redirect_uris"].as_array().map_or(0, Vec::len);
    if count == 0 || count > 10 {
        return bad("invalid_client_metadata", "Send 1 to 10 redirect_uris.");
    }
    if uris.len() != count || !uris.iter().all(|u| is_redirect(u)) {
        return bad(
            "invalid_redirect_uri",
            "Each redirect URI must be https, http on localhost, or a known desktop app's scheme (cursor, vscode, windsurf, claude, zed), without a fragment.",
        );
    }
    if data.get("token_endpoint_auth_method").is_some_and(|m| m != "none") {
        return bad("invalid_client_metadata", "Only public apps (token_endpoint_auth_method none, with PKCE) can register.");
    }
    if data["grant_types"].as_array().is_some_and(|g| !g.iter().any(|g| g == "authorization_code")) {
        return bad("invalid_client_metadata", "The app must use the authorization_code grant.");
    }
    let name: String = data["client_name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or("An app").chars().take(60).collect();
    // Apps register each time they connect: those that never did do not pile up.
    sqlx::query(sqlx::AssertSqlSafe(format!("delete from oauth_client where created_at < now() - interval '1 day' and {UNUSED}"))).execute(&app.db).await?;
    let unused: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from oauth_client where {UNUSED}"))).fetch_one(&app.db).await?;
    if unused >= MOST_UNUSED {
        return Ok(open(429, &json!({ "error": "too_many_requests", "error_description": "Too many apps registered without connecting. Try again tomorrow." })));
    }
    let id = format!("mcp_{}", ids::token(22));
    sqlx::query("insert into oauth_client (id, name, redirect_uris) values ($1, $2, $3)").bind(&id).bind(&name).bind(&uris).execute(&app.db).await?;
    Ok(open(
        201,
        &json!({
            "client_id": id, "client_id_issued_at": Utc::now().timestamp(), "client_name": name, "redirect_uris": uris, "grant_types": ["authorization_code"], "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        }),
    ))
}

/* The token */

#[derive(FromRow)]
struct Code {
    client_id: String,
    organization_id: String,
    user_id: String,
    scopes: Vec<String>,
    project_ids: Option<Vec<String>>,
    token_days: Option<i32>,
    redirect_uri: String,
    code_challenge: String,
}

async fn token(State(app): State<Shared>, headers: HeaderMap, body: Body) -> Result<Response> {
    let bytes = to_bytes(body, 16 * 1024).await.unwrap_or_default();
    let is_json = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.contains("application/json"));
    let form: HashMap<String, String> = if is_json {
        let all: HashMap<String, Value> = serde_json::from_slice(&bytes).unwrap_or_default();
        all.into_iter().filter_map(|(k, v)| Some((k, v.as_str()?.to_owned()))).collect()
    } else {
        form_urlencoded::parse(&bytes).into_owned().collect()
    };
    let (status, answer) = exchange(&app, &form).await?;
    Ok(open(status, &answer))
}

async fn exchange(app: &App, form: &HashMap<String, String>) -> Result<(u16, Value)> {
    let fail = |error: &str, why: &str| Ok((400, json!({ "error": error, "error_description": why })));
    let get = |k: &str| form.get(k).map_or("", String::as_str);
    if get("grant_type") != "authorization_code" {
        return fail("unsupported_grant_type", "Only authorization_code is supported.");
    }
    let verifier = get("code_verifier");
    if get("code").is_empty() || verifier.is_empty() || get("client_id").is_empty() {
        return fail("invalid_request", "Send code, code_verifier, client_id and redirect_uri.");
    }
    if !(43..=128).contains(&verifier.len()) || !verifier.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b)) {
        return fail("invalid_request", "The code_verifier must be 43 to 128 characters.");
    }
    // Taken at once: a code works one time, also when two ask together.
    let row: Option<Code> = sqlx::query_as(
        "delete from oauth_code where id = $1 and expires_at > now() returning client_id, organization_id, user_id, scopes, project_ids, token_days, redirect_uri, code_challenge",
    )
    .bind(sha256_hex(get("code")))
    .fetch_optional(&app.db)
    .await?;
    let Some(c) = row else { return fail("invalid_grant", "The code is unknown, used or expired.") };
    if c.client_id != get("client_id") {
        return fail("invalid_grant", "The code was given to another app.");
    }
    if c.redirect_uri != get("redirect_uri") {
        return fail("invalid_grant", "The redirect_uri differs from the one approved.");
    }
    if !same(&URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)), &c.code_challenge) {
        return fail("invalid_grant", "The code_verifier does not match.");
    }
    let name: Option<String> = sqlx::query_scalar("select name from oauth_client where id = $1").bind(&c.client_id).fetch_optional(&app.db).await?;
    let Some(name) = name else { return fail("invalid_client", "The app is no longer registered.") };
    let member: bool =
        sqlx::query_scalar("select exists (select 1 from member where organization_id = $1 and user_id = $2)").bind(&c.organization_id).bind(&c.user_id).fetch_one(&app.db).await?;
    if !member {
        return fail("invalid_grant", "The person who approved is no longer a member.");
    }
    let (token, hash, start) = new_token();
    let ends: Option<DateTime<Utc>> = c.token_days.filter(|d| *d > 0).map(|d| Utc::now() + TimeDelta::days(d.into()));
    sqlx::query("insert into api_token (id, organization_id, user_id, name, token_hash, prefix, scopes, project_ids, expires_at, oauth_client_id) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)")
        .bind(new_id())
        .bind(&c.organization_id)
        .bind(&c.user_id)
        .bind(&name)
        .bind(hash)
        .bind(start)
        .bind(&c.scopes)
        .bind(&c.project_ids)
        .bind(ends)
        .bind(&c.client_id)
        .execute(&app.db)
        .await?;
    let message = format!("Connected {name} (API token \"{name}\", {})", c.scopes.join(", "));
    activity::log(&app.db, Entry { user_id: Some(&c.user_id), organization_id: Some(&c.organization_id), action: "token.created", message, ..Entry::default() }).await;
    let mut out = json!({ "access_token": token, "token_type": "Bearer", "scope": c.scopes.join(" ") });
    if let Some(ends) = ends {
        out["expires_in"] = (ends - Utc::now()).num_seconds().into();
    }
    Ok((200, out))
}

#[cfg(test)]
mod tests {
    #[test]
    fn return_addresses() {
        for good in ["https://claude.ai/cb", "http://localhost:3000/x", "http://127.0.0.1/x", "http://[::1]:1/x", "cursor://anysphere/x", "vscode-insiders://a"] {
            assert!(super::is_redirect(good), "{good}");
        }
        for bad in ["http://evil.test/", "https://a.test/#x", "https://u:p@a.test/", "javascript:alert(1)", "file:///etc/passwd", "no", "data:text/html,x"] {
            assert!(!super::is_redirect(bad), "{bad}");
        }
    }
}
