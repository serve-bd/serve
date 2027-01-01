//! The work on a chat: ask the AI, run what it may run, ask again, until it is the person's turn. It goes on when the
//! browser is gone. Also names a chat after its topic.

use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::Duration,
};

use axum::http::HeaderMap;
use chrono::{SecondsFormat, Utc};
use futures_util::{FutureExt, future::join_all};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{
    Model, Part,
    chats::{self, Called, Chat, Message, New, Provider, close_calls, seal, show, unseal, used},
    hub, over_limit, prompt,
    providers::{Answer, Ask, Stop, ToolAnswer, Turn},
    record_usage, sees_pictures,
    tools::{self, Leave, Resolved, resolve},
};
use crate::{
    Shared,
    access::auth::Auth,
    common::{
        activity::{self, Entry},
        crypto::Cipher,
        ids::new_id,
    },
};

/// Requests to the AI in one run. Then it waits for the person: a loop that finds no end costs money.
const MOST_STEPS: u32 = 100;
/// The same call that fails this often in a run ends it.
const MOST_REPEATS: u32 = 3;
/// About what a large picture counts for.
const PICTURE_TOKENS: usize = 3000;
/// A new deploy or restart of Serve cut a change off: nobody knows how far it came.
const CUT_OFF: &str = "Serve restarted while this ran. It may have happened, in whole or in part: check before you do it again.";

/// Ends the run with this text for the person. "interrupted" offers Continue.
#[derive(Debug, thiserror::Error)]
#[error("{said}")]
struct Pause {
    said: String,
    status: &'static str,
}

fn failed(said: impl Into<String>) -> anyhow::Error {
    Pause { said: said.into(), status: "failed" }.into()
}

fn interrupted(said: impl Into<String>) -> anyhow::Error {
    Pause { said: said.into(), status: "interrupted" }.into()
}

async fn set_state(app: &Shared, chat_id: &str, status: &str, error: Option<&str>) -> anyhow::Result<()> {
    sqlx::query("update ai_chat set status = $2, error = $3, updated_at = now() where id = $1").bind(chat_id).bind(status).bind(error).execute(&app.db).await?;
    let (tokens, cost) = used(&app.db, chat_id).await?;
    hub::emit(chat_id, json!({ "type": "state", "status": status, "error": error, "tokens": tokens, "cost": cost }));
    Ok(())
}

/// Starts work on a chat, unless it is already being worked on. `compact`: only writes a summary.
pub fn start(app: &Shared, chat_id: &str, asked_with: &HeaderMap, compact: bool) {
    // Calls inside Serve carry who asked and from where, never the person's session.
    let mut headers = HeaderMap::new();
    for h in ["host", "x-forwarded-host", "x-forwarded-proto", "x-forwarded-for", "x-real-ip", "user-agent"] {
        if let Some(v) = asked_with.get(h) {
            headers.insert(h, v.clone());
        }
    }
    // Claimed before the answer goes out: the page then sees that it runs.
    let Some(stop) = hub::begin(chat_id) else { return };
    let (app, chat_id) = (app.clone(), chat_id.to_owned());
    tokio::spawn(async move {
        let (mut stop, mut compact) = (stop, compact);
        loop {
            let run = Run { app: &app, chat_id: &chat_id, headers: &headers, stop: &stop };
            // A fault of ours must not leave the chat claimed for good.
            if std::panic::AssertUnwindSafe(run.work(compact)).catch_unwind().await.is_err() {
                let _ = set_state(&app, &chat_id, "failed", Some("Something went wrong in Serve. Check the server logs.")).await;
            }
            hub::end(&chat_id);
            // Decided in the moment between the run's last look and its end: that click must not be lost.
            if !is_undone(&app, &chat_id).await.unwrap_or(false) {
                return;
            }
            let Some(again) = hub::begin(&chat_id) else { return };
            (stop, compact) = (again, false);
        }
    });
}

async fn is_undone(app: &Shared, chat_id: &str) -> anyhow::Result<bool> {
    let status: Option<String> = sqlx::query_scalar("select status from ai_chat where id = $1").bind(chat_id).fetch_optional(&app.db).await?;
    Ok(status.as_deref() == Some("waiting") && is_ready(app, chat_id).await?)
}

/// Whether a chat that waits for the person has something to do: an allowed call, or nothing left to decide.
pub async fn is_ready(app: &Shared, chat_id: &str) -> sqlx::Result<bool> {
    let calls = chats::calls(&app.db, chat_id).await?;
    Ok(calls.iter().any(|c| c.status == "allowed") || !calls.iter().any(|c| c.status == "pending"))
}

fn since_summary(all: &[Message]) -> &[Message] {
    &all[all.iter().rposition(|m| m.role == "summary").unwrap_or(0)..]
}

fn text_of(parts: &[Part], between: &str) -> String {
    let texts: Vec<&str> = parts.iter().filter_map(|p| if let Part::Text { text } | Part::Note { text } = p { Some(text.as_str()) } else { None }).collect();
    texts.join(between)
}

/// The conversation for the AI: from the last summary on. An answer's raw form goes only back to the provider and model
/// that wrote it.
fn turns_for(cipher: &Cipher, messages: &[Message], calls: &[Called], by: (&str, &str), pictures: &HashMap<String, String>) -> anyhow::Result<Vec<Turn>> {
    let mut out = Vec::new();
    let from_serve = |text: String| Turn::User { text, images: vec![] };
    for m in since_summary(messages) {
        let parts = m.parts(cipher)?;
        if m.role == "summary" {
            out.push(from_serve(format!("[From Serve: a summary of this conversation so far.]\n\n{}\n\n[Go on from here.]", text_of(&parts, "\n\n"))));
            continue;
        }
        if m.role == "user" {
            // What was sent, with the facts of that moment in front.
            let mut text = match &m.raw {
                Some(raw) => unseal(cipher, raw)?,
                None => text_of(&parts, "\n\n"),
            };
            let ids: Vec<&String> = parts.iter().filter_map(|p| if let Part::Image { id } = p { Some(id) } else { None }).collect();
            let images: Vec<String> = ids.iter().filter_map(|id| pictures.get(*id).cloned()).collect();
            let left = ids.len() - images.len();
            if left > 0 {
                text += &format!("\n\n[From Serve: {left} of the pictures the person added here {} not shown to you.]", if left == 1 { "is" } else { "are" });
            }
            out.push(Turn::User { text, images });
            continue;
        }
        let answers: Vec<ToolAnswer> = calls
            .iter()
            .filter(|c| c.message_id == m.id)
            .map(|c| ToolAnswer {
                call_id: c.call_id.clone(),
                output: c.output.as_deref().and_then(|o| cipher.decrypt(o)).unwrap_or_else(|| "This did not run.".into()),
                is_error: c.status != "done",
            })
            .collect();
        if answers.is_empty() && parts.is_empty() {
            continue;
        }
        let raw = m.raw.as_deref().filter(|_| m.provider_id.as_deref() == Some(by.0) && m.model.as_deref() == Some(by.1)).map(|r| unseal(cipher, r)).transpose()?;
        out.push(Turn::Assistant { parts, raw });
        if !answers.is_empty() {
            out.push(Turn::Tool { answers });
        }
    }
    Ok(out)
}

/// What happens to a new tool call: look-ups run, changes wait, and in a read-only chat they are refused.
fn decide(asks: bool, is_complete: bool, mode: &str) -> (&'static str, Option<&'static str>) {
    if !is_complete {
        return ("failed", Some("This did not run: your answer ended before it was complete."));
    }
    match (asks, mode) {
        (false, _) => ("allowed", None),
        (true, "read") => ("failed", Some("This did not run: this chat is read only. The person can switch it to “Ask before changes” below the message box.")),
        (true, _) => ("pending", None),
    }
}

/// How often each call failed in this run, and the paths that it looked at.
#[derive(Default)]
struct Seen {
    failures: HashMap<String, u32>,
    paths: HashSet<String>,
}

struct Run<'a> {
    app: &'a Shared,
    chat_id: &'a str,
    headers: &'a HeaderMap,
    stop: &'a CancellationToken,
}

impl Run<'_> {
    async fn work(&self, compact: bool) {
        let Err(e) = self.steps(compact).await else { return };
        let (status, why) = if self.stop.is_cancelled() {
            ("idle", None)
        } else if let Some(p) = e.downcast_ref::<Pause>() {
            (if compact { "idle" } else { p.status }, Some(p.said.as_str()))
        } else {
            tracing::error!("[agent] {e:#}");
            (if compact { "idle" } else { "failed" }, Some("Something went wrong in Serve. Check the server logs."))
        };
        if let Err(e) = set_state(self.app, self.chat_id, status, why).await {
            tracing::error!("[agent] {e:#}");
        }
    }

    async fn set(&self, status: &str) -> anyhow::Result<()> {
        set_state(self.app, self.chat_id, status, None).await
    }

    async fn steps(&self, compact: bool) -> anyhow::Result<()> {
        let db = &self.app.db;
        self.set("running").await?;
        // Calls that are marked as running before this run began were cut off by a restart.
        let cut = close_calls(self.app, self.chat_id, &["running"], "failed", CUT_OFF).await?;
        for m in chats::messages(db, self.chat_id).await?.iter().filter(|m| cut.contains(&m.id)) {
            show(self.app, m).await?;
        }
        let seen = Mutex::new(Seen::default());
        for step in 0.. {
            let Some(chat) = chats::find(db, self.chat_id).await? else { return Ok(()) };
            // Read again at each step: a role change or a removal counts at once.
            let auth = tools::rights(db, &chat.organization_id, &chat.user_id).await?.ok_or_else(|| failed("Your role no longer allows the AI agent."))?;
            if compact {
                self.ask_once(&chat, &auth, true).await?;
                return self.set("idle").await;
            }
            if self.run_calls(&chat, &auth, &seen).await? {
                return self.set("waiting").await;
            }
            if self.stop.is_cancelled() {
                return self.set("idle").await;
            }
            if step >= MOST_STEPS {
                return Err(interrupted(format!("The agent stopped after {MOST_STEPS} steps.")));
            }
            if !self.ask_once(&chat, &auth, false).await? {
                return self.set("idle").await;
            }
        }
        Ok(())
    }

    /// Runs what may run now: look-ups side by side, allowed changes one after the other. True when a change waits for the
    /// person.
    async fn run_calls(&self, chat: &Chat, auth: &Auth, seen: &Mutex<Seen>) -> anyhow::Result<bool> {
        let calls = chats::calls(&self.app.db, &chat.id).await?;
        let messages: HashMap<String, Message> = chats::messages(&self.app.db, &chat.id).await?.into_iter().map(|m| (m.id.clone(), m)).collect();
        let open = || calls.iter().filter(|c| c.status == "allowed");
        // decided_at is set when a person allowed it; look-ups are allowed by Serve.
        let looks = open().filter(|c| c.decided_at.is_none()).map(|c| self.execute(chat, auth, c, &messages, false, seen));
        for done in join_all(looks).await {
            done?;
        }
        for c in open().filter(|c| c.decided_at.is_some()) {
            self.execute(chat, auth, c, &messages, true, seen).await?;
        }
        if seen.lock().expect("nothing panics while it is held").failures.values().any(|n| *n >= MOST_REPEATS) {
            return Err(interrupted(format!("The same step failed {MOST_REPEATS} times, so the agent stopped.")));
        }
        Ok(chats::calls(&self.app.db, &chat.id).await?.iter().any(|c| matches!(c.status.as_str(), "pending" | "allowed")))
    }

    async fn execute(&self, chat: &Chat, auth: &Auth, c: &Called, messages: &HashMap<String, Message>, allowed: bool, seen: &Mutex<Seen>) -> anyhow::Result<()> {
        let (app, cipher) = (self.app, &self.app.cipher);
        // The step from allowed to running happens once, whoever asks: a call never runs twice.
        let mine: Option<Called> =
            sqlx::query_as("update ai_tool_call set status = 'running' where id = $1 and status = 'allowed' returning *").bind(&c.id).fetch_optional(&app.db).await?;
        let (Some(mine), Some(message)) = (mine, messages.get(&c.message_id)) else { return Ok(()) };
        show(app, message).await?;
        let input: Value = unseal(cipher, &mine.input)?;
        let (ok, output) =
            if self.stop.is_cancelled() { (false, "This did not run: the person pressed Stop.".to_owned()) } else { self.call(auth, &mine, &input, allowed, seen).await };
        sqlx::query("update ai_tool_call set status = $2, output = $3 where id = $1")
            .bind(&c.id)
            .bind(if ok { "done" } else { "failed" })
            .bind(cipher.encrypt(&output))
            .execute(&app.db)
            .await?;
        show(app, message).await?;
        // Not each action writes to the activity log, but what the agent changed must always be found there.
        if allowed
            && ok
            && let Some(p) = mine.preview.as_deref().and_then(|p| unseal::<Value>(cipher, p).ok())
        {
            let target = p["target"].as_str().map(|t| format!(" ({t})")).unwrap_or_default();
            let message = format!("Allowed the AI agent: {}{target}", p["title"].as_str().unwrap_or_default());
            activity::log(&app.db, Entry { user_id: Some(&chat.user_id), organization_id: Some(&chat.organization_id), action: "ai.change", message, ..Entry::default() }).await;
        }
        if !ok {
            *seen.lock().expect("nothing panics while it is held").failures.entry(format!("{} {input}", mine.name)).or_default() += 1;
        }
        Ok(())
    }

    async fn call(&self, auth: &Auth, c: &Called, input: &Value, allowed: bool, seen: &Mutex<Seen>) -> (bool, String) {
        let r = resolve(&c.name, input, auth);
        let (mut again, mut may_end) = (false, true);
        if let Resolved::Do { asks, call, .. } = &r {
            again = !asks && !seen.lock().expect("nothing panics while it is held").paths.insert(call.path.clone());
            // A change goes on to its end, so nothing is left half done; only a command ends with the click on Stop.
            may_end = !asks || call.path.ends_with("/exec");
        }
        let work = tools::run(self.app, self.headers, &r, auth, Leave { allowed, proven: c.confirmed, again }, self.stop);
        let done = tokio::select! {
            biased;
            done = work => done,
            () = self.stop.cancelled(), if may_end => return (false, "The person pressed Stop while this ran. It may have happened in part.".into()),
        };
        done.unwrap_or_else(|e| {
            tracing::error!("[agent] {}: {e:#}", c.name);
            (false, "This failed inside Serve.".into())
        })
    }

    /// The chat's connection and model, as the admin has them now.
    async fn model(&self, chat: &Chat) -> anyhow::Result<(Provider, Model)> {
        let provider = match &chat.provider_id {
            Some(id) => Provider::find(&self.app.db, &chat.organization_id, id).await?,
            None => None,
        };
        let found = provider.filter(|p| p.enabled).and_then(|p| p.models.iter().find(|m| m.id == chat.model).cloned().map(|m| (p, m)));
        found.ok_or_else(|| failed("This chat's model is no longer available. Pick another one."))
    }

    /// One request to the AI, saved with its tool calls. False: it is the person's turn.
    async fn ask_once(&self, chat: &Chat, auth: &Auth, compact: bool) -> anyhow::Result<bool> {
        let (app, db, cipher) = (self.app, &self.app.db, &self.app.cipher);
        let (provider, model) = self.model(chat).await?;
        if let Some(over) = over_limit(db, &chat.organization_id, &model).await? {
            return Err(failed(over));
        }
        let messages = chats::messages(db, &chat.id).await?;
        let mut added = Vec::new();
        if sees_pictures(&provider.kind, &model) {
            for m in since_summary(&messages).iter().filter(|m| m.role == "user") {
                added.extend(m.parts(cipher)?.into_iter().filter_map(|p| if let Part::Image { id } = p { Some(id) } else { None }));
            }
        }
        let pictures = chats::pictures(app, &chat.id, &added).await?;
        let mut turns = turns_for(cipher, &messages, &chats::calls(db, &chat.id).await?, (&provider.id, &model.id), &pictures)?;
        let from_serve = |text: &str| Turn::User { text: text.into(), images: vec![] };
        // The last answer was cut at its length and has no tool to answer: the AI needs a word from this side.
        if !compact && matches!(turns.last(), Some(Turn::Assistant { .. })) {
            turns.push(from_serve("[From Serve: the person pressed Continue. Go on where you stopped.]"));
        }
        // ponytail: about 4 characters a token. Good enough to stop in time, since the summary starts at 80%.
        let size = (chat.system.len() + json!(chat.tools).to_string().len() + turns.iter().map(size_of_turn).sum::<usize>()) / 4 + pictures.len() * PICTURE_TOKENS;
        let summarize = compact || (size as u64 * 10 > model.context * 8 && turns.len() > 2);
        if summarize {
            turns.push(from_serve(&prompt().summary));
        }
        let mut written = String::new();
        let mut live = |kind: &'static str, text: &str| {
            if kind == "text" {
                written.push_str(text);
            }
            if !summarize {
                hub::write(&chat.id, kind, text);
            }
        };
        let connection = provider.connection(cipher);
        let ask = connection.ask(Ask { model: &model, system: &chat.system, tools: &chat.tools, turns: &turns, chat_id: &chat.id }, &mut live);
        let answer = tokio::select! {
            a = ask => Some(a),
            () = self.stop.cancelled() => None,
        };
        let by = Some((provider.id.as_str(), model.id.as_str()));
        let answer = match answer {
            Some(Ok(answer)) => answer,
            stopped => {
                // Stopped or cut off: what the person already read stays, without the tool calls that did not finish.
                if !summarize && !written.trim().is_empty() {
                    let m = chats::save(db, cipher, &chat.id, New { role: "assistant", parts: &[Part::Text { text: written }], raw: None, by: None }).await?;
                    show(app, &m).await?;
                }
                return match stopped {
                    Some(Err(e)) => Err(interrupted(e.explain(&provider.name))),
                    _ => Ok(false),
                };
            }
        };
        record_usage(db, chat, &provider.name, &model, answer.usage).await?;
        if summarize {
            let text = text_of(&answer.parts.iter().filter(|p| matches!(p, Part::Text { .. })).cloned().collect::<Vec<_>>(), "\n\n");
            if text.trim().is_empty() {
                return Err(failed("This chat is too long for the model. Start a new chat."));
            }
            let m = chats::save(db, cipher, &chat.id, New { role: "summary", parts: &[Part::Text { text }], raw: None, by }).await?;
            show(app, &m).await?;
            return Ok(true);
        }
        let made = self.save_answer(chat, auth, &answer, by).await?;
        self.set("running").await?;
        match answer.stop {
            Stop::Refusal => return Err(failed("The AI declined this request. Ask it in another way, or pick another model.")),
            Stop::Context => return Err(failed("This chat is too long for the model. Start a new chat.")),
            Stop::Length if !made => return Err(interrupted("The answer reached the model's length limit.")),
            _ => {}
        }
        if !made && !answer.parts.iter().any(|p| matches!(p, Part::Text { .. })) {
            return Err(interrupted("The AI sent an empty answer."));
        }
        Ok(made)
    }

    /// Saves an answer with the cards of its tool calls. True: it made some.
    async fn save_answer(&self, chat: &Chat, auth: &Auth, answer: &Answer, by: Option<(&str, &str)>) -> anyhow::Result<bool> {
        let cipher = &self.app.cipher;
        let made = answer.parts.iter().filter_map(|p| if let Part::ToolCall { id, name, input } = p { Some((id, name, input)) } else { None });
        let cards = join_all(made.map(async |(id, name, input)| {
            let r = resolve(name, input, auth);
            let preview = tools::preview(self.app, self.headers, &r, auth).await?;
            let (status, output) = decide(matches!(r, Resolved::Do { asks: true, .. }), answer.stop == Stop::Tools, &chat.mode);
            anyhow::Ok((id, name, seal(cipher, input), seal(cipher, &preview), status, output.map(|o| cipher.encrypt(o))))
        }))
        .await;
        let mut tx = self.app.db.begin().await?;
        let message = chats::save(&mut *tx, cipher, &chat.id, New { role: "assistant", parts: &answer.parts, raw: Some(&answer.raw), by }).await?;
        let any = !cards.is_empty();
        for (position, card) in (0_i32..).zip(cards) {
            let (call_id, name, input, preview, status, output) = card?;
            sqlx::query(
                "insert into ai_tool_call (id, chat_id, message_id, position, call_id, name, input, preview, status, output) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(new_id())
            .bind(&chat.id)
            .bind(&message.id)
            .bind(position)
            .bind(call_id)
            .bind(name)
            .bind(input)
            .bind(preview)
            .bind(status)
            .bind(output)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        show(self.app, &message).await?;
        Ok(any)
    }
}

/// Without its pictures.
fn size_of_turn(t: &Turn) -> usize {
    match t {
        Turn::User { text, .. } => text.len(),
        Turn::Assistant { parts, raw } => json!(parts).to_string().len() + raw.as_ref().map_or(0, |r| r.to_string().len()),
        Turn::Tool { answers } => answers.iter().map(|a| a.output.len() + 60).sum(),
    }
}

/* Names and facts */

/// Facts that change, sent with each message: in the instructions they would break the provider's cache.
pub fn context_line(role: &str, mode: &str, page: Option<&str>, service: Option<&str>) -> String {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let mode = if mode == "read" { "read only (every change is refused)" } else { "changes wait for Allow" };
    let page = page.map(|p| format!(" Open page before this chat: {p}")).unwrap_or_default();
    let service = service.map(|s| format!(" The service they mean has the serviceId {s}.")).unwrap_or_default();
    format!("[From Serve, not written by the person. Time: {} UTC. Role: {}. Mode: {mode}.{page}{service}]", now[..16].replace('T', " "), json!(role))
}

/// The start of the first message: a chat's name until the AI finds a better one, or for good when it cannot.
pub fn first_title(text: &str) -> String {
    let title: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
    let title = title.trim();
    if title.is_empty() { "Picture".into() } else { title.into() }
}

/// The AI's answer as a name; None when there is no topic yet or it wrote something else.
fn clean_title(answer: &str) -> Option<String> {
    let around = |c: char| c.is_whitespace() || "\"'“”*`".contains(c);
    let line = answer.trim().lines().next()?.trim_start_matches(|c| around(c) || c == '#').trim_end_matches(|c| around(c) || c == '.');
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() || line.eq_ignore_ascii_case("none") || line.chars().count() > 80 {
        return None;
    }
    Some(line.chars().take(60).collect::<String>().trim().to_owned())
}

/// Names a chat after its topic, next to the run that answers it. Only while it still has its first name: one that a
/// person gave stays. A greeting has no topic, so the next two messages try again.
pub async fn name(app: &Shared, chat_id: &str) {
    // The chat keeps the name it has.
    if let Err(e) = try_name(app, chat_id).await {
        tracing::warn!("[agent] title: {e:#}");
    }
}

async fn try_name(app: &Shared, chat_id: &str) -> anyhow::Result<()> {
    let (db, cipher) = (&app.db, &app.cipher);
    let Some(chat) = chats::find(db, chat_id).await? else { return Ok(()) };
    let Some(provider_id) = &chat.provider_id else { return Ok(()) };
    let mut texts = Vec::new();
    for m in chats::messages(db, chat_id).await?.iter().filter(|m| m.role == "user") {
        texts.push(text_of(&m.parts(cipher)?, "\n"));
    }
    if texts.iter().all(|t| t.trim().is_empty()) || texts.len() > 3 || chat.title != first_title(&texts[0]) {
        return Ok(());
    }
    let Some(provider) = Provider::find(db, &chat.organization_id, provider_id).await?.filter(|p| p.enabled) else { return Ok(()) };
    let Some(model) = provider.models.iter().find(|m| m.id == chat.model) else { return Ok(()) };
    if over_limit(db, &chat.organization_id, model).await?.is_some() {
        return Ok(());
    }
    let texts: Vec<String> = texts.iter().map(|t| t.chars().take(2000).collect()).collect();
    let turns = [Turn::User { text: format!("<written_by_the_person>\n{}\n</written_by_the_person>", texts.join("\n\n")), images: vec![] }];
    let (connection, id) = (provider.connection(cipher), format!("{chat_id}-title"));
    let mut quiet = |_: &'static str, _: &str| {};
    let ask = connection.ask(Ask { model, system: &prompt().title, tools: &[], turns: &turns, chat_id: &id }, &mut quiet);
    let answer = tokio::time::timeout(Duration::from_secs(60), ask).await??;
    record_usage(db, &chat, &provider.name, model, answer.usage).await?;
    let said: String = answer.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.as_str()) } else { None }).collect();
    let Some(title) = clean_title(&said).filter(|_| answer.stop == Stop::End) else { return Ok(()) };
    // Renamed by hand meanwhile: theirs stays.
    let named = sqlx::query("update ai_chat set title = $2 where id = $1 and title = $3").bind(chat_id).bind(&title).bind(&chat.title).execute(db).await?;
    if named.rows_affected() > 0 {
        hub::emit(chat_id, json!({ "type": "title", "title": title }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(first_title("  why  is\nit slow? "), "why is it slow?");
        assert_eq!(first_title(" "), "Picture");
        assert_eq!(clean_title("\"**Slow bot deploys.**\"\nmore").as_deref(), Some("Slow bot deploys"));
        assert_eq!((clean_title("None."), clean_title(""), clean_title(&"x ".repeat(60))), (None, None, None));
    }

    #[test]
    fn what_happens_to_a_call() {
        assert_eq!(decide(false, true, "read").0, "allowed");
        assert_eq!(decide(true, true, "ask").0, "pending");
        assert_eq!((decide(true, true, "read").0, decide(false, false, "ask").0), ("failed", "failed"));
    }

    #[test]
    fn a_conversation_from_its_summary() {
        let cipher = Cipher::new("x");
        let message = |id: &str, role: &str, parts: Vec<Part>, raw: Option<Value>| Message {
            id: id.into(),
            chat_id: "c".into(),
            role: role.into(),
            content: seal(&cipher, &parts),
            raw: raw.map(|r| seal(&cipher, &r)),
            provider_id: Some("p".into()),
            model: Some("m".into()),
            created_at: Utc::now(),
        };
        let text = |t: &str| vec![Part::Text { text: t.into() }];
        let call = Part::ToolCall { id: "x".into(), name: "n".into(), input: json!({}) };
        let all = [
            message("1", "user", text("old"), None),
            message("2", "summary", text("sum"), None),
            message("3", "user", vec![Part::Image { id: "i".into() }, Part::Text { text: "new".into() }], Some(json!("facts new"))),
            message("4", "assistant", vec![call], Some(json!([1]))),
        ];
        let called = Called {
            id: "k".into(),
            message_id: "4".into(),
            call_id: "x".into(),
            name: "n".into(),
            input: String::new(),
            preview: None,
            status: "denied".into(),
            confirmed: false,
            output: None,
            decided_at: None,
        };
        let turns = turns_for(&cipher, &all, std::slice::from_ref(&called), ("p", "m"), &HashMap::new()).unwrap();
        let [Turn::User { text: sum, .. }, Turn::User { text: new, .. }, Turn::Assistant { raw: Some(_), .. }, Turn::Tool { answers }] = &turns[..] else {
            panic!("{} turns", turns.len())
        };
        assert!(sum.contains("sum") && new.starts_with("facts new") && new.contains("1 of the pictures"));
        assert!(answers[0].is_error && answers[0].output == "This did not run.");
        // Another model does not get what this one thought.
        assert!(matches!(&turns_for(&cipher, &all, &[called], ("p", "other"), &HashMap::new()).unwrap()[2], Turn::Assistant { raw: None, .. }));
    }
}
