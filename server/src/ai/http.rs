//! What the agent's page asks for. An answer of the AI arrives through the chat's events.

use std::{sync::LazyLock, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response, sse::Event},
    routing::{get, post},
};
use futures_util::{StreamExt, stream};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::types::Json as Jsonb;
use tokio::sync::broadcast::error::RecvError;

use super::{
    Part,
    chats::{self, Chat, Message, New, Provider, close_calls},
    hub, prompt, run, sees_pictures,
};
use crate::{
    Shared,
    access::{
        permissions::Permission,
        session::{self, Member},
    },
    actions::{self, Call, Failure},
    common::{
        error::{Error, Result},
        ids::new_id,
        sse,
    },
};

/// With pictures. The proxy in front lets 10 MB through.
const MOST_BODY: usize = 9_000_000;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/ai/chats", post(send))
        .route("/api/ai/chats/{id}", post(control))
        .route("/api/ai/chats/{id}/calls/{call}", post(answer))
        .route("/api/ai/chats/{id}/events", get(events))
        .route("/api/ai/chats/{id}/pictures/{picture}", get(picture))
        .layer(DefaultBodyLimit::max(MOST_BODY))
}

fn told(why: impl Into<String>) -> Error {
    Error::Status(StatusCode::BAD_REQUEST, why.into())
}

async fn person(app: &Shared, headers: &HeaderMap) -> Result<Member> {
    let me = session::member(app, headers).await?;
    me.need(Permission::AgentUse)?;
    Ok(me)
}

async fn chat_of(app: &Shared, me: &Member, id: &str) -> Result<Chat> {
    chats::own(&app.db, id, &me.org.id, &me.user.id).await?.ok_or_else(|| told("Chat not found."))
}

type Input<T> = std::result::Result<Json<T>, JsonRejection>;

fn read<T>(input: Input<T>) -> Result<T> {
    input.map(|Json(v)| v).map_err(|e| told(if e.status() == StatusCode::PAYLOAD_TOO_LARGE { "This message is too big." } else { "Invalid input." }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sent {
    chat_id: Option<String>,
    text: String,
    provider_id: String,
    model: String,
    mode: String,
    /// The dashboard page that the person came from, so "this service" means something.
    page: Option<Value>,
    /// The service picked from a command's list, so names that exist twice are no question. The tools check access as always.
    service: Option<String>,
    /// JPEGs in base64.
    #[serde(default)]
    pictures: Vec<String>,
}

/// Sends a message: starts a chat, or goes on with one.
async fn send(State(app): State<Shared>, headers: HeaderMap, input: Input<Sent>) -> Result<Response> {
    static PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/[A-Za-z0-9_\-./]{0,300}$").expect("the pattern is valid"));
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").expect("the pattern is valid"));
    let me = person(&app, &headers).await?;
    let m = read(input)?;
    let text = m.text.trim();
    if text.chars().count() > 200_000 {
        return Err(told("This message is too long."));
    }
    if text.is_empty() && m.pictures.is_empty() {
        return Err(told("Write a message."));
    }
    if !matches!(m.mode.as_str(), "ask" | "read") || m.service.as_ref().is_some_and(|s| !ID.is_match(s)) {
        return Err(told("Invalid input."));
    }
    let page = m.page.as_ref().and_then(Value::as_str).filter(|p| PAGE.is_match(p));
    let provider = Provider::find(&app.db, &me.org.id, &m.provider_id).await?.filter(|p| p.enabled);
    let model = provider.as_ref().and_then(|p| p.models.iter().find(|x| x.id == m.model).map(|x| (sees_pictures(&p.kind, x), x.label.clone())));
    let (sees, label) = model.ok_or_else(|| told("This model is not available. Pick another one."))?;
    if !m.pictures.is_empty() && !sees {
        return Err(told(format!("{label} cannot see pictures. Pick another model.")));
    }
    let pictures = m.pictures.iter().map(|p| chats::read_picture(p)).collect::<Option<Vec<_>>>().ok_or_else(|| told("This picture cannot be read. Try another one."))?;

    let chat_id = if let Some(id) = &m.chat_id {
        let chat = chat_of(&app, &me, id).await?;
        if hub::is_running(&chat.id) {
            return Err(told("The agent is still working. Stop it first, or wait."));
        }
        sqlx::query("update ai_chat set provider_id = $2, model = $3, mode = $4, updated_at = now() where id = $1")
            .bind(&chat.id)
            .bind(&m.provider_id)
            .bind(&m.model)
            .bind(&m.mode)
            .execute(&app.db)
            .await?;
        // A new message instead of a decision: nothing that waited may run later.
        let closed = close_calls(&app, &chat.id, &["pending", "allowed"], "denied", "The person did not allow this. They wrote a new message instead.").await?;
        for x in chats::messages(&app.db, &chat.id).await?.iter().filter(|x| closed.contains(&x.id)) {
            chats::show(&app, x).await?;
        }
        chat.id
    } else {
        let id = new_id();
        sqlx::query("insert into ai_chat (id, organization_id, user_id, title, system, tools, provider_id, model, mode) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)")
            .bind(&id)
            .bind(&me.org.id)
            .bind(&me.user.id)
            .bind(run::first_title(text))
            .bind(&prompt().system)
            .bind(Jsonb(&prompt().tools))
            .bind(&m.provider_id)
            .bind(&m.model)
            .bind(&m.mode)
            .execute(&app.db)
            .await?;
        id
    };
    let raw = json!(format!("{}\n\n{text}", run::context_line(&me.role_name, &m.mode, page, m.service.as_deref())));
    let mut parts = chats::save_pictures(&app, &chat_id, pictures).await?;
    if !text.is_empty() {
        parts.push(Part::Text { text: text.into() });
    }
    let saved = chats::save(&app.db, &app.cipher, &chat_id, New { role: "user", parts: &parts, raw: Some(&raw), by: None }).await?;
    chats::show(&app, &saved).await?;
    run::start(&app, &chat_id, &headers, false);
    let id = chat_id.clone();
    tokio::spawn(async move { run::name(&app, &id).await });
    Ok(Json(json!({ "chatId": chat_id })).into_response())
}

#[derive(Deserialize)]
struct Wish {
    action: String,
}

/// Stop the run, go on after an interruption or an error, or replace the chat so far by a summary.
async fn control(State(app): State<Shared>, Path(id): Path<String>, headers: HeaderMap, input: Input<Wish>) -> Result<Response> {
    let me = person(&app, &headers).await?;
    let wish = read(input)?;
    let chat = chat_of(&app, &me, &id).await?;
    match wish.action.as_str() {
        "stop" => hub::stop(&chat.id),
        "compact" => {
            if hub::is_running(&chat.id) {
                return Err(told("The agent is still working. Stop it first, or wait."));
            }
            if chat.status == "waiting" {
                return Err(told("A change waits for you. Allow it or not first."));
            }
            if chats::messages(&app.db, &chat.id).await?.last().is_some_and(|m| m.role == "summary") {
                return Err(told("This chat is already summarized."));
            }
            run::start(&app, &chat.id, &headers, true);
        }
        "continue" => {
            if !matches!(chat.status(), "interrupted" | "failed") {
                return Err(told("There is nothing to continue."));
            }
            run::start(&app, &chat.id, &headers, false);
        }
        _ => return Err(told("Invalid input.")),
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

#[derive(Deserialize)]
struct Decision {
    allow: bool,
    password: Option<String>,
}

/// Allow, or do not allow, one saved call. The browser sends the decision only: what runs is what Serve saved and showed
/// on the card.
async fn answer(State(app): State<Shared>, Path((id, call_id)): Path<(String, String)>, headers: HeaderMap, input: Input<Decision>) -> Result<Response> {
    let me = person(&app, &headers).await?;
    let said = read(input)?;
    let chat = chat_of(&app, &me, &id).await?;
    let preview: Option<Option<String>> =
        sqlx::query_scalar("select preview from ai_tool_call where id = $1 and chat_id = $2 and status = 'pending'").bind(&call_id).bind(&chat.id).fetch_optional(&app.db).await?;
    let preview = preview.ok_or_else(|| told("This was decided already."))?;
    let preview: Value = preview.map(|p| chats::unseal(&app.cipher, &p)).transpose()?.unwrap_or_default();
    let proven = said.allow && preview["password"] == true;
    if proven {
        let call = Call::new(app.clone(), headers.clone(), vec![]);
        actions::prove(&call, &me.user.id, said.password.as_deref()).await.map_err(|e| match e {
            Failure::Told(why) => told(why),
            other => Error::Internal(other.into()),
        })?;
    }
    // Of two clicks, only the one that finds the call still waiting counts.
    let message: Option<Message> = sqlx::query_as(
        "with decided as (update ai_tool_call set status = $3, confirmed = $4, decided_at = now(), output = coalesce($5, output)
           where id = $1 and chat_id = $2 and status = 'pending' returning message_id)
         select m.* from ai_message m join decided d on d.message_id = m.id",
    )
    .bind(&call_id)
    .bind(&chat.id)
    .bind(if said.allow { "allowed" } else { "denied" })
    .bind(proven)
    .bind((!said.allow).then(|| app.cipher.encrypt("The person did not allow this.")))
    .fetch_optional(&app.db)
    .await?;
    let message = message.ok_or_else(|| told("This was decided already."))?;
    chats::show(&app, &message).await?;
    if run::is_ready(&app, &chat.id).await? {
        run::start(&app, &chat.id, &headers, false);
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

/// The chat as it is, then everything that happens in it. A page that connects again starts from the whole chat.
async fn events(State(app): State<Shared>, Path(id): Path<String>, headers: HeaderMap) -> Result<Response> {
    let me = person(&app, &headers).await?;
    let chat = chat_of(&app, &me, &id).await?;
    // Listens before it reads, so nothing is lost; what came meanwhile follows the chat.
    let mut from = hub::listen(&chat.id);
    let view = chat_of(&app, &me, &id).await?.view(&app).await?;
    let (missed, live) = hub::catch_up(&chat.id, &mut from);
    let first =
        std::iter::once(json!({ "type": "chat", "chat": view })).chain(missed).chain(live.into_iter().map(|(kind, text)| json!({ "type": "live", "kind": kind, "text": text })));
    let first: Vec<Value> = first.collect();
    let rest = stream::unfold(from, async |mut from| match from.recv().await {
        Ok(e) => Some((e, from)),
        // Too slow for what was written: the page connects again and reads the whole chat.
        Err(RecvError::Lagged(_) | RecvError::Closed) => None,
    });
    let all = stream::iter(first).chain(rest).map(|e| Event::default().data(e.to_string()));
    let retry = stream::once(async { Event::default().retry(Duration::from_secs(2)).comment("") });
    Ok(sse::events(retry.chain(all), sse::quiet_ping()))
}

/// A picture of a chat, only for the person who added it.
async fn picture(State(app): State<Shared>, Path((id, picture)): Path<(String, String)>, headers: HeaderMap) -> Result<Response> {
    let me = person(&app, &headers).await?;
    let chat = chat_of(&app, &me, &id).await?;
    let bytes = chats::picture(&app, &chat.id, &picture).await?.ok_or_else(|| Error::not_found("Picture"))?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff"), (header::CACHE_CONTROL, "private, no-store")], bytes).into_response())
}
