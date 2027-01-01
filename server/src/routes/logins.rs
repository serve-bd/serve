//! Sign-ins without a browser: the CLI, and CI jobs.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::SecondsFormat;
use serde_json::{Value, json};

use super::refused;
use crate::{
    Shared,
    access::{
        ci_login::{self, Refused},
        cli_login::{self, EVERY, LASTS},
        visitor,
    },
    common::{crypto::sha256_hex, error::Result, settings},
};

const NO_STORE: [(header::HeaderName, &str); 1] = [(header::CACHE_CONTROL, "no-store")];

async fn ip_of(app: &Shared, headers: &HeaderMap) -> Option<String> {
    visitor::address(app, headers).await.map(|ip| ip.to_string())
}

async fn small(body: Body) -> Value {
    to_bytes(body, 4096).await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/* The CLI */

pub async fn start(State(app): State<Shared>, headers: HeaderMap, body: Body) -> Result<Response> {
    let ip = ip_of(&app, &headers).await;
    let rate = app.limits.take(&format!("cli-login:{}", ip.as_deref().unwrap_or("unknown")), 10);
    if !rate.allowed {
        return Ok((rate.headers, refused(429, "Too many sign-ins from this address. Try again in a minute.")).into_response());
    }
    let b = small(body).await;
    let Some((device, code)) = cli_login::start(&app, b["client"].as_str().unwrap_or_default(), b["version"].as_str(), ip).await? else {
        return Ok(([(header::RETRY_AFTER, "60")], refused(429, "Too many sign-ins are waiting on this Serve instance. Try again in a few minutes.")).into_response());
    };
    let base = settings::public_base_url(&app.db).await?;
    let page = format!("{}/cli/login?code={code}", base.trim_end_matches('/'));
    Ok((StatusCode::CREATED, NO_STORE, Json(json!({ "deviceCode": device, "userCode": code, "verifyUrl": page, "interval": EVERY, "expiresIn": LASTS }))).into_response())
}

/// The CLI asks every two seconds whether someone agreed. The token comes once.
pub async fn poll(State(app): State<Shared>, headers: HeaderMap, body: Body) -> Result<Response> {
    /// When each sign-in that waits was asked about last.
    static LAST: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
    let slow_down = || {
        let why = json!({ "status": "slow_down", "error": format!("Poll at most every {EVERY} seconds."), "interval": EVERY });
        Ok((StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, EVERY.to_string())], Json(why)).into_response())
    };
    let gone = || Ok((StatusCode::GONE, Json(json!({ "status": "expired", "error": "Unknown, used or expired sign-in. Run serve login again." }))).into_response());
    let ip = ip_of(&app, &headers).await;
    if !app.limits.take(&format!("cli-poll:{}", ip.as_deref().unwrap_or("unknown")), 120).allowed {
        return slow_down();
    }
    let b = small(body).await;
    let Some(code) = b["deviceCode"].as_str().filter(|c| !c.is_empty() && c.len() <= 200) else { return gone() };
    let key = sha256_hex(code);
    {
        let mut last = LAST.lock().expect("nothing panics while it is held");
        last.retain(|_, at| at.elapsed() < Duration::from_secs(15 * 60));
        if last.get(&key).is_some_and(|at| at.elapsed() < Duration::from_millis(1500)) {
            return slow_down();
        }
    }
    let found = cli_login::poll(&app, code).await?;
    let mut last = LAST.lock().expect("nothing panics while it is held");
    // Only those that wait are kept, so made-up ones do not fill the memory.
    match &found {
        Some(("pending", _)) => drop(last.insert(key, Instant::now())),
        _ => drop(last.remove(&key)),
    }
    let status = match &found {
        Some(("pending", _)) => StatusCode::ACCEPTED,
        Some(("approved", _)) => StatusCode::OK,
        Some(("denied", _)) => StatusCode::FORBIDDEN,
        _ => return gone(),
    };
    Ok((status, NO_STORE, Json(found.map(|f| f.1))).into_response())
}

/* CI jobs */

/// The token as plain text, for a variable of a shell, or as JSON for one that asks for it.
pub async fn ci(State(app): State<Shared>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let text = |k: header::HeaderName| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let as_json = text(header::ACCEPT).contains("application/json");
    let no = |status: u16, why: &str| {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::UNAUTHORIZED);
        if as_json { (status, NO_STORE, Json(json!({ "error": why }))).into_response() } else { (status, NO_STORE, format!("{why}\n")).into_response() }
    };
    let ip = ip_of(&app, &headers).await;
    for key in [format!("ci-login:{id}"), format!("ci-login-ip:{}", ip.as_deref().unwrap_or("unknown"))] {
        let rate = app.limits.take(&key, 60);
        if !rate.allowed {
            return (rate.headers, no(429, "Too many sign-ins. Try again in a minute.")).into_response();
        }
    }
    if !settings::api(&app.db).await.is_ok_and(|a| a.enabled) {
        return no(503, "The API is turned off on this Serve instance.");
    }
    let auth = text(header::AUTHORIZATION);
    let token = auth.split_once(' ').filter(|(kind, _)| kind.eq_ignore_ascii_case("bearer")).map(|(_, t)| t.trim()).filter(|t| !t.is_empty());
    let Some(token) = token else {
        return no(401, "Send the job's identity token as a Bearer Authorization header. It was empty: may the job ask for one (GitHub: permissions, id-token: write)?");
    };
    match ci_login::login(&app, &id, token, ip).await {
        Ok((token, _)) if !as_json => (NO_STORE, token).into_response(),
        Ok((token, ends)) => (NO_STORE, Json(json!({ "token": token, "expiresAt": ends.to_rfc3339_opts(SecondsFormat::Millis, true) }))).into_response(),
        Err(Refused::Said(status, why)) => no(status, &why),
        Err(Refused::Internal(e)) => {
            tracing::error!("[ci-login] {e:#}");
            no(500, "Something went wrong. Check the server logs for details.")
        }
    }
}
