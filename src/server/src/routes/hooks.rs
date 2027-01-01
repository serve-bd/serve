//! What git servers and deploy hooks ask for. A signature or a secret in the address says who it is.

use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Query, refused};
use crate::{
    Shared,
    actions::deployments::deploy_tag,
    common::crypto::same,
    dashboard::Service,
    deploy::queue::{self as deploys, New},
    git::{
        Login,
        events::{self, Delivered, Said},
        github::{self, Secret},
        status,
    },
};

/// Git servers send at most 25 MB.
const MOST: usize = 26 * 1024 * 1024;

fn answer((status, body): Delivered) -> Response {
    (StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(body)).into_response()
}

fn failed(e: &anyhow::Error) -> Response {
    tracing::error!("[webhook] {e:#}");
    refused(500, "Something went wrong. Check the server logs for details.")
}

async fn read(body: Body) -> Result<Bytes, Response> {
    to_bytes(body, MOST).await.map_err(|_| refused(413, "Payload too large"))
}

fn parsed(raw: &[u8]) -> Result<Value, Delivered> {
    if raw.is_empty() { Ok(json!({})) } else { serde_json::from_slice(raw).map_err(|_| (400, json!({ "error": "Expected a JSON payload" }))) }
}

/* Of one service */

#[derive(Deserialize)]
pub struct InAddress {
    secret: Option<String>,
}

pub async fn git(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<InAddress>, headers: HeaderMap, body: Body) -> Response {
    let raw = match read(body).await {
        Ok(raw) => raw,
        Err(no) => return no,
    };
    let s = match Service::load(&app.db, &id).await {
        Ok(Some(s)) => s,
        Ok(None) => return refused(404, "Unknown service"),
        Err(e) => return failed(&e.into()),
    };
    if !events::is_signed(&headers, &raw, s.webhook_secret.as_deref().unwrap_or_default(), q.secret.as_deref()) {
        return refused(401, "Invalid signature");
    }
    let handle = async {
        let body = match parsed(&raw) {
            Ok(body) => body,
            Err(no) => return no,
        };
        let done = if let Some((turn, pull)) = events::pull_request(&headers, &body) {
            events::apply_pull_request(&app, &s, turn, &pull).await
        } else {
            match events::push(&headers, &body) {
                Said::Ping => Ok(json!({ "message": "pong" })),
                Said::Nothing => Ok(json!({ "skipped": "Not a push event" })),
                Said::Push(p) => events::apply_push(&app, &s, p).await,
            }
        };
        match done {
            Ok(mut v) => {
                v["ok"] = true.into();
                (200, v)
            }
            Err(e) => {
                tracing::error!("[webhook] {}: {e:#}", s.id);
                (500, json!({ "error": "Something went wrong. Check the server logs for details." }))
            }
        }
    };
    answer(events::once(&format!("service:{id}"), &raw, handle).await)
}

/* Of a GitHub App: for every service that uses it */

pub async fn github(State(app): State<Shared>, Path(id): Path<String>, headers: HeaderMap, body: Body) -> Response {
    let raw = match read(body).await {
        Ok(raw) => raw,
        Err(no) => return no,
    };
    let login = match Login::find(&app, &id).await {
        Ok(Some(l)) if l.provider == "github-app" => l,
        Ok(_) => return refused(404, "Unknown app"),
        Err(e) => return failed(&e.into()),
    };
    let secret = match Secret::read(&app, &login) {
        Ok(s) => s,
        Err(e) => return failed(&e),
    };
    // A setup that did not end has no secret: nobody can sign for it.
    let signed = format!("sha256={}", events::signature(&secret.webhook_secret, &raw));
    let sent = headers.get("x-hub-signature-256").and_then(|v| v.to_str().ok()).unwrap_or_default();
    if secret.webhook_secret.is_empty() || !same(sent, &signed) {
        return refused(401, "Invalid signature");
    }
    let handle = async {
        match github_event(&app, &login, secret, &headers, &raw).await {
            Ok(done) => done,
            Err(e) => {
                tracing::error!("[webhook] GitHub App {id}: {e:#}");
                (500, json!({ "error": "Something went wrong. Check the server logs for details." }))
            }
        }
    };
    answer(events::once(&format!("app:{id}"), &raw, handle).await)
}

/// What one delivery does: GitHub shows the answer under the app's recent deliveries.
async fn github_event(app: &Shared, login: &Login, mut secret: Secret, headers: &HeaderMap, raw: &[u8]) -> anyhow::Result<Delivered> {
    let body = match parsed(raw) {
        Ok(body) => body,
        Err(no) => return Ok(no),
    };
    let fine = |more: Value| {
        let mut v = json!({ "ok": true });
        v.as_object_mut().into_iter().for_each(|o| o.extend(more.as_object().cloned().unwrap_or_default()));
        Ok((200, v))
    };
    let event = headers.get("x-github-event").and_then(|v| v.to_str().ok()).unwrap_or("null");
    match event {
        "ping" => return fine(json!({ "message": "pong" })),
        "installation" => {
            let (action, i) = (body["action"].as_str().unwrap_or_default(), &body["installation"]);
            let id = i["id"].as_i64();
            if action == "deleted" && id.is_some() && secret.installation_id == id {
                secret.installation_id = None;
                secret.save(app, &login.id).await?;
                github::forget_token(&login.id).await;
            } else if action == "created" && secret.installation_id.is_none() {
                secret.installation_id = id;
                if let Some(account) = i["account"]["login"].as_str() {
                    secret.account = Some(account.to_owned());
                }
                secret.save(app, &login.id).await?;
            } else if action == "new_permissions_accepted" && secret.installation_id == id {
                // Tokens from before have the old rights, and what was refused for them is tried again.
                github::forget_token(&login.id).await;
                status::forget_refusals(app, &login.id).await?;
            }
            return fine(json!({}));
        }
        "push" | "pull_request" => {}
        other => return fine(json!({ "skipped": format!("Ignored {other}") })),
    }
    let Some(repository) = body["repository"]["full_name"].as_str().map(str::to_lowercase) else { return fine(json!({ "skipped": "No repository" })) };
    let ids: Vec<(String, String)> = sqlx::query_as(
        "select id, source->>'repository' from service where source->>'credentialId' = $1 and source->>'type' = 'git' and source->>'repository' is not null and parent_service_id is null",
    )
    .bind(&login.id)
    .fetch_all(&app.db)
    .await?;
    let pull = events::pull_request(headers, &body).filter(|_| event == "pull_request");
    let mut results = Vec::new();
    for (id, _) in ids.iter().filter(|(_, url)| github::full_name(url) == repository) {
        let Some(s) = Service::load(&app.db, id).await? else { continue };
        let done = match (&pull, events::push(headers, &body)) {
            (Some((turn, pull)), _) => events::apply_pull_request(app, &s, *turn, pull).await,
            (None, Said::Push(p)) if event == "push" => events::apply_push(app, &s, p).await,
            _ => continue,
        };
        // One that fails is a result of its own: were the whole delivery to fail, sending it again would deploy the
        // others twice.
        let mut r = done.unwrap_or_else(|e| json!({ "error": format!("{e:#}") }));
        r["service"] = json!(id);
        results.push(r);
    }
    fine(json!({ "repository": repository, "results": results }))
}

/* Deploy hooks */

#[derive(Deserialize)]
pub struct Token {
    token: Option<String>,
}

impl Token {
    fn is(self, headers: &HeaderMap, secret: Option<&str>) -> bool {
        let given = self.token.or_else(|| headers.get("x-deploy-token").and_then(|v| v.to_str().ok()).map(str::to_owned)).unwrap_or_default();
        !given.is_empty() && secret.is_some_and(|s| !s.is_empty() && same(&given, s))
    }
}

pub async fn deploy(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<Token>, headers: HeaderMap) -> Response {
    let secret: Option<String> = sqlx::query_scalar("select webhook_secret from service where id = $1").bind(&id).fetch_optional(&app.db).await.ok().flatten();
    if !q.is(&headers, secret.as_deref()) {
        return refused(401, "Invalid deploy hook");
    }
    match deploys::queue(&app, &id, "deploy-hook", New::default()).await {
        Ok(id) => Json(json!({ "ok": true, "deploymentId": id })).into_response(),
        Err(e) => failed(&e.into()),
    }
}

pub async fn deploy_all(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<Token>, headers: HeaderMap) -> Response {
    let secret: Option<String> = sqlx::query_scalar("select deploy_secret from tag where id = $1").bind(&id).fetch_optional(&app.db).await.ok().flatten();
    if !q.is(&headers, secret.as_deref()) {
        return refused(401, "Invalid deploy hook");
    }
    match deploy_tag(&app, &id, "deploy-hook", None).await {
        // Not ok when one was left out, so that a CI job does not say it worked.
        Ok(v) => Json(json!({ "ok": v["skipped"] == json!([]), "deployments": v["queued"], "skipped": v["skipped"] })).into_response(),
        Err(e) => failed(&e),
    }
}
