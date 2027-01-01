//! What each kind of channel gets.

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use url::form_urlencoded;

use crate::{common::net::component, notify::email::escaped};

pub type Config = Map<String, Value>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Named {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// One notification, ready to send. Also how it is kept for a retry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Message {
    pub id: String,
    pub event: String,
    pub event_label: String,
    /// info, warning or critical
    pub severity: String,
    pub ok: bool,
    pub status: String,
    pub title: String,
    pub body: String,
    /// The page in the dashboard.
    pub url: Option<String>,
    pub error: Option<String>,
    /// Ties a problem to its recovery: opens and resolves on-call alerts.
    pub dedup_key: Option<String>,
    pub occurred_at: String,
    pub organization: Named,
    pub project: Option<Named>,
    pub environment: Option<Named>,
    pub service: Option<Named>,
    pub server: Option<Named>,
    pub deployment: Option<Value>,
    pub data: Value,
    pub brand: String,
    /// Addresses an earlier try reached; a retry skips them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emailed_to: Option<Vec<String>>,
}

pub struct Ask {
    pub url: String,
    pub method: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// A provider's own fixed address. Others are typed by people and may only be public.
    pub trusted: bool,
}

pub enum Plan {
    Http(Vec<Ask>),
    Email(Vec<String>),
    Skip(&'static str),
}

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn name(n: &Option<Named>) -> Option<&str> {
    n.as_ref().map(|n| n.name.as_str()).filter(|n| !n.is_empty())
}

fn joined(parts: impl IntoIterator<Item = String>, by: &str) -> String {
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(by)
}

pub fn duration(seconds: f64) -> String {
    if seconds < 60.0 {
        return format!("{}s", seconds.round());
    }
    let (minutes, rest) = ((seconds / 60.0).floor(), (seconds % 60.0).round());
    if minutes < 60.0 { format!("{minutes}m {rest}s") } else { format!("{}h {}m", (minutes / 60.0).floor(), minutes % 60.0) }
}

pub fn bytes(n: f64) -> String {
    let (mut value, mut unit) = (n, 0);
    while value >= 1024.0 && unit < 4 {
        value /= 1024.0;
        unit += 1;
    }
    let shown = if value >= 10.0 || unit == 0 { format!("{}", value.round()) } else { format!("{value:.1}") };
    format!("{shown} {}", ["B", "KB", "MB", "GB", "TB"][unit])
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().map(str::trim).filter(|s| !s.is_empty())?.parse().ok()).filter(|n| n.is_finite())
}

fn started_by(trigger: &str) -> &str {
    match trigger {
        "manual" => "Started by hand",
        "webhook" => "Git push",
        "rollback" => "Rollback",
        "redeploy" => "Redeploy",
        "create" => "New service",
        "deploy-hook" => "Deploy hook",
        "api" => "API",
        "cli" => "CLI upload",
        other => other,
    }
}

impl Message {
    fn icon(&self) -> &'static str {
        match self.severity.as_str() {
            _ if self.ok => "✅",
            "critical" => "🚨",
            "warning" => "⚠️",
            _ => "ℹ️",
        }
    }

    fn color(&self) -> u32 {
        match self.severity.as_str() {
            _ if self.ok => 0x0022_c55e,
            "critical" => 0x00ef_4444,
            "warning" => 0x00f5_9e0b,
            _ => 0x003b_82f6,
        }
    }

    fn sender(&self) -> &str {
        if self.brand.is_empty() { "Serve" } else { &self.brand }
    }

    fn open(&self) -> String {
        format!("Open in {}", self.sender())
    }

    /// Nothing anyone has to do something about.
    fn calm(&self) -> bool {
        self.ok || self.severity == "info"
    }

    /// Where it happened, like "Shop / production / api".
    fn place(&self) -> String {
        let at = joined([&self.project, &self.environment, &self.service].into_iter().filter_map(name).map(str::to_owned), " / ");
        if at.is_empty() { name(&self.server).unwrap_or(&self.organization.name).to_owned() } else { at }
    }

    /// The details as label and value, in the order they read best: where it happened, then what the
    /// event carries. Every channel that can show them does.
    pub fn facts(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut add = |label: &str, value: Option<String>| {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                let long = value.chars().count() > 300;
                out.push((label.into(), if long { format!("{}…", cut(&value, 299)) } else { value }));
            }
        };
        let text = |key: &str| self.data[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let count = |key: &str| number(&self.data[key]);
        add("Project", name(&self.project).map(str::to_owned));
        add("Environment", name(&self.environment).map(str::to_owned));
        add("Service", name(&self.service).map(str::to_owned));
        add("Server", name(&self.server).map(str::to_owned));
        let commit = text("commit");
        let subject = text("commitMessage").and_then(|m| m.lines().next().map(str::to_owned)).unwrap_or_default();
        add("Commit", commit.as_ref().map(|c| joined([cut(c, 7), subject], " ")));
        add("Branch", text("branch"));
        add("Author", text("author"));
        add("Trigger", text("trigger").map(|t| started_by(&t).to_owned()));
        add("Started by", text("startedBy"));
        if commit.is_none() {
            add("Image", text("image").filter(|i| !i.starts_with("serve/")));
        }
        add(if self.ok { "Took" } else { "Ran for" }, count("durationSeconds").map(duration));
        add("Running", self.data["keptPreviousVersion"].as_bool().map(|kept| if kept { "The previous version keeps running" } else { "Nothing: the service is down" }.to_owned()));
        add("Live at", text("liveUrl"));
        add("File", text("filename"));
        add("Size", count("size").map(bytes));
        add("Offsite copy", text("s3"));
        add("Down for", count("downMinutes").map(|m| duration(m * 60.0)));
        add("Exit code", count("exitCode").map(|n| n.to_string()));
        add("Domains", self.data["domains"].as_array().map(|d| d.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
        add("Expires", text("expiresAt").and_then(|t| DateTime::parse_from_rfc3339(&t).ok()).map(|t| t.with_timezone(&Utc).format("%a, %d %b %Y").to_string()));
        let after = count("nowPercent").map(|n| format!(", {n}% after cleanup")).unwrap_or_default();
        add("Disk used", count("percent").map(|n| format!("{n}%{after}")));
        add("Freed", count("reclaimedBytes").filter(|n| *n != 0.0).map(bytes));
        if let (Some(limit), Some(used), Some(max)) = (text("limit"), count("used"), count("max")) {
            add("Usage", Some(format!("{used} of {max} {limit}")));
        }
        let versions = text("from").zip(text("to")).or_else(|| text("current").zip(text("latest")));
        add("Version", versions.map(|(from, to)| format!("{from} → {to}")));
        out
    }

    /// The end of an error, where the cause usually is.
    pub fn excerpt(&self, max: usize) -> Option<String> {
        let error = self.error.as_deref().map(str::trim).filter(|e| !e.is_empty() && *e != self.body.trim())?;
        let length = error.chars().count();
        Some(if length > max { format!("…{}", error.chars().skip(length - (max - 1)).collect::<String>()) } else { error.to_owned() })
    }

    fn plain(&self) -> String {
        let facts = self.facts().iter().map(|(l, v)| format!("{l}: {v}")).collect::<Vec<_>>().join("\n");
        joined([format!("{} {}", self.icon(), self.title), self.body.clone(), facts, self.url.clone().unwrap_or_default()], "\n")
    }

    /// The documented body of a webhook, version 1.
    fn webhook(&self) -> Value {
        json!({
            "version": 1, "id": self.id, "event": self.event, "occurredAt": self.occurred_at, "severity": self.severity, "ok": self.ok, "status": self.status,
            "title": self.title, "body": self.body, "error": self.error, "url": self.url, "organization": self.organization, "project": self.project,
            "environment": self.environment, "service": self.service, "server": self.server, "deployment": self.deployment, "data": self.data,
        })
    }

    /// The name on-call services keep an alert under.
    fn alert(&self) -> String {
        let about = self.service.as_ref().or(self.server.as_ref()).map_or(&self.id, |n| &n.id);
        self.dedup_key.clone().unwrap_or_else(|| format!("{}:{about}", self.event))
    }

    /// Simple HTML, for Telegram and Matrix.
    fn rich(&self, line: &str, error: usize, place: bool) -> String {
        let facts = self.facts().iter().map(|(l, v)| format!("<b>{}:</b> {}", escaped(l), escaped(v))).collect::<Vec<_>>().join(line);
        joined(
            [
                format!("{} <b>{}</b>", self.icon(), escaped(&self.title)),
                escaped(&self.body).replace('\n', line),
                facts,
                self.excerpt(error).map(|e| format!("<pre>{}</pre>", escaped(&e))).unwrap_or_default(),
                if place { format!("<i>{}</i>", escaped(&format!("{} · {}", self.event_label, self.place()))) } else { String::new() },
                self.url.as_ref().map(|u| format!("<a href=\"{}\">{}</a>", escaped(u), escaped(&self.open()))).unwrap_or_default(),
            ],
            line,
        )
    }
}

/// Values between commas, semicolons or spaces.
pub fn list(value: &str, max: usize) -> Vec<String> {
    value.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|v| !v.is_empty()).take(max).map(str::to_owned).collect()
}

/// "Name: value" lines. Refuses names HTTP does not allow and headers the sender controls.
pub fn headers(text: &str) -> Result<Vec<(String, String)>, String> {
    const OWN: [&str; 6] = ["host", "content-length", "transfer-encoding", "connection", "x-serve-signature", "x-serve-timestamp"];
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').filter(|(n, _)| !n.is_empty()).ok_or_else(|| format!("Header line \"{}\" needs the form Name: value.", cut(line, 40)))?;
        let (name, value) = (name.trim(), value.trim());
        if reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(format!("\"{name}\" is not a valid header name."));
        }
        if OWN.iter().any(|o| name.eq_ignore_ascii_case(o)) {
            return Err(format!("Serve sets the {name} header itself."));
        }
        out.retain(|(n, _)| n != name);
        out.push((name.into(), value.into()));
    }
    Ok(out)
}

/// The Telegram topic of an event, from "deploy=12, backup.failed=15": the longest name that is the
/// event or the start of it wins.
fn topic(map: &str, event: &str) -> Option<i64> {
    let pairs = map.split([',', '\n']).filter_map(|p| {
        let (key, topic) = p.split_once('=')?;
        let key = key.trim().trim_end_matches('.');
        let covers = event == key || event.strip_prefix(key).is_some_and(|rest| rest.starts_with('.'));
        covers.then_some((key.len(), topic.trim().parse().ok()?))
    });
    pairs.max_by_key(|(length, _)| *length).map(|(_, topic)| topic)
}

/// Leaves out what is null, at the top and in the objects given.
fn compact(mut v: Value) -> Value {
    if let Some(map) = v.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    v
}

fn post(url: String, trusted: bool, body: Value) -> Ask {
    Ask { url, method: "POST", headers: vec![("content-type".into(), "application/json".into())], body: compact(body).to_string(), trusted }
}

fn one(ask: Ask) -> Plan {
    Plan::Http(vec![ask])
}

const ONLY_PROBLEMS: Plan = Plan::Skip("On-call channels only receive problems and their recoveries.");

/// The requests a channel needs, as its provider's documentation asks for them.
pub fn plan(kind: &str, config: &Config, m: &Message, now: DateTime<Utc>) -> Result<Plan, String> {
    let c = |key: &str| config.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    let some = |key: &str| Some(c(key)).filter(|v| !v.is_empty());
    let title = format!("{} {}", m.icon(), m.title);
    let foot = format!("{} · {}", m.event_label, m.place());
    let text = if m.body.is_empty() { &m.event_label } else { &m.body };
    let short = |v: &str| v.chars().count() <= 40;
    Ok(match kind {
        "email" => Plan::Email(list(&c("to"), 20)),
        "discord" => {
            let mut fields: Vec<Value> = m.facts().iter().take(24).map(|(l, v)| json!({ "name": cut(l, 256), "value": cut(v, 1024), "inline": short(v) })).collect();
            if let Some(e) = m.excerpt(1000) {
                fields.push(json!({ "name": "Error", "value": format!("```\n{}\n```", e.replace("```", "ˋˋˋ")), "inline": false }));
            }
            let link = m.url.as_ref().map(|u| format!("[{}]({u})", m.open())).unwrap_or_default();
            let embed = compact(json!({
                "author": { "name": cut(&format!("{} · {}", m.sender(), m.event_label), 256) },
                "title": cut(&title, 256),
                "description": Some(joined([cut(&m.body, 3000), link], "\n\n")).filter(|d| !d.is_empty()),
                "url": m.url,
                "color": m.color(),
                "fields": fields,
                "timestamp": m.occurred_at,
                "footer": { "text": cut(&m.place(), 2048) },
            }));
            one(post(c("webhookUrl"), false, json!({ "username": some("username"), "allowed_mentions": { "parse": [] }, "embeds": [embed] })))
        }
        "slack" => {
            // Slack treats these as markup.
            let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            let words = |text: String| json!({ "type": "mrkdwn", "text": text });
            let section = |text: String| json!({ "type": "section", "text": words(text) });
            let head = format!("{} *{}*", m.icon(), esc(&m.title));
            let mut blocks = vec![section(joined([head, cut(&esc(&m.body), 2900)], "\n"))];
            let facts: Vec<Value> = m.facts().iter().take(10).map(|(l, v)| words(format!("*{}*\n{}", esc(l), cut(&esc(v), 1900)))).collect();
            if !facts.is_empty() {
                blocks.push(json!({ "type": "section", "fields": facts }));
            }
            blocks.extend(m.excerpt(2800).map(|e| section(format!("```{}```", esc(&e)))));
            let button = |u: &String| json!({ "type": "actions", "elements": [{ "type": "button", "text": { "type": "plain_text", "text": m.open() }, "url": u }] });
            blocks.extend(m.url.as_ref().map(button));
            let link = m.url.as_ref().map(|u| format!(" · <{u}|{}>", m.open())).unwrap_or_default();
            blocks.push(json!({ "type": "context", "elements": [words(format!("{}{link}", esc(&foot)))] }));
            one(post(c("webhookUrl"), false, json!({ "text": title, "blocks": blocks })))
        }
        "mattermost" | "rocketchat" => {
            let error = m.excerpt(900).map(|e| format!("```\n{e}\n```")).unwrap_or_default();
            let attachment = compact(json!({
                "fallback": m.title,
                "color": format!("#{:06x}", m.color()),
                "title": m.event_label,
                "title_link": m.url,
                "text": joined([m.body.clone(), error, m.place()], "\n"),
                "fields": m.facts().iter().map(|(l, v)| json!({ "title": l, "value": v, "short": short(v) })).collect::<Vec<_>>(),
            }));
            let mattermost = kind == "mattermost";
            one(post(
                c("webhookUrl"),
                false,
                json!({
                    "username": some("username").filter(|_| mattermost),
                    "alias": (!mattermost).then(|| m.sender()),
                    "channel": some("channel"),
                    "text": format!("{} **{}**", m.icon(), m.title),
                    "attachments": [attachment],
                }),
            ))
        }
        "teams" => {
            let color = if m.ok {
                "Good"
            } else if m.severity == "info" {
                "Default"
            } else {
                "Attention"
            };
            let mut body = vec![json!({ "type": "TextBlock", "size": "Medium", "weight": "Bolder", "wrap": true, "text": title, "color": color })];
            if !m.body.is_empty() {
                body.push(json!({ "type": "TextBlock", "wrap": true, "text": m.body }));
            }
            let facts: Vec<Value> = m.facts().iter().map(|(l, v)| json!({ "title": l, "value": v })).collect();
            if !facts.is_empty() {
                body.push(json!({ "type": "FactSet", "facts": facts }));
            }
            body.extend(m.excerpt(900).map(|e| json!({ "type": "TextBlock", "wrap": true, "fontType": "Monospace", "size": "Small", "text": e })));
            body.push(json!({ "type": "TextBlock", "wrap": true, "isSubtle": true, "spacing": "Small", "text": foot }));
            let actions: Vec<Value> = m.url.iter().map(|u| json!({ "type": "Action.OpenUrl", "title": m.open(), "url": u })).collect();
            let card = json!({ "$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.4", "body": body, "actions": actions });
            let attachment = json!({ "contentType": "application/vnd.microsoft.card.adaptive", "contentUrl": null, "content": card });
            one(post(c("webhookUrl"), false, json!({ "type": "message", "attachments": [attachment] })))
        }
        "googlechat" => {
            let text = joined(
                [
                    format!("{} *{}*", m.icon(), m.title),
                    m.body.clone(),
                    m.facts().iter().map(|(l, v)| format!("*{l}:* {v}")).collect::<Vec<_>>().join("\n"),
                    m.excerpt(900).map(|e| format!("```{e}```")).unwrap_or_default(),
                    format!("_{foot}_"),
                    m.url.as_ref().map(|u| format!("<{u}|{}>", m.open())).unwrap_or_default(),
                ],
                "\n",
            );
            let mut ask = post(c("webhookUrl"), false, json!({ "text": text }));
            ask.headers = vec![("content-type".into(), "application/json; charset=UTF-8".into())];
            one(ask)
        }
        "telegram" => one(post(
            format!("https://api.telegram.org/bot{}/sendMessage", c("botToken")),
            true,
            json!({
                "chat_id": c("chatId"),
                "message_thread_id": topic(&c("threadMap"), &m.event).or_else(|| c("threadId").parse().ok()),
                "text": cut(&m.rich("\n", 1500, true), 4096),
                "parse_mode": "HTML",
                "link_preview_options": { "is_disabled": true },
            }),
        )),
        "matrix" => {
            let transaction = format!("serve-{}-{}", m.id, crate::common::ids::new_id());
            let room = component(&c("roomId"));
            let mut ask = post(
                format!("{}/_matrix/client/v3/rooms/{room}/send/m.room.message/{}", c("homeserver").trim_end_matches('/'), component(&transaction)),
                false,
                json!({
                    "msgtype": if m.calm() { "m.notice" } else { "m.text" },
                    "body": m.plain(),
                    "format": "org.matrix.custom.html",
                    "formatted_body": m.rich("<br>", 900, false),
                }),
            );
            ask.method = "PUT";
            ask.headers.push(("authorization".into(), format!("Bearer {}", c("accessToken"))));
            one(ask)
        }
        "ntfy" => {
            const PUBLIC: &str = "https://ntfy.sh";
            let server = some("server").unwrap_or_else(|| PUBLIC.into()).trim_end_matches('/').to_owned();
            let (priority, tag) = match m.severity.as_str() {
                _ if m.ok => (3, "white_check_mark"),
                "critical" => (5, "rotating_light"),
                "warning" => (4, "warning"),
                _ => (3, "information_source"),
            };
            let trusted = server == PUBLIC;
            let mut ask = post(server, trusted, json!({ "topic": c("topic"), "title": m.title, "message": text, "priority": priority, "tags": [tag], "click": m.url }));
            ask.headers.extend(some("token").map(|t| ("authorization".into(), format!("Bearer {t}"))));
            one(ask)
        }
        "gotify" => {
            let message = m.url.as_ref().map_or_else(|| text.clone(), |u| format!("{}\n\n{u}", m.body).trim().to_owned());
            let priority = if m.calm() {
                4
            } else if m.severity == "critical" {
                9
            } else {
                7
            };
            let extras = m.url.as_ref().map(|u| json!({ "client::notification": { "click": { "url": u } } }));
            let url = format!("{}/message", c("server").trim_end_matches('/'));
            let mut ask = post(url, false, json!({ "title": m.title, "message": message, "priority": priority, "extras": extras }));
            ask.headers.push(("x-gotify-key".into(), c("token")));
            one(ask)
        }
        "pushover" => one(post(
            "https://api.pushover.net/1/messages.json".into(),
            true,
            json!({
                "token": c("token"), "user": c("user"), "device": some("device"), "title": cut(&m.title, 250), "message": cut(text, 1024),
                "url": m.url, "url_title": m.url.as_ref().map(|_| m.open()), "priority": if m.calm() { 0 } else { 1 },
                "timestamp": DateTime::parse_from_rfc3339(&m.occurred_at).map_or(now.timestamp(), |t| t.timestamp()),
            }),
        )),
        "pushbullet" => {
            let kind = if m.url.is_some() { "link" } else { "note" };
            let body = json!({ "type": kind, "title": m.title, "body": text, "url": m.url, "channel_tag": some("channelTag") });
            let mut ask = post("https://api.pushbullet.com/v2/pushes".into(), true, body);
            ask.headers.push(("access-token".into(), c("accessToken")));
            one(ask)
        }
        // A success resolves the alert its failure opened; with nothing to resolve there is nobody to call.
        "pagerduty" | "opsgenie" if m.ok && m.dedup_key.is_none() => ONLY_PROBLEMS,
        "pagerduty" => {
            let mut body = json!({ "routing_key": c("routingKey"), "event_action": if m.ok { "resolve" } else { "trigger" }, "dedup_key": m.alert() });
            if !m.ok {
                let severity = if matches!(m.severity.as_str(), "critical" | "warning") { &m.severity } else { "info" };
                body["payload"] = compact(json!({
                    "summary": cut(&m.title, 1024),
                    "source": name(&m.server).or(name(&m.service)).unwrap_or("serve"),
                    "severity": severity,
                    "timestamp": m.occurred_at,
                    "component": name(&m.service),
                    "group": name(&m.project),
                    "class": m.event,
                    "custom_details": { "body": m.body, "error": m.error, "environment": name(&m.environment), "organization": m.organization.name },
                }));
                body["client"] = json!(m.sender());
                body["client_url"] = json!(m.url);
                body["links"] = m.url.iter().map(|u| json!({ "href": u, "text": m.open() })).collect();
            }
            one(post("https://events.pagerduty.com/v2/enqueue".into(), true, body))
        }
        "opsgenie" => {
            let base = if c("region") == "eu" { "https://api.eu.opsgenie.com" } else { "https://api.opsgenie.com" };
            let alias = cut(&m.alert(), 512);
            let mut ask = if m.ok {
                post(format!("{base}/v2/alerts/{}/close?identifierType=alias", component(&alias)), true, json!({ "source": m.sender(), "note": m.title }))
            } else {
                let of = |n: &Option<Named>| name(n).unwrap_or_default().to_owned();
                let tags: Vec<&str> = std::iter::once(m.event.as_str()).chain(name(&m.environment)).collect();
                let priority = match m.severity.as_str() {
                    "critical" => "P1",
                    "warning" => "P3",
                    _ => "P5",
                };
                let body = json!({
                    "message": cut(&m.title, 130),
                    "alias": alias,
                    "description": cut(&joined([m.body.clone(), m.url.clone().unwrap_or_default()], "\n\n"), 15_000),
                    "priority": priority,
                    "source": m.sender(),
                    "entity": name(&m.service).or(name(&m.server)),
                    "tags": tags,
                    "responders": some("responders").map(|r| json!([{ "name": r, "type": "team" }])),
                    "details": { "project": of(&m.project), "environment": of(&m.environment), "service": of(&m.service), "server": of(&m.server) },
                });
                post(format!("{base}/v2/alerts"), true, body)
            };
            ask.headers.push(("authorization".into(), format!("GenieKey {}", c("apiKey"))));
            one(ask)
        }
        "twilio" => {
            let (sid, from) = (c("accountSid"), c("from"));
            let login = STANDARD.encode(format!("{sid}:{}", c("authToken")));
            let head = format!("{}: {}", if m.ok { "OK".into() } else { m.severity.to_uppercase() }, m.title);
            let text = cut(&joined([head, m.body.clone(), m.url.clone().unwrap_or_default()], "\n"), 1600);
            let sender = if from.starts_with("MG") { "MessagingServiceSid" } else { "From" };
            let asks = list(&c("to"), 10).into_iter().map(|to| Ask {
                url: format!("https://api.twilio.com/2010-04-01/Accounts/{}/Messages.json", component(&sid)),
                method: "POST",
                headers: vec![("content-type".into(), "application/x-www-form-urlencoded".into()), ("authorization".into(), format!("Basic {login}"))],
                body: form_urlencoded::Serializer::new(String::new()).append_pair("To", &to).append_pair("Body", &text).append_pair(sender, &from).finish(),
                trusted: true,
            });
            Plan::Http(asks.collect())
        }
        // Webhooks, also those saved before channels had a kind of their own.
        _ => {
            let body = m.webhook().to_string();
            let mut own: Vec<(String, String)> =
                [("content-type", "application/json"), ("user-agent", "Serve-Webhook/1"), ("x-serve-event", &m.event), ("x-serve-delivery", &m.id)]
                    .map(|(k, v)| (k.into(), v.into()))
                    .into();
            for (k, v) in headers(config.get("headers").and_then(Value::as_str).unwrap_or_default())? {
                own.retain(|(n, _)| !n.eq_ignore_ascii_case(&k));
                own.push((k, v));
            }
            if let Some(secret) = some("secret") {
                let at = now.timestamp();
                own.push(("x-serve-timestamp".into(), at.to_string()));
                own.push(("x-serve-signature".into(), format!("sha256={}", sign(&secret, at, &body))));
            }
            let method = match c("method").as_str() {
                "PUT" => "PUT",
                "PATCH" => "PATCH",
                _ => "POST",
            };
            one(Ask { url: c("url"), method, headers: own, body, trusted: false })
        }
    })
}

/// HMAC-SHA256 of "<timestamp>.<body>", in hex.
fn sign(secret: &str, timestamp: i64, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("a key of any length is fine");
    mac.update(format!("{timestamp}.{body}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}
