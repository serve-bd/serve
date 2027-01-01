//! The AI companies: Anthropic's Messages, OpenAI's Responses, and the chat API that DeepSeek, Ollama, OpenRouter and
//! others share. Each turns Serve's own form of a conversation into theirs, and reads the answer as it is written.

use std::time::Duration;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use rand::Rng;
use reqwest::{Method, RequestBuilder, Response, Url};
use serde_json::{Map, Value, json};

use super::{Model, Part, Tokens, Tool, describe};
use crate::common::{ids::new_id, net};

/// How to reach an AI company.
#[derive(Debug, Clone)]
pub struct Connection {
    pub kind: String,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    /// Only when a Root admin saved the address: requests may go to private addresses.
    pub allow_private: bool,
}

pub struct ToolAnswer {
    pub call_id: String,
    pub output: String,
    pub is_error: bool,
}

/// The conversation in Serve's own form.
pub enum Turn {
    /// `images`: JPEGs in base64.
    User {
        text: String,
        images: Vec<String>,
    },
    /// `raw`: the provider's own answer, only when the same provider and model gets it back.
    Assistant {
        parts: Vec<Part>,
        raw: Option<Value>,
    },
    Tool {
        answers: Vec<ToolAnswer>,
    },
}

pub struct Ask<'a> {
    pub model: &'a Model,
    pub system: &'a str,
    pub tools: &'a [Tool],
    pub turns: &'a [Turn],
    /// Groups the requests of one chat, for providers that place their cache by it.
    pub chat_id: &'a str,
}

/// Why the AI stopped. Tools run on `Tools` only: in each other case a tool call in the answer can be cut off or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    End,
    Tools,
    Length,
    Refusal,
    Context,
}

#[derive(Debug)]
pub struct Answer {
    pub parts: Vec<Part>,
    pub raw: Value,
    pub usage: Tokens,
    pub stop: Stop,
}

/// Gets text as it is written: "text", or "note" for what the AI says between steps.
pub type Live<'a> = &'a mut (dyn FnMut(&'static str, &str) + Send);

#[derive(Debug, thiserror::Error)]
pub enum Trouble {
    #[error("{message}")]
    Status { status: u16, message: String },
    /// Nobody answered. It says why only when that is for the person to know.
    #[error("the address cannot be reached")]
    Reach(Option<String>),
    #[error("{0}")]
    Said(String),
}

type Result<T> = std::result::Result<T, Trouble>;

fn said(why: impl Into<String>) -> Trouble {
    Trouble::Said(why.into())
}

impl Trouble {
    /// In plain words. `name`: the connection that it came from.
    pub fn explain(&self, name: &str) -> String {
        let (status, text) = match self {
            Self::Reach(Some(why)) => return why.clone(),
            Self::Reach(None) => return format!("Serve could not reach {name}. Check the address and the connection."),
            Self::Said(why) => return why.chars().take(400).collect(),
            Self::Status { status, message } => (*status, message.chars().take(400).collect::<String>()),
        };
        let lower = text.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
        let no_credit = ["balance", "quota", "credits"].iter().any(|w| lower.contains(&format!("insufficient {w}")) || lower.contains(&format!("insufficient_{w}")));
        if status == 402 || no_credit || has(&["credit balance", "billing"]) {
            return format!("{name} says there is no credit left. Add credit in your account there.");
        }
        match status {
            401 => format!("{name} does not accept the API key. Check it in Integrations → AI providers."),
            403 => format!("The API key of {name} may not do this: {text}"),
            404 => format!("{name} does not know this model or address: {text}"),
            _ if status == 413 || has(&["context length", "context window", "too long", "maximum context", "too many tokens"]) => {
                "This chat is too long for the model. Start a new chat.".into()
            }
            429 => format!("{name} says there are too many requests now. Wait a minute, then continue."),
            500.. => format!("{name} has a problem right now. Wait a minute, then continue."),
            _ => format!("{name} refused the request: {text}"),
        }
    }
}

/* Asking */

/// A try that fails for a reason that passes is made again, this many times.
const MORE_TRIES: u32 = 2;
/// An answer that is not read as it comes, like a list of models.
const MOST_READ: usize = 32 << 20;

impl Connection {
    fn base(&self) -> &str {
        self.base_url.as_deref().unwrap_or(match self.kind.as_str() {
            "anthropic" => "https://api.anthropic.com",
            "openai" => "https://api.openai.com/v1",
            _ => "https://api.deepseek.com",
        })
    }

    /// A request with the key in it. It does not follow a redirect: that could lead to a private address, with the key.
    fn request(&self, method: Method, url: &str) -> Result<RequestBuilder> {
        let url = Url::parse(url).map_err(|_| said("The address is not valid."))?;
        if !self.allow_private && url.host_str().and_then(|h| h.trim_matches(['[', ']']).parse().ok()).is_some_and(net::is_private) {
            return Err(Trouble::Reach(Some("That address points at a private network.".into())));
        }
        let http = net::patient_client(self.allow_private).map_err(|e| said(e.to_string()))?;
        let ask = http.request(method, url);
        let key = self.api_key.as_deref().unwrap_or_default();
        Ok(match self.kind.as_str() {
            "anthropic" => ask.header("x-api-key", key).header("anthropic-version", "2026-10-21"),
            _ if key.is_empty() => ask,
            _ => ask.bearer_auth(key),
        })
    }

    async fn send(&self, ask: RequestBuilder) -> Result<Response> {
        for tries in 0.. {
            let again = ask.try_clone().filter(|_| tries < MORE_TRIES);
            let (trouble, wait) = match ask.try_clone().ok_or_else(|| said("The request cannot be sent."))?.send().await {
                Ok(res) if res.status().is_success() => return Ok(res),
                Ok(res) if res.status().is_redirection() => {
                    return Err(Trouble::Reach(Some("The address answers with a redirect. Enter the address it leads to.".into())));
                }
                Ok(res) => {
                    let status = res.status().as_u16();
                    let header = |name: &str| res.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
                    let passes = header("x-should-retry").map_or(matches!(status, 408 | 409 | 429 | 500..), |v| v == "true");
                    let wait = header("retry-after").and_then(|v| v.parse::<f64>().ok()).filter(|s| (0.0..=60.0).contains(s));
                    let body = net::read(res, 1 << 20).await.unwrap_or_default();
                    let trouble = Trouble::Status { status, message: told_by(&body, status) };
                    if !passes {
                        return Err(trouble);
                    }
                    (trouble, wait)
                }
                Err(e) => {
                    let why = net::reason(&e);
                    if why.contains("private network") {
                        return Err(Trouble::Reach(Some(why)));
                    }
                    (Trouble::Reach(None), None)
                }
            };
            if again.is_none() {
                return Err(trouble);
            }
            let wait = wait.unwrap_or_else(|| 0.5 * f64::from(2_u32.pow(tries)) * rand::rng().random_range(0.75..1.0));
            tokio::time::sleep(Duration::from_secs_f64(wait)).await;
        }
        unreachable!("the last try ends it")
    }

    async fn get(&self, url: &str) -> Result<Value> {
        let res = self.send(self.request(Method::GET, url)?).await?;
        let body = net::read(res, MOST_READ).await.map_err(|e| said(e.to_string()))?;
        serde_json::from_slice(&body).map_err(|_| said("The address did not answer with JSON. Is it the address of an AI's API?"))
    }

    /// Sends a body and hands on each event of the answer.
    async fn stream(&self, ask: RequestBuilder, body: &Value, mut each: impl FnMut(Value) -> Result<()>) -> Result<()> {
        let res = self.send(ask.json(body)).await?;
        // The reader of events panics on a byte order mark in front (RUSTSEC-2026-0733).
        let mut is_first = true;
        let parts = res.bytes_stream().map(move |part| {
            let is_first = std::mem::take(&mut is_first);
            part.map(|p| if is_first && p.starts_with(b"\xEF\xBB\xBF") { p.slice(3..) } else { p })
        });
        let mut events = parts.eventsource();
        while let Some(e) = events.next().await {
            let e = e.map_err(|_| said("The connection to the AI ended before the answer was complete."))?;
            if e.data.is_empty() || e.data.trim() == "[DONE]" {
                continue;
            }
            each(serde_json::from_str(&e.data).map_err(|_| said("The AI sent an answer that Serve cannot read."))?)?;
        }
        Ok(())
    }

    /// The models that the key can use. It costs nothing: also the test of a key.
    pub async fn models(&self) -> Result<Vec<Model>> {
        match self.kind.as_str() {
            "anthropic" => anthropic::models(self).await,
            "openai" => openai::models(self).await,
            _ => compatible::models(self).await,
        }
    }

    pub async fn ask(&self, a: Ask<'_>, live: Live<'_>) -> Result<Answer> {
        match self.kind.as_str() {
            "anthropic" => anthropic::ask(self, a, live).await,
            "openai" => openai::ask(self, a, live).await,
            _ => compatible::ask(self, a, live).await,
        }
    }
}

/// What an error's body says.
fn told_by(body: &[u8], status: u16) -> String {
    let text = String::from_utf8_lossy(body);
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let told = [&v["error"]["message"], &v["message"], &v["error"]].into_iter().find_map(Value::as_str).unwrap_or(&text);
    let code = [&v["error"]["code"], &v["error"]["type"]].into_iter().find_map(Value::as_str).map(|c| format!(" ({c})")).unwrap_or_default();
    format!("{status} {}{code}", told.trim())
}

/// What a tool call has in it when the AI wrote broken JSON: no tool takes it, so the AI gets an error and tries again.
pub const BROKEN: &str = "INVALID_JSON";

fn read_input(json: &str) -> Value {
    match serde_json::from_str::<Value>(json) {
        Ok(v) if v.is_object() => v,
        _ if json.trim().is_empty() => json!({}),
        _ => json!({ BROKEN: json.chars().take(2000).collect::<String>() }),
    }
}

fn number(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

fn or_empty(text: &str) -> &str {
    if text.is_empty() { "(empty)" } else { text }
}

/// Adds to a text inside JSON.
fn push(at: &mut Value, more: &Value) {
    let Some(more) = more.as_str() else { return };
    match at {
        Value::String(s) => s.push_str(more),
        _ => *at = more.into(),
    }
}

mod anthropic {
    use super::{Answer, Ask, BROKEN, Connection, Live, Map, Method, Model, Part, Result, Stop, Tokens, Turn, Value, describe, json, number, or_empty, push, read_input, said};

    /// Models that return their notes between steps as thinking blocks of their own.
    fn gives_notes(id: &str) -> bool {
        let Some(name) = id.strip_prefix("claude-") else { return false };
        let later = |family: &str| name.strip_prefix(family).is_some_and(|v| v.starts_with(|c: char| ('5'..='9').contains(&c)));
        name.starts_with("fable-5") || name.starts_with("mythos-5") || later("opus-5-") || later("sonnet-5-")
    }

    pub fn messages(turns: &[Turn]) -> Vec<Value> {
        turns
            .iter()
            .filter_map(|t| match t {
                Turn::User { text, images } if images.is_empty() => Some(json!({ "role": "user", "content": text })),
                Turn::User { text, images } => {
                    let mut content: Vec<Value> =
                        images.iter().map(|data| json!({ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": data } })).collect();
                    content.push(json!({ "type": "text", "text": text }));
                    Some(json!({ "role": "user", "content": content }))
                }
                Turn::Tool { answers } => {
                    let content: Vec<Value> =
                        answers.iter().map(|a| json!({ "type": "tool_result", "tool_use_id": a.call_id, "content": or_empty(&a.output), "is_error": a.is_error })).collect();
                    Some(json!({ "role": "user", "content": content }))
                }
                Turn::Assistant { raw: Some(raw), .. } if raw.as_array().is_some_and(|r| !r.is_empty()) => Some(json!({ "role": "assistant", "content": raw })),
                Turn::Assistant { parts, .. } => {
                    let content: Vec<Value> = parts
                        .iter()
                        .filter_map(|p| match p {
                            Part::ToolCall { id, name, input } => Some(json!({ "type": "tool_use", "id": id, "name": name, "input": input })),
                            Part::Text { text } | Part::Note { text } if !text.trim().is_empty() => Some(json!({ "type": "text", "text": text })),
                            _ => None,
                        })
                        .collect();
                    (!content.is_empty()).then(|| json!({ "role": "assistant", "content": content }))
                }
            })
            .collect()
    }

    pub async fn models(c: &Connection) -> Result<Vec<Model>> {
        let (mut out, mut after) = (Vec::new(), String::new());
        loop {
            let page = c.get(&format!("{}/v1/models?limit=100{after}", c.base())).await?;
            for m in page["data"].as_array().into_iter().flatten() {
                let can = &m["capabilities"];
                out.push(describe(
                    "anthropic",
                    Model {
                        id: m["id"].as_str().unwrap_or_default().into(),
                        label: m["display_name"].as_str().unwrap_or_default().into(),
                        context: number(&m["max_input_tokens"]),
                        max_output: m["max_tokens"].as_u64(),
                        adaptive: Some(can["thinking"]["types"]["adaptive"]["supported"] == true),
                        effort: Some(can["effort"]["supported"] == true),
                        images: can["image_input"]["supported"].as_bool(),
                        price: None,
                    },
                ));
            }
            match page["last_id"].as_str().filter(|_| page["has_more"] == true) {
                Some(last) => after = format!("&after_id={}", crate::common::net::component(last)),
                None => return Ok(out),
            }
        }
    }

    /// The answer as it grows: what the events of the stream say.
    #[derive(Default)]
    struct Message {
        content: Vec<Map<String, Value>>,
        /// The arguments of each tool call, as text until the block ends.
        typed: Vec<String>,
        usage: Map<String, Value>,
        stop: Option<String>,
        is_done: bool,
    }

    impl Message {
        fn take(&mut self, e: Value, notes: bool, live: Live<'_>) -> Result<()> {
            let at = usize::try_from(number(&e["index"])).unwrap_or(usize::MAX);
            match e["type"].as_str().unwrap_or_default() {
                "message_start" => self.usage = e["message"]["usage"].as_object().cloned().unwrap_or_default(),
                "content_block_start" => {
                    self.content.push(e["content_block"].as_object().cloned().unwrap_or_default());
                    self.typed.push(String::new());
                }
                "content_block_delta" => {
                    let (Some(block), Some(typed)) = (self.content.get_mut(at), self.typed.get_mut(at)) else { return Ok(()) };
                    let d = &e["delta"];
                    match d["type"].as_str().unwrap_or_default() {
                        "text_delta" => {
                            push(block.entry("text").or_insert(Value::Null), &d["text"]);
                            live("text", d["text"].as_str().unwrap_or_default());
                        }
                        "thinking_delta" => {
                            push(block.entry("thinking").or_insert(Value::Null), &d["thinking"]);
                            if notes {
                                live("note", d["thinking"].as_str().unwrap_or_default());
                            }
                        }
                        "signature_delta" => {
                            block.insert("signature".into(), d["signature"].clone());
                        }
                        "input_json_delta" => typed.push_str(d["partial_json"].as_str().unwrap_or_default()),
                        "citations_delta" => {
                            if let Value::Array(all) = block.entry("citations").or_insert_with(|| json!([])) {
                                all.push(d["citation"].clone());
                            }
                        }
                        _ => {}
                    }
                }
                "content_block_stop" if at < self.content.len() => {
                    // A block that was cut off does not go back to the AI.
                    if e["incomplete"] == true {
                        self.content.remove(at);
                        self.typed.remove(at);
                    } else if !self.typed[at].is_empty() {
                        self.content[at].insert("input".into(), read_input(&self.typed[at]));
                    }
                }
                "message_delta" => {
                    self.stop = e["delta"]["stop_reason"].as_str().map(str::to_owned).or(self.stop.take());
                    self.usage.extend(e["usage"].as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())));
                }
                "message_stop" => self.is_done = true,
                "error" => return Err(said(e["error"]["message"].as_str().unwrap_or("The AI could not finish the answer."))),
                _ => {}
            }
            Ok(())
        }

        fn answer(self, notes: bool) -> Result<Answer> {
            if !self.is_done {
                return Err(said("The connection to the AI ended before the answer was complete."));
            }
            let text = |b: &Map<String, Value>, k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
            let parts = self
                .content
                .iter()
                .filter_map(|b| match text(b, "type").as_str() {
                    "text" => Some(text(b, "text")).filter(|t| !t.is_empty()).map(|text| Part::Text { text }),
                    "thinking" if notes => Some(text(b, "thinking")).filter(|t| !t.is_empty()).map(|text| Part::Note { text }),
                    "tool_use" => {
                        let input = b.get("input").cloned().unwrap_or_default();
                        let input = if input.is_object() { input } else { json!({ BROKEN: input.to_string() }) };
                        Some(Part::ToolCall { id: text(b, "id"), name: text(b, "name"), input })
                    }
                    _ => None,
                })
                .collect();
            let n = |k: &str| self.usage.get(k).map_or(0, number);
            Ok(Answer {
                parts,
                raw: self.content.into_iter().map(Value::Object).collect(),
                usage: Tokens { input: n("input_tokens"), cached: n("cache_read_input_tokens"), cache_write: n("cache_creation_input_tokens"), output: n("output_tokens") },
                stop: match self.stop.as_deref() {
                    Some("tool_use") => Stop::Tools,
                    Some("max_tokens") => Stop::Length,
                    Some("refusal" | "schema_enforcement_failed") => Stop::Refusal,
                    Some("model_context_window_exceeded") => Stop::Context,
                    _ => Stop::End,
                },
            })
        }
    }

    pub async fn ask(c: &Connection, a: Ask<'_>, live: Live<'_>) -> Result<Answer> {
        let m = a.model;
        let notes = gives_notes(&m.id);
        let tools: Vec<Value> = a.tools.iter().map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.schema, "eager_input_streaming": true })).collect();
        let mut body = json!({
            "model": m.id,
            "max_tokens": m.max_output.unwrap_or(64_000).min(64_000),
            "system": a.system,
            // This caches everything up to the last message; the next step reads it at a tenth of the price or less.
            "cache_control": { "type": "ephemeral" },
            "messages": messages(a.turns),
            "tools": tools,
            "stream": true,
        });
        let mut ask = c.request(Method::POST, &format!("{}/v1/messages", c.base()))?;
        if m.adaptive == Some(true) {
            body["thinking"] = json!({ "type": "adaptive", "block_binding": { "prefix_mismatch_behavior": "drop_block" } });
            let mut betas = "thinking-binding-controls-2026-08-01,server-side-fallback-2026-07-01".to_owned();
            if notes {
                body["thinking"]["display"] = "updates".into();
                betas.push_str(",thinking-display-updates-2026-08-18");
            }
            // A request that the safety check of one model declines goes to another Claude model.
            body["fallbacks"] = "default".into();
            ask = ask.header("anthropic-beta", betas);
        }
        if m.effort == Some(true) {
            body["output_config"] = json!({ "effort": "medium" });
        }
        let mut all = Message::default();
        c.stream(ask, &body, |e| all.take(e, notes, live)).await?;
        all.answer(notes)
    }
}

mod openai {
    use std::cmp::Reverse;

    use super::{Answer, Ask, Connection, Live, Method, Model, Part, Result, Stop, Tokens, Turn, Value, describe, json, number, or_empty, read_input, said};

    pub fn items(turns: &[Turn]) -> Vec<Value> {
        turns
            .iter()
            .flat_map(|t| match t {
                Turn::User { text, images } if images.is_empty() => vec![json!({ "role": "user", "content": text })],
                Turn::User { text, images } => {
                    let mut content: Vec<Value> =
                        images.iter().map(|data| json!({ "type": "input_image", "image_url": format!("data:image/jpeg;base64,{data}"), "detail": "auto" })).collect();
                    content.push(json!({ "type": "input_text", "text": text }));
                    vec![json!({ "role": "user", "content": content })]
                }
                Turn::Tool { answers } => answers
                    .iter()
                    .map(|a| {
                        let output = if a.is_error { format!("Error: {}", a.output) } else { or_empty(&a.output).to_owned() };
                        json!({ "type": "function_call_output", "call_id": a.call_id, "output": output })
                    })
                    .collect(),
                Turn::Assistant { raw: Some(Value::Array(raw)), .. } if !raw.is_empty() => raw.clone(),
                Turn::Assistant { parts, .. } => parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::ToolCall { id, name, input } => Some(json!({ "type": "function_call", "call_id": id, "name": name, "arguments": input.to_string() })),
                        Part::Text { text } | Part::Note { text } if !text.trim().is_empty() => Some(json!({ "role": "assistant", "content": text })),
                        _ => None,
                    })
                    .collect(),
            })
            .collect()
    }

    /// The number after a name's start: gpt-6.2 is 6, o3 is 3.
    fn version(id: &str, name: &str) -> Option<u32> {
        id.strip_prefix(name)?.chars().next()?.to_digit(10)
    }

    /// Chat models that can call tools: no pictures, sound, search or old text models.
    fn is_usable(id: &str) -> bool {
        const OTHER: [&str; 10] = ["image", "audio", "realtime", "transcribe", "tts", "search", "instruct", "embedding", "moderation", "deep-research"];
        (version(id, "gpt-").is_some_and(|v| v >= 4) || version(id, "o").is_some_and(|v| v >= 3)) && !OTHER.iter().any(|w| id.contains(w))
    }

    /// gpt-4 models do not reason, and refuse a request that asks for their reasoning.
    fn reasons(id: &str) -> bool {
        version(id, "gpt-").is_some_and(|v| v >= 5) || version(id, "o").is_some_and(|v| v >= 3)
    }

    /// Numbers inside a name count as numbers: gpt-10 is after gpt-9.
    fn in_order(id: &str) -> Vec<(u64, String)> {
        let mut out = vec![(0_u64, String::new())];
        for c in id.chars() {
            let last = out.last_mut().expect("it starts with one");
            match c.to_digit(10) {
                Some(d) if last.1.is_empty() => last.0 = last.0.saturating_mul(10).saturating_add(d.into()),
                Some(d) => out.push((d.into(), String::new())),
                None => last.1.push(c),
            }
        }
        out
    }

    pub async fn models(c: &Connection) -> Result<Vec<Model>> {
        let all = c.get(&format!("{}/models", c.base())).await?;
        let ids = all["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str()).filter(|id| is_usable(id));
        let mut out: Vec<Model> = ids.map(|id| describe("openai", Model { id: id.into(), ..Model::default() })).collect();
        out.sort_by_cached_key(|m| (m.price.is_none(), Reverse(in_order(&m.id))));
        Ok(out)
    }

    pub async fn ask(c: &Connection, a: Ask<'_>, live: Live<'_>) -> Result<Answer> {
        let tools: Vec<Value> =
            a.tools.iter().map(|t| json!({ "type": "function", "name": t.name, "description": t.description, "parameters": t.schema, "strict": false })).collect();
        let mut body = json!({
            "model": a.model.id,
            "instructions": a.system,
            "input": items(a.turns),
            "tools": tools,
            "max_output_tokens": a.model.max_output.unwrap_or(32_000).min(64_000),
            // Nothing stays at OpenAI: its reasoning comes back encrypted and goes with the next request.
            "store": false,
            "prompt_cache_key": a.chat_id,
            "stream": true,
        });
        if reasons(&a.model.id) {
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
        let (mut items, mut done) = (Vec::new(), None);
        c.stream(c.request(Method::POST, &format!("{}/responses", c.base()))?, &body, |mut e| {
            match e["type"].as_str().unwrap_or_default() {
                "response.output_text.delta" | "response.refusal.delta" => live("text", e["delta"].as_str().unwrap_or_default()),
                "response.output_item.done" => items.push(e["item"].take()),
                "response.completed" | "response.incomplete" => done = Some(e["response"].take()),
                "response.failed" => return Err(said(e["response"]["error"]["message"].as_str().unwrap_or("OpenAI could not finish the answer."))),
                "error" => return Err(said(e["message"].as_str().unwrap_or("OpenAI could not finish the answer."))),
                _ => {}
            }
            Ok(())
        })
        .await?;
        let done = done.ok_or_else(|| said("The connection to OpenAI ended before the answer was complete."))?;
        let (mut parts, mut refused) = (Vec::new(), false);
        for i in &items {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            if i["type"] == "function_call" {
                parts.push(Part::ToolCall { id: text(&i["call_id"]), name: text(&i["name"]), input: read_input(i["arguments"].as_str().unwrap_or_default()) });
            }
            for p in i["content"].as_array().into_iter().flatten().filter(|_| i["type"] == "message") {
                refused |= p["type"] == "refusal";
                let text = text(if p["type"] == "refusal" { &p["refusal"] } else { &p["text"] });
                if !text.is_empty() {
                    parts.push(Part::Text { text });
                }
            }
        }
        let u = &done["usage"];
        let (cached, cache_write) = (number(&u["input_tokens_details"]["cached_tokens"]), number(&u["input_tokens_details"]["cache_write_tokens"]));
        let stop = if done["status"] == "incomplete" {
            if done["incomplete_details"]["reason"] == "content_filter" { Stop::Refusal } else { Stop::Length }
        } else if refused {
            Stop::Refusal
        } else if parts.iter().any(|p| matches!(p, Part::ToolCall { .. })) {
            Stop::Tools
        } else {
            Stop::End
        };
        let usage = Tokens { input: number(&u["input_tokens"]).saturating_sub(cached + cache_write), cached, cache_write, output: number(&u["output_tokens"]) };
        Ok(Answer { parts, raw: items.into(), usage, stop })
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn names() {
            for (id, ok) in [("gpt-6.2-sol", true), ("gpt-4o", true), ("gpt-3.5-turbo", false), ("o3", true), ("o1", false), ("gpt-4o-audio-preview", false), ("omni", false)] {
                assert_eq!(super::is_usable(id), ok, "{id}");
            }
            assert!(super::in_order("gpt-10-a") > super::in_order("gpt-9-b") && super::in_order("gpt-6.2") > super::in_order("gpt-6.1"));
            assert!(!super::reasons("gpt-4o") && super::reasons("o3"));
        }
    }
}

mod compatible {
    use futures_util::future::join_all;

    use super::{Answer, Ask, Connection, Duration, Live, Map, Method, Model, Part, Result, Stop, Tokens, Turn, Value, describe, json, new_id, number, or_empty, read_input, said};
    use crate::ai::{Price, Rates};

    pub fn messages(system: &str, turns: &[Turn]) -> Vec<Value> {
        let mut out = vec![json!({ "role": "system", "content": system })];
        for t in turns {
            match t {
                Turn::User { text, images } if images.is_empty() => out.push(json!({ "role": "user", "content": text })),
                Turn::User { text, images } => {
                    let mut content: Vec<Value> =
                        images.iter().map(|data| json!({ "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{data}") } })).collect();
                    content.push(json!({ "type": "text", "text": text }));
                    out.push(json!({ "role": "user", "content": content }));
                }
                Turn::Tool { answers } => out.extend(answers.iter().map(|a| {
                    let output = if a.is_error { format!("Error: {}", a.output) } else { or_empty(&a.output).to_owned() };
                    json!({ "role": "tool", "tool_call_id": a.call_id, "content": output })
                })),
                Turn::Assistant { raw: Some(raw), .. } if raw.is_object() => out.push(raw.clone()),
                Turn::Assistant { parts, .. } => {
                    let text: Vec<&str> = parts.iter().filter_map(|p| if let Part::Text { text } | Part::Note { text } = p { Some(text.as_str()) } else { None }).collect();
                    let text = text.join("\n\n");
                    let calls: Vec<Value> =
                        parts.iter().filter_map(|p| if let Part::ToolCall { id, name, input } = p { Some(called(id, name, &input.to_string())) } else { None }).collect();
                    if text.is_empty() && calls.is_empty() {
                        continue;
                    }
                    let mut m = json!({ "role": "assistant", "content": if text.is_empty() { Value::Null } else { text.into() } });
                    if !calls.is_empty() {
                        m["tool_calls"] = calls.into();
                    }
                    out.push(m);
                }
            }
        }
        out
    }

    fn called(id: &str, name: &str, arguments: &str) -> Value {
        json!({ "id": id, "type": "function", "function": { "name": name, "arguments": arguments } })
    }

    /// What an address says about its models: OpenRouter gives prices and sizes, others only names.
    fn listed(m: &Value) -> Model {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let rate = |k: &str| {
            let v = &m["pricing"][k];
            v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|r| *r >= 0.0).map(|r| r * 1_000_000.0)
        };
        let price = rate("prompt").zip(rate("completion")).map(|(input, output)| Price {
            rates: Rates { input, output, cached: rate("input_cache_read").unwrap_or(input), cache_write: rate("input_cache_write").unwrap_or(input) },
            long: None,
        });
        let images = m["architecture"]["input_modalities"].as_array().map(|all| all.iter().any(|k| k == "image"));
        let context = m["context_length"].as_u64().or_else(|| m["max_model_len"].as_u64()).unwrap_or(0);
        Model { id: text(&m["id"]), label: text(&m["name"]), context, price, images, ..Model::default() }
    }

    /// Ollama's model list does not say what a model can do; its own API does. None: an admin can say it in the model's settings.
    async fn ollama_sees(c: &Connection, model: &str) -> Option<bool> {
        let ask = c.request(Method::POST, &format!("{}/api/show", c.base().trim_end_matches("/v1"))).ok()?;
        let res = ask.json(&json!({ "model": model })).timeout(Duration::from_secs(10)).send().await.ok()?;
        let said: Value = serde_json::from_slice(&crate::common::net::read(res, 1 << 20).await.ok()?).ok()?;
        Some(said["capabilities"].as_array()?.iter().any(|c| c == "vision"))
    }

    pub async fn models(c: &Connection) -> Result<Vec<Model>> {
        let all = c.get(&format!("{}/models", c.base())).await?;
        let mut out: Vec<Model> = all["data"].as_array().into_iter().flatten().map(|m| describe(&c.kind, listed(m))).collect();
        if c.kind == "ollama" {
            let sees = join_all(out.iter().map(|m| ollama_sees(c, &m.id))).await;
            out.iter_mut().zip(sees).for_each(|(m, s)| m.images = s);
        }
        Ok(out)
    }

    #[derive(Default)]
    struct Message {
        text: String,
        reasoning: String,
        details: Vec<Value>,
        /// Id, name and arguments of each tool call.
        calls: Vec<(String, String, String)>,
        finish: Option<String>,
        usage: Option<Tokens>,
    }

    impl Message {
        fn take(&mut self, e: &Value, live: Live<'_>) -> Result<()> {
            if let Some(why) = e["error"]["message"].as_str() {
                return Err(said(why));
            }
            let u = &e["usage"];
            if u.is_object() {
                let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or_else(|| number(&u["prompt_cache_hit_tokens"]));
                self.usage = Some(Tokens { input: number(&u["prompt_tokens"]).saturating_sub(cached), cached, cache_write: 0, output: number(&u["completion_tokens"]) });
            }
            let choice = &e["choices"][0];
            let d = &choice["delta"];
            if let Some(text) = d["content"].as_str().filter(|t| !t.is_empty()) {
                self.text.push_str(text);
                live("text", text);
            }
            self.reasoning.push_str(d["reasoning_content"].as_str().unwrap_or_default());
            self.details.extend(d["reasoning_details"].as_array().into_iter().flatten().cloned());
            for (n, t) in d["tool_calls"].as_array().into_iter().flatten().enumerate() {
                let i = t["index"].as_u64().and_then(|i| usize::try_from(i).ok()).unwrap_or(n);
                // An index far off is no tool call of ours: it must not fill the memory.
                if i >= 256 {
                    continue;
                }
                if self.calls.len() <= i {
                    self.calls.resize_with(i + 1, Default::default);
                }
                let call = &mut self.calls[i];
                for (to, from) in [(&mut call.0, &t["id"]), (&mut call.1, &t["function"]["name"])] {
                    if let Some(v) = from.as_str().filter(|v| !v.is_empty()) {
                        v.clone_into(to);
                    }
                }
                call.2.push_str(t["function"]["arguments"].as_str().unwrap_or_default());
            }
            if let Some(why) = choice["finish_reason"].as_str() {
                self.finish = Some(why.into());
            }
            Ok(())
        }

        fn answer(self, asked: &[Value]) -> Result<Answer> {
            // An answer without its end was cut off: running its tool calls could run half a command.
            let finish = self.finish.ok_or_else(|| said("The connection to the AI ended before the answer was complete."))?;
            let calls: Vec<(String, String, String)> =
                self.calls.into_iter().filter(|c| !c.1.is_empty()).map(|(id, name, args)| (if id.is_empty() { format!("call_{}", new_id()) } else { id }, name, args)).collect();
            let mut raw =
                Map::from_iter([("role".to_owned(), json!("assistant")), ("content".to_owned(), if self.text.is_empty() { Value::Null } else { self.text.clone().into() })]);
            if !self.reasoning.is_empty() {
                raw.insert("reasoning_content".into(), self.reasoning.into());
            }
            if !self.details.is_empty() {
                raw.insert("reasoning_details".into(), self.details.into());
            }
            if !calls.is_empty() {
                let calls: Vec<Value> = calls.iter().map(|(id, name, args)| called(id, name, if args.is_empty() { "{}" } else { args })).collect();
                raw.insert("tool_calls".into(), calls.into());
            }
            let raw = Value::Object(raw);
            let stop = match finish.as_str() {
                "length" | "insufficient_system_resource" => Stop::Length,
                "content_filter" => Stop::Refusal,
                _ if calls.is_empty() => Stop::End,
                _ => Stop::Tools,
            };
            // ponytail: about 4 characters a token, for addresses that do not count them.
            let about = |n: usize| n.div_ceil(4) as u64;
            let usage = self.usage.unwrap_or_else(|| Tokens { input: about(asked.iter().map(text_size).sum()), output: about(raw.to_string().len()), ..Tokens::default() });
            let text = (!self.text.is_empty()).then_some(Part::Text { text: self.text });
            let parts = text.into_iter().chain(calls.into_iter().map(|(id, name, args)| Part::ToolCall { id, name, input: read_input(&args) })).collect();
            Ok(Answer { parts, raw, usage, stop })
        }
    }

    /// The size of a message without its pictures.
    fn text_size(m: &Value) -> usize {
        match m["content"].as_array() {
            Some(parts) => parts.iter().filter(|p| p["type"] != "image_url").map(|p| p.to_string().len()).sum(),
            None => m.to_string().len(),
        }
    }

    pub async fn ask(c: &Connection, a: Ask<'_>, live: Live<'_>) -> Result<Answer> {
        let asked = messages(a.system, a.turns);
        let mut body = json!({ "model": a.model.id, "messages": asked, "stream": true, "stream_options": { "include_usage": true } });
        if !a.tools.is_empty() {
            body["tools"] = a.tools.iter().map(|t| json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.schema } })).collect();
        }
        if c.kind == "deepseek" {
            body["max_tokens"] = 64_000.into();
        }
        let mut all = Message::default();
        c.stream(c.request(Method::POST, &format!("{}/chat/completions", c.base()))?, &body, |e| all.take(&e, live)).await?;
        all.answer(&asked)
    }
}
