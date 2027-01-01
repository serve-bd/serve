//! Chats as they are stored, and as the page gets them.

use std::collections::HashMap;

use anyhow::{Context, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, types::Json};

use super::{Model, Part, Tool, hub, providers::Connection, readable::readable, sees_pictures};
use crate::{
    App,
    common::{crypto::Cipher, ids::new_id},
};

pub fn seal(cipher: &Cipher, value: &impl Serialize) -> String {
    cipher.encrypt(&json!(value).to_string())
}

pub fn unseal<T: DeserializeOwned>(cipher: &Cipher, stored: &str) -> anyhow::Result<T> {
    let text = cipher.decrypt(stored).context("A part of the chat cannot be decrypted: SERVE_ENCRYPTION_KEY has changed.")?;
    Ok(serde_json::from_str(&text)?)
}

#[derive(Debug, Clone, FromRow)]
pub struct Chat {
    pub id: String,
    pub organization_id: String,
    pub user_id: String,
    pub title: String,
    pub mode: String,
    pub provider_id: Option<String>,
    pub model: String,
    pub system: String,
    pub tools: Json<Vec<Tool>>,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Message {
    pub id: String,
    pub chat_id: String,
    pub role: String,
    pub content: String,
    pub raw: Option<String>,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Called {
    pub id: String,
    pub message_id: String,
    pub call_id: String,
    pub name: String,
    pub input: String,
    pub preview: Option<String>,
    pub status: String,
    pub confirmed: bool,
    pub output: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Provider {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub base_url: Option<String>,
    pub allow_private: bool,
    pub api_key: Option<String>,
    pub enabled: bool,
    pub models: Json<Vec<Model>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Provider {
    pub fn connection(&self, cipher: &Cipher) -> Connection {
        Connection { kind: self.kind.clone(), api_key: self.api_key.as_deref().and_then(|k| cipher.decrypt(k)), base_url: self.base_url.clone(), allow_private: self.allow_private }
    }

    pub async fn all(db: &PgPool, organization_id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as("select * from ai_provider where organization_id = $1 order by created_at").bind(organization_id).fetch_all(db).await
    }

    pub async fn find(db: &PgPool, organization_id: &str, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as("select * from ai_provider where id = $1 and organization_id = $2").bind(id).bind(organization_id).fetch_optional(db).await
    }
}

#[derive(Debug, Default, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub monthly_limit: Option<f64>,
}

impl Settings {
    pub async fn of(db: &PgPool, organization_id: &str) -> sqlx::Result<Self> {
        let row = sqlx::query_as("select provider_id, model, monthly_limit from ai_settings where organization_id = $1").bind(organization_id).fetch_optional(db).await?;
        Ok(row.unwrap_or_default())
    }
}

/// A chat, only for the person who wrote it, in the organization that it belongs to.
pub async fn own(db: &PgPool, id: &str, organization_id: &str, user_id: &str) -> sqlx::Result<Option<Chat>> {
    sqlx::query_as("select * from ai_chat where id = $1 and organization_id = $2 and user_id = $3").bind(id).bind(organization_id).bind(user_id).fetch_optional(db).await
}

pub async fn find(db: &PgPool, id: &str) -> sqlx::Result<Option<Chat>> {
    sqlx::query_as("select * from ai_chat where id = $1").bind(id).fetch_optional(db).await
}

pub async fn list(db: &PgPool, organization_id: &str, user_id: &str) -> sqlx::Result<Value> {
    let rows: Vec<(String, String, DateTime<Utc>)> =
        sqlx::query_as("select id, title, updated_at from ai_chat where organization_id = $1 and user_id = $2 order by updated_at desc limit 200")
            .bind(organization_id)
            .bind(user_id)
            .fetch_all(db)
            .await?;
    Ok(rows.into_iter().map(|(id, title, at)| json!({ "id": id, "title": title, "updatedAt": time(at) })).collect())
}

fn time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub async fn messages(db: &PgPool, chat_id: &str) -> sqlx::Result<Vec<Message>> {
    sqlx::query_as("select * from ai_message where chat_id = $1 order by seq").bind(chat_id).fetch_all(db).await
}

/// The tool calls of a chat, each message's in their order.
pub async fn calls(db: &PgPool, chat_id: &str) -> sqlx::Result<Vec<Called>> {
    sqlx::query_as("select c.* from ai_tool_call c join ai_message m on m.id = c.message_id where c.chat_id = $1 order by m.seq, c.position").bind(chat_id).fetch_all(db).await
}

/// The page gets the start of a tool's answer: enough to check it.
const SHOWN: usize = 4000;

impl Called {
    fn view(&self, cipher: &Cipher) -> Value {
        let preview: Value = self.preview.as_deref().and_then(|p| unseal(cipher, p).ok()).unwrap_or_default();
        let is_change = self.status == "done" && preview["request"].as_str().is_some_and(|r| !r.starts_with("GET "));
        let mut output = self.output.as_deref().and_then(|o| cipher.decrypt(o)).filter(|o| !o.is_empty()).and_then(|o| readable(&o, is_change));
        if let Some(o) = &mut output
            && let Some((at, _)) = o.char_indices().nth(SHOWN)
        {
            o.truncate(at);
            o.push_str("\n…");
        }
        json!({ "id": self.id, "name": self.name, "status": self.status, "preview": preview, "output": output })
    }
}

impl Message {
    pub fn parts(&self, cipher: &Cipher) -> anyhow::Result<Vec<Part>> {
        unseal(cipher, &self.content)
    }

    /// `calls`: of the whole chat. What a call has in it is on its card, not here.
    pub fn view(&self, cipher: &Cipher, calls: &[Called]) -> anyhow::Result<Value> {
        let mut parts = self.parts(cipher)?;
        for p in &mut parts {
            if let Part::ToolCall { input, .. } = p {
                *input = json!({});
            }
        }
        let calls: Vec<Value> = calls.iter().filter(|c| c.message_id == self.id).map(|c| c.view(cipher)).collect();
        Ok(json!({ "id": self.id, "role": self.role, "parts": parts, "calls": calls, "createdAt": time(self.created_at) }))
    }
}

impl Chat {
    /// One that is saved as running and that no run works on: Serve stopped in the middle.
    pub fn status(&self) -> &str {
        if self.status == "running" && !hub::is_running(&self.id) { "interrupted" } else { &self.status }
    }

    pub async fn view(&self, app: &App) -> anyhow::Result<Value> {
        let (messages, calls, (tokens, cost)) = tokio::try_join!(messages(&app.db, &self.id), calls(&app.db, &self.id), used(&app.db, &self.id))?;
        let messages = messages.iter().map(|m| m.view(&app.cipher, &calls)).collect::<anyhow::Result<Vec<_>>>()?;
        Ok(json!({
            "id": self.id, "title": self.title, "mode": self.mode, "providerId": self.provider_id, "model": self.model,
            "status": self.status(), "error": self.error, "messages": messages, "tokens": tokens, "cost": cost,
        }))
    }
}

/// Tokens and dollars of one chat. The cost is None when no request of it had a price.
pub async fn used(db: &PgPool, chat_id: &str) -> sqlx::Result<(i64, Option<f64>)> {
    sqlx::query_as("select coalesce(sum(input_tokens::bigint + cached_tokens + cache_write_tokens + output_tokens), 0)::bigint, sum(cost) from ai_usage where chat_id = $1")
        .bind(chat_id)
        .fetch_one(db)
        .await
}

/// Tells open pages that a message is new or has changed.
pub async fn show(app: &App, message: &Message) -> anyhow::Result<()> {
    let calls: Vec<Called> = sqlx::query_as("select * from ai_tool_call where message_id = $1 order by position").bind(&message.id).fetch_all(&app.db).await?;
    hub::emit(&message.chat_id, json!({ "type": "message", "message": message.view(&app.cipher, &calls)? }));
    Ok(())
}

/// A message to save. `raw`: the provider's own answer, or what the AI reads in place of the person's text.
pub struct New<'a> {
    pub role: &'a str,
    pub parts: &'a [Part],
    pub raw: Option<&'a Value>,
    pub by: Option<(&'a str, &'a str)>,
}

pub async fn save(db: impl sqlx::PgExecutor<'_>, cipher: &Cipher, chat_id: &str, m: New<'_>) -> sqlx::Result<Message> {
    sqlx::query_as("insert into ai_message (id, chat_id, role, content, raw, provider_id, model) values ($1, $2, $3, $4, $5, $6, $7) returning *")
        .bind(new_id())
        .bind(chat_id)
        .bind(m.role)
        .bind(seal(cipher, &m.parts))
        .bind(m.raw.map(|r| seal(cipher, r)))
        .bind(m.by.map(|b| b.0))
        .bind(m.by.map(|b| b.1))
        .fetch_one(db)
        .await
}

/// Closes what a finished or replaced turn left open, so each tool call that the AI made has an answer. Gives the ids
/// of their messages.
pub async fn close_calls(app: &App, chat_id: &str, from: &[&str], to: &str, output: &str) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("update ai_tool_call set status = $3, output = $4, decided_at = coalesce(decided_at, now()) where chat_id = $1 and status = any($2) returning message_id")
        .bind(chat_id)
        .bind(from)
        .bind(to)
        .bind(app.cipher.encrypt(output))
        .fetch_all(&app.db)
        .await
}

/// The models that people can pick, and the one that a new chat starts with.
pub async fn choices(db: &PgPool, organization_id: &str) -> sqlx::Result<(Value, Value)> {
    let (providers, settings) = tokio::try_join!(Provider::all(db, organization_id), Settings::of(db, organization_id))?;
    let offered: Vec<&Provider> = providers.iter().filter(|p| p.enabled && !p.models.is_empty()).collect();
    let set = offered
        .iter()
        .find(|p| settings.provider_id.as_deref() == Some(&p.id))
        .and_then(|p| p.models.iter().find(|m| settings.model.as_deref() == Some(&m.id)).map(|m| (&p.id, &m.id)))
        .or_else(|| offered.first().map(|p| (&p.id, &p.models[0].id)));
    let choices = offered
        .iter()
        .map(|p| {
            let models: Vec<Value> = p.models.iter().map(|m| json!({ "id": m.id, "label": m.label, "images": sees_pictures(&p.kind, m) })).collect();
            json!({ "providerId": p.id, "providerName": p.name, "models": models })
        })
        .collect();
    Ok((choices, set.map_or(Value::Null, |(p, m)| json!({ "providerId": p, "model": m }))))
}

/* Pictures */

/// What one request to an AI may have with it: providers refuse more bytes, or make many pictures smaller.
const MOST_PICTURES: usize = 20;
const MOST_CHARACTERS: usize = 20_000_000;

/// The browser sends JPEG only, whatever the person picked: anything else is refused.
pub fn read_picture(base64: &str) -> Option<String> {
    let bytes = STANDARD.decode(base64).ok()?;
    (bytes.len() > 3 && bytes.starts_with(&[0xff, 0xd8, 0xff])).then(|| STANDARD.encode(bytes))
}

pub async fn save_pictures(app: &App, chat_id: &str, pictures: Vec<String>) -> sqlx::Result<Vec<Part>> {
    let mut parts = Vec::new();
    for data in pictures {
        let id = new_id();
        sqlx::query("insert into ai_picture (id, chat_id, data) values ($1, $2, $3)").bind(&id).bind(chat_id).bind(app.cipher.encrypt(&data)).execute(&app.db).await?;
        parts.push(Part::Image { id });
    }
    Ok(parts)
}

pub async fn picture(app: &App, chat_id: &str, id: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let stored: Option<String> = sqlx::query_scalar("select data from ai_picture where id = $1 and chat_id = $2").bind(id).bind(chat_id).fetch_optional(&app.db).await?;
    let Some(stored) = stored else { return Ok(None) };
    let data = app.cipher.decrypt(&stored).ok_or_else(|| anyhow!("The picture cannot be decrypted."))?;
    Ok(Some(STANDARD.decode(data)?))
}

/// The pictures that go with a request, by id: the newest ones that fit.
pub async fn pictures(app: &App, chat_id: &str, ids: &[String]) -> sqlx::Result<HashMap<String, String>> {
    let newest: Vec<&String> = ids.iter().rev().take(MOST_PICTURES).collect();
    if newest.is_empty() {
        return Ok(HashMap::new());
    }
    let mut rows: HashMap<String, String> = sqlx::query_as::<_, (String, String)>("select id, data from ai_picture where chat_id = $1 and id = any($2)")
        .bind(chat_id)
        .bind(&newest)
        .fetch_all(&app.db)
        .await?
        .into_iter()
        .collect();
    let (mut out, mut size) = (HashMap::new(), 0);
    for id in newest {
        let Some(data) = rows.remove(id).and_then(|d| app.cipher.decrypt(&d)) else { continue };
        size += data.len();
        if size > MOST_CHARACTERS {
            break;
        }
        out.insert(id.clone(), data);
    }
    Ok(out)
}
