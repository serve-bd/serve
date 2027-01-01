//! People and tools that hear about a page's incidents.

use std::{net::IpAddr, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use rand::RngCore;
use reqwest::{
    Method,
    header::{CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT},
};
use serde_json::{Map, Value, json};
use sqlx::{FromRow, types::Json};
use url::Url;

use super::{
    Level, Page, Words, impact_text, iso, offers,
    view::{Component, NOTICE, Notice},
};
use crate::{
    App,
    actions::is_email,
    common::{
        ids::new_id,
        net::{self, component},
        settings,
    },
    notify::{
        Event, To,
        email::{self, Content},
        notify,
    },
};

/// A webhook that fails so often in a row is gone: whoever had it took it away.
const MOST_FAILURES: i32 = 10;
/// An address that nobody confirmed is forgotten after this.
const UNCONFIRMED: TimeDelta = TimeDelta::days(7);

pub const KINDS: [&str; 4] = ["email", "slack", "discord", "webhook"];

#[derive(Debug, Clone, FromRow)]
pub struct Subscriber {
    pub id: String,
    pub page_id: String,
    pub kind: String,
    target: String,
    component_ids: Json<Vec<String>>,
    confirmed: bool,
    token: String,
    failures: i32,
}

const SUBSCRIBER: &str = "select id, page_id, kind, target, component_ids, confirmed, token, failures from status_subscriber";

pub async fn email_is_ready(app: &App) -> sqlx::Result<bool> {
    settings::email_configured(&app.db).await
}

/// What a visitor can subscribe with now. Only a public page sends to addresses: they hear of it without its password.
pub async fn options(app: &App, page: &Page) -> sqlx::Result<Value> {
    let o = offers(&page.subscribe);
    let open = |kind: &str| page.visibility == "public" && o[kind] == true;
    Ok(json!({
        "email": open("email") && email_is_ready(app).await?, "slack": open("slack"), "discord": open("discord"), "webhook": open("webhook"), "rss": o["rss"],
        "components": o["components"],
    }))
}

/// A chat's webhook goes to that chat, whatever a visitor writes.
fn chat_problem(kind: &str, url: &str) -> Option<&'static str> {
    let Ok(url) = Url::parse(url) else { return Some("That is not a valid URL.") };
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Some("Use the https:// webhook URL.");
    }
    let host = url.host_str().unwrap_or_default();
    if kind == "slack" {
        return (host != "hooks.slack.com" || !url.path().starts_with("/services/")).then_some("A Slack webhook URL starts with https://hooks.slack.com/services/.");
    }
    let host = host.strip_prefix("ptb.").or_else(|| host.strip_prefix("canary.")).unwrap_or(host);
    (!matches!(host, "discord.com" | "discordapp.com") || !url.path().starts_with("/api/webhooks/"))
        .then_some("A Discord webhook URL starts with https://discord.com/api/webhooks/.")
}

/// An address as the dashboard shows it: a webhook's has a secret in it.
pub fn masked(app: &App, kind: &str, target: &str) -> String {
    if kind == "email" {
        return target.to_owned();
    }
    let url = app.cipher.decrypt(target).and_then(|t| Url::parse(&t).ok());
    url.and_then(|u| Some(format!("{}{}/…", u.host_str()?, u.port().map(|p| format!(":{p}")).unwrap_or_default()))).unwrap_or_else(|| "…".into())
}

fn new_token() -> String {
    let mut out = [0; 24];
    rand::rng().fill_bytes(&mut out);
    URL_SAFE_NO_PAD.encode(out)
}

/// Why someone could not subscribe.
pub enum Refused {
    Told(String),
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Refused {
    fn from(e: E) -> Self {
        Self::Failed(e.into())
    }
}

/// An email address first gets a link to confirm, so nobody is signed up by someone else. A webhook gets a message, and
/// is kept when it takes it. The answer: "check-email", "subscribed" or "already".
pub async fn subscribe(app: &App, page: &Page, kind: &str, target: &str, chosen: &[String]) -> Result<&'static str, Refused> {
    let told = |why: &str| Err(Refused::Told(why.into()));
    let o = options(app, page).await?;
    if !KINDS.contains(&kind) || o[kind] != true {
        return told("This way to subscribe is not offered here.");
    }
    let target = if kind == "email" { target.trim().to_lowercase() } else { target.trim().to_owned() };
    if target.is_empty() {
        return told(if kind == "email" { "Enter your email address." } else { "Enter the webhook URL." });
    }
    if target.len() > 2000 {
        return told("That is too long.");
    }
    match kind {
        "email" if !is_email(&target) => return told("Enter a valid email address."),
        "slack" | "discord" => {
            if let Some(why) = chat_problem(kind, &target) {
                return told(why);
            }
        }
        "webhook" => match Url::parse(&target) {
            Err(_) => return told("That is not a valid URL."),
            Ok(u) if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() => return told("Use an https:// URL without a user name or password."),
            Ok(_) => {}
        },
        _ => {}
    }
    let mut components: Vec<String> = Vec::new();
    if o["components"] == true {
        let known: Vec<String> = Component::of(app, &page.id).await?.into_iter().map(|c| c.id).collect();
        for id in chosen.iter().filter(|id| known.contains(id)) {
            if !components.contains(id) {
                components.push(id.clone());
            }
        }
    }
    let mark = app.cipher.sign(&format!("status-subscriber:{kind}:{target}"));
    let old: Option<Subscriber> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SUBSCRIBER} where page_id = $1 and target_hash = $2"))).bind(&page.id).bind(&mark).fetch_optional(&app.db).await?;
    if let Some(old) = &old {
        // What they chose last counts.
        sqlx::query("update status_subscriber set component_ids = $2 where id = $1").bind(&old.id).bind(Json(&components)).execute(&app.db).await?;
        if old.confirmed {
            return Ok("already");
        }
    }
    let add = async |target: &str, token: &str, confirmed: bool| {
        sqlx::query(
            "insert into status_subscriber (id, page_id, kind, target, target_hash, component_ids, token, confirmed) values ($1, $2, $3, $4, $5, $6, $7, $8) on conflict do nothing",
        )
        .bind(new_id())
        .bind(&page.id)
        .bind(kind)
        .bind(target)
        .bind(&mark)
        .bind(Json(&components))
        .bind(token)
        .bind(confirmed)
        .execute(&app.db)
        .await
    };
    let brand = Brand::of(app, page).await?;
    if kind == "email" {
        let token = old.map_or_else(new_token, |o| o.token);
        add(&target, &token, false).await?;
        confirm_mail(app, page, &brand, &target, &token).await?;
        return Ok("check-email");
    }
    let m = Message {
        event: "subscribed",
        title: format!("Subscribed to {}", page.name),
        state: brand.words.get("sub.done").to_owned(),
        impact: None,
        text: format!("This {} now gets the incidents and maintenance of {}.", if kind == "webhook" { "webhook" } else { "channel" }, page.name),
        level: Level::Operational,
        about: None,
        page: brand,
    };
    if let Err(why) = post(kind, &target, &m).await {
        return Err(Refused::Told(format!("The webhook did not take a test message: {why}")));
    }
    add(&app.cipher.encrypt(&target), &new_token(), true).await?;
    Ok("subscribed")
}

async fn confirm_mail(app: &App, page: &Page, brand: &Brand, to: &str, token: &str) -> anyhow::Result<()> {
    let (heading, url) = (format!("Confirm your subscription to {}", page.name), format!("{}/confirm?token={}", brand.url, component(token)));
    let content = Content {
        brand: &page.name,
        logo: brand.logo_url.as_deref(),
        accent: brand.accent.as_deref(),
        heading: &heading,
        paragraphs: vec![format!("Someone, hopefully you, asked to get incident and maintenance updates of {} at this address.", page.name)],
        action: Some(("Confirm", &url)),
        note: Some("If it was not you, ignore this email: nothing is sent until the address is confirmed."),
        ..Content::default()
    };
    email::send(app, to, &heading, &content, &[]).await
}

/// The subscriber of a link in an email, with the page.
pub async fn by_token(app: &App, token: &str) -> sqlx::Result<Option<(Subscriber, Page)>> {
    if token.is_empty() || token.len() > 100 {
        return Ok(None);
    }
    let found: Option<Subscriber> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{SUBSCRIBER} where token = $1"))).bind(token).fetch_optional(&app.db).await?;
    let Some(s) = found else { return Ok(None) };
    Ok(Page::find(app, &s.page_id).await?.map(|p| (s, p)))
}

pub async fn confirm(app: &App, id: &str) -> sqlx::Result<()> {
    sqlx::query("update status_subscriber set confirmed = true where id = $1").bind(id).execute(&app.db).await.map(drop)
}

pub async fn remove(app: &App, id: &str) -> sqlx::Result<()> {
    sqlx::query("delete from status_subscriber where id = $1").bind(id).execute(&app.db).await.map(drop)
}

pub async fn prune(app: &App) -> sqlx::Result<()> {
    sqlx::query("delete from status_subscriber where not confirmed and created_at < $1").bind(Utc::now() - UNCONFIRMED).execute(&app.db).await.map(drop)
}

/* Messages */

/// What a message has of its page.
struct Brand {
    name: String,
    url: String,
    /// None when a chat could not load them.
    icon_url: Option<String>,
    logo_url: Option<String>,
    accent: Option<String>,
    words: Words,
}

/// A picture that a chat or a mail program can load: on a public name over HTTPS.
fn public_picture(url: Option<String>) -> Option<String> {
    url.filter(|u| {
        let Ok(u) = Url::parse(u) else { return false };
        let host = u.host_str().unwrap_or_default();
        let plain = host.trim_start_matches('[').trim_end_matches(']');
        u.scheme() == "https" && host.contains('.') && !host.ends_with(".local") && !host.ends_with(".internal") && plain.parse::<IpAddr>().is_err()
    })
}

impl Brand {
    async fn of(app: &App, page: &Page) -> sqlx::Result<Self> {
        let (url, design) = (page.url(app).await?, page.design());
        Ok(Self {
            name: page.name.clone(),
            icon_url: public_picture(Some(page.icon_url(app, &url).await?)),
            logo_url: public_picture(page.logo_url(&url, false)),
            accent: design["accent"].as_str().map(str::to_owned),
            words: Words::of(&design),
            url,
        })
    }
}

/// The incident or window of a message.
struct About {
    id: String,
    kind: &'static str,
    impact: Option<String>,
    components: Vec<String>,
    starts_at: Option<DateTime<Utc>>,
    ends_at: Option<DateTime<Utc>>,
    resolved_at: Option<DateTime<Utc>>,
}

struct Message {
    page: Brand,
    event: &'static str,
    title: String,
    /// In the page's words.
    state: String,
    /// None for maintenance, and when it is over.
    impact: Option<&'static str>,
    text: String,
    level: Level,
    about: Option<About>,
}

fn dot(level: Level) -> &'static str {
    match level {
        Level::Maintenance => "🔧",
        Level::Degraded => "🟡",
        Level::Partial => "🟠",
        Level::Major => "🔴",
        _ => "🟢",
    }
}

fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

fn utc(t: DateTime<Utc>) -> String {
    t.format("%a, %d %b %Y %H:%M:%S UTC").to_string()
}

impl Message {
    /// The times of a maintenance that is not over.
    fn window(&self) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let a = self.about.as_ref().filter(|a| a.kind == "maintenance" && self.level != Level::Operational)?;
        Some((a.starts_at?, a.ends_at?))
    }

    fn affected(&self) -> Option<String> {
        self.about.as_ref().filter(|a| !a.components.is_empty()).map(|a| a.components.join(", "))
    }

    fn about(&self) -> Value {
        self.about.as_ref().map_or(Value::Null, |a| {
            json!({
                "id": a.id, "kind": a.kind, "impact": a.impact, "components": a.components, "startsAt": a.starts_at.map(iso), "endsAt": a.ends_at.map(iso),
                "resolvedAt": a.resolved_at.map(iso),
            })
        })
    }

    /// The page is the sender. Times show in each reader's own zone.
    fn discord(&self) -> Value {
        let (p, w) = (&self.page, &self.page.words);
        let field = |name: &str, value: String, inline: bool| json!({ "name": w.get(name), "value": value, "inline": inline });
        let mut fields = vec![field("msg.status", format!("{} {}", dot(self.level), self.state), true)];
        fields.extend(self.impact.map(|i| field("msg.impact", i.into(), true)));
        fields.extend(self.affected().map(|a| field("msg.affected", cut(&a, 1000), false)));
        if let Some((from, to)) = self.window() {
            let (from, to) = (from.timestamp(), to.timestamp());
            fields.extend([field("msg.starts", format!("<t:{from}:f> (<t:{from}:R>)"), true), field("msg.ends", format!("<t:{to}:f>"), true)]);
        }
        let host = Url::parse(&p.url).ok().and_then(|u| Some(format!("{}{}", u.host_str()?, u.port().map(|n| format!(":{n}")).unwrap_or_default()))).unwrap_or_default();
        let mut embed = Map::from_iter([("title".to_owned(), json!(cut(&self.title, 256))), ("url".to_owned(), json!(p.url))]);
        if !self.text.is_empty() {
            embed.insert("description".into(), cut(&self.text, 4000).into());
        }
        embed.insert("color".into(), u32::from_str_radix(&self.level.color()[1..], 16).unwrap_or_default().into());
        embed.insert("fields".into(), fields.into());
        embed.insert("footer".into(), json!({ "text": cut(&format!("{} · {host}", w.get("msg.view")), 2048) }));
        embed.insert("timestamp".into(), iso(Utc::now()).into());
        let mut out = json!({ "username": cut(&p.name, 80) });
        if let Some(icon) = &p.icon_url {
            out["avatar_url"] = icon.as_str().into();
        }
        out["embeds"] = json!([embed]);
        out["allowed_mentions"] = json!({ "parse": [] });
        out
    }

    fn slack(&self) -> Value {
        let (p, w) = (&self.page, &self.page.words);
        let safe = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let date = |t: DateTime<Utc>| format!("<!date^{}^{{date_short_pretty}} {{time}}|{}>", t.timestamp(), utc(t));
        let text = |t: String| json!({ "type": "mrkdwn", "text": t });
        let field = |name: &str, value: String| text(format!("*{}*\n{value}", w.get(name)));
        let mut fields = vec![field("msg.status", format!("{} {}", dot(self.level), safe(&self.state)))];
        fields.extend(self.impact.map(|i| field("msg.impact", safe(i))));
        fields.extend(self.affected().map(|a| text(cut(&format!("*{}*\n{}", w.get("msg.affected"), safe(&a)), 1900))));
        if let Some((from, to)) = self.window() {
            fields.extend([field("msg.starts", date(from)), field("msg.ends", date(to))]);
        }
        let mut head: Vec<Value> = p.icon_url.iter().map(|i| json!({ "type": "image", "image_url": i, "alt_text": p.name })).collect();
        head.push(text(format!("*{}*", safe(&p.name))));
        let body = if self.text.is_empty() { String::new() } else { format!("\n{}", cut(&safe(&self.text), 2800)) };
        let blocks = json!([
            { "type": "context", "elements": head },
            { "type": "section", "text": text(format!("*<{}|{}>*{body}", p.url, safe(&self.title))) },
            { "type": "section", "fields": fields },
            { "type": "actions", "elements": [{ "type": "button", "text": { "type": "plain_text", "text": cut(w.get("msg.view"), 75) }, "url": p.url }] },
        ]);
        let mut out = json!({ "text": format!("{} · {}", self.title, self.state), "username": p.name });
        if let Some(icon) = &p.icon_url {
            out["icon_url"] = icon.as_str().into();
        }
        out["attachments"] = json!([{ "color": self.level.color(), "blocks": blocks }]);
        out
    }

    /// Everything as data, for tools that draw it themselves.
    fn plain(&self) -> Value {
        let p = &self.page;
        json!({
            "page": { "name": p.name, "url": p.url, "iconUrl": p.icon_url, "logoUrl": p.logo_url, "accent": p.accent }, "event": self.event, "title": self.title, "state": self.state,
            "impact": self.impact, "level": self.level, "color": self.level.color(), "message": self.text, "url": p.url, "incident": self.about(),
        })
    }
}

/// Posts a message. An error says why it was not taken.
async fn post(kind: &str, url: &str, m: &Message) -> Result<(), String> {
    let body = match kind {
        "slack" => m.slack(),
        "discord" => m.discord(),
        _ => m.plain(),
    };
    let headers = HeaderMap::from_iter([(CONTENT_TYPE, HeaderValue::from_static("application/json")), (USER_AGENT, HeaderValue::from_static("Serve status page"))]);
    let (status, said) = net::send(Method::POST, url, headers, Some(body.to_string()), Duration::from_secs(10)).await.map_err(|e| format!("{e:#}"))?;
    if status.is_success() {
        return Ok(());
    }
    Err(format!("it answered {}{}", status.as_u16(), if said.is_empty() { said } else { format!(": {}", cut(&said, 120)) }))
}

async fn mail(app: &App, s: &Subscriber, m: &Message) -> anyhow::Result<()> {
    let (p, w) = (&m.page, &m.page.words);
    let unsubscribe = format!("{}/unsubscribe?token={}", p.url, component(&s.token));
    let badge = m.impact.map_or_else(|| m.state.clone(), |i| format!("{} · {i}", m.state));
    let mut details: Vec<(String, String)> = m.affected().map(|a| (w.get("msg.affected").to_owned(), a)).into_iter().collect();
    if let Some((from, to)) = m.window() {
        details.extend([(w.get("msg.starts").to_owned(), utc(from)), (w.get("msg.ends").to_owned(), utc(to))]);
    }
    let note = format!("You get this because you subscribed to {}.", p.name);
    let content = Content {
        brand: &p.name,
        logo: p.logo_url.as_deref().or(p.icon_url.as_deref()),
        accent: p.accent.as_deref(),
        heading: &m.title,
        badge: Some((&badge, m.level.color())),
        paragraphs: m.text.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect(),
        details,
        action: Some((w.get("msg.view"), &p.url)),
        note: Some(&note),
        note_link: Some(("Unsubscribe", &unsubscribe)),
        ..Content::default()
    };
    // Mail programs show a button of their own, which posts to the link (RFC 8058).
    let headers = [("List-Unsubscribe", format!("<{unsubscribe}>")), ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click".to_owned())];
    email::send(app, &s.target, &format!("[{}] {} · {}", p.name, m.title, m.state), &content, &headers).await
}

async fn deliver(app: &App, s: &Subscriber, m: &Message) -> sqlx::Result<()> {
    let sent = if s.kind == "email" {
        mail(app, s, m).await.map_err(|e| format!("{e:#}"))
    } else {
        match app.cipher.decrypt(&s.target) {
            Some(url) => post(&s.kind, &url, m).await,
            None => Err("The stored address could not be read.".into()),
        }
    };
    let Err(why) = sent else {
        return sqlx::query("update status_subscriber set failures = 0, last_error = null, last_sent_at = now() where id = $1").bind(&s.id).execute(&app.db).await.map(drop);
    };
    // A failed email is the fault of Serve's own settings.
    if s.kind != "email" && s.failures + 1 >= MOST_FAILURES {
        return remove(app, &s.id).await;
    }
    sqlx::query("update status_subscriber set failures = failures + 1, last_error = $2 where id = $1").bind(&s.id).bind(cut(&why, 500)).execute(&app.db).await.map(drop)
}

/// Who a post goes to.
pub struct Audience {
    /// Subscribers too, and not only the team's channels.
    pub subscribers: bool,
    /// None: every kind the page offers.
    pub kinds: Option<Vec<String>>,
    /// None: the page's own.
    pub channels: Option<Vec<String>>,
}

impl Default for Audience {
    fn default() -> Self {
        Self { subscribers: true, kinds: None, channels: None }
    }
}

/// To the subscribers who follow one of these components, and to the team's channels.
async fn broadcast(app: &App, page: &Page, component_ids: &[String], m: &Message, to: Audience) -> sqlx::Result<()> {
    if to.subscribers {
        let o = offers(&page.subscribe);
        let all: Vec<Subscriber> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("{SUBSCRIBER} where page_id = $1 and confirmed order by created_at"))).bind(&page.id).fetch_all(&app.db).await?;
        // Those of a kind that is not offered now stay, and are quiet.
        let wanted: Vec<Subscriber> = all
            .into_iter()
            .filter(|s| o[&s.kind] == true && to.kinds.as_ref().is_none_or(|k| k.contains(&s.kind)))
            .filter(|s| s.component_ids.is_empty() || component_ids.is_empty() || s.component_ids.iter().any(|c| component_ids.contains(c)))
            .collect();
        // A few at a time: a page with thousands must not open thousands of connections.
        for some in wanted.chunks(8) {
            for done in futures_util::future::join_all(some.iter().map(|s| deliver(app, s, m))).await {
                done?;
            }
        }
    }
    let channels = to.channels.unwrap_or_else(|| page.team_channel_ids.0.clone());
    if channels.is_empty() {
        return Ok(());
    }
    let impact = m.impact.map(|i| format!(" · {i}")).unwrap_or_default();
    let e = Event {
        title: format!("{}: {}", page.name, m.title),
        body: format!("{}{impact}{}", m.state, if m.text.is_empty() { String::new() } else { format!("\n{}", m.text) }),
        url: Some(m.page.url.clone()),
        ok: m.level == Level::Operational,
        severity: Some(match m.level {
            Level::Major | Level::Partial => "critical",
            Level::Degraded => "warning",
            _ => "info",
        }),
        status: Some(m.state.to_lowercase().into()),
        dedup_key: m.about.as_ref().map(|a| format!("status:{}", a.id)),
        data: json!({ "statusPageId": page.id, "event": m.event, "incident": m.about() }),
        ..Event::default()
    };
    notify(app, &page.organization_id, "status.incident", e, To::Channels(channels)).await;
    Ok(())
}

/// Tells about an incident or a window: one that was posted or got an update, or that starts or ends. This is the job
/// "status.notify". `event`: "created", "updated", "maintenance-started" or "maintenance-ended".
pub async fn tell(app: &App, notice_id: &str, event: &str, to: Audience) -> anyhow::Result<()> {
    let notice: Option<Notice> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{NOTICE} where id = $1"))).bind(notice_id).fetch_optional(&app.db).await?;
    let Some(n) = notice else { return Ok(()) };
    let Some(page) = Page::find(app, &n.page_id).await? else { return Ok(()) };
    let words = Words::of(&page.design());
    let last: Option<String> =
        sqlx::query_scalar("select body from status_notice_update where notice_id = $1 order by created_at desc limit 1").bind(&n.id).fetch_optional(&app.db).await?;
    let names: Vec<String> = Component::of(app, &page.id).await?.into_iter().filter(|c| n.component_ids.contains(&c.id)).map(|c| c.name).collect();
    let is_maintenance = n.kind == "maintenance";
    let (event, phase) = match event {
        "maintenance-started" => ("maintenance-started", "in-progress"),
        "maintenance-ended" => ("maintenance-ended", "completed"),
        other => (if other == "created" { "created" } else { "updated" }, n.phase(Utc::now())),
    };
    let done = if is_maintenance { phase == "completed" } else { n.resolved_at.is_some() };
    let m = Message {
        page: Brand::of(app, &page).await?,
        event,
        title: n.title.clone(),
        state: words.state(if is_maintenance { phase } else { &n.state }),
        impact: (!is_maintenance && !done).then(|| impact_text(&n.impact)),
        text: last.unwrap_or_default(),
        level: match (done, is_maintenance) {
            (true, _) => Level::Operational,
            (_, true) => Level::Maintenance,
            _ => Level::of_impact(&n.impact),
        },
        about: Some(About {
            id: n.id.clone(),
            kind: if is_maintenance { "maintenance" } else { "incident" },
            impact: (!is_maintenance).then(|| n.impact.clone()),
            components: names,
            starts_at: n.starts_at,
            ends_at: n.ends_at,
            resolved_at: n.resolved_at,
        }),
    };
    // Nobody outside follows a draft or a page with a password. The team's channels hear of it still.
    let to = Audience { subscribers: to.subscribers && page.visibility == "public", ..to };
    Ok(broadcast(app, &page, &n.component_ids, &m, to).await?)
}

/// A check found a service down, or up again. Pages that show such and send them tell it, unless it was planned.
pub async fn tell_outage(app: &App, service_id: &str, incident_id: &str, started_at: DateTime<Utc>, resolved_at: Option<DateTime<Utc>>) -> anyhow::Result<()> {
    let pages: Vec<String> = sqlx::query_scalar("select distinct page_id from status_component where service_id = $1").bind(service_id).fetch_all(&app.db).await?;
    for id in pages {
        let Some(page) = Page::find(app, &id).await? else { continue };
        let design = page.design();
        if design["autoIncidents"] != true || offers(&page.subscribe)["outages"] != true {
            continue;
        }
        let of: Vec<Component> = Component::of(app, &id).await?.into_iter().filter(|c| c.service_id.as_deref() == Some(service_id)).collect();
        let (ids, names): (Vec<String>, Vec<String>) = of.into_iter().map(|c| (c.id, c.name)).unzip();
        let planned: Vec<Json<Vec<String>>> = sqlx::query_scalar(
            "select component_ids from status_notice where page_id = $1 and kind = 'maintenance' and starts_at <= $2 and (resolved_at >= $2 or (resolved_at is null and ends_at >= $2))",
        )
        .bind(&id)
        .bind(started_at)
        .fetch_all(&app.db)
        .await?;
        if planned.iter().any(|p| p.iter().any(|c| ids.contains(c))) {
            continue;
        }
        let words = Words::of(&design);
        let back = resolved_at.is_some();
        let m = Message {
            page: Brand::of(app, &page).await?,
            event: if back { "outage-resolved" } else { "outage" },
            title: words.get(if back { "outageOnePast" } else { "outageOne" }).replacen("{name}", &names.join(", "), 1),
            state: words.state(if back { "resolved" } else { "investigating" }),
            impact: (!back).then(|| impact_text("critical")),
            text: String::new(),
            level: if back { Level::Operational } else { Level::Major },
            about: Some(About {
                id: format!("outage-{incident_id}"),
                kind: "outage",
                impact: Some("critical".into()),
                components: names,
                starts_at: Some(started_at),
                ends_at: None,
                resolved_at,
            }),
        };
        broadcast(app, &page, &ids, &m, Audience { subscribers: page.visibility == "public", ..Audience::default() }).await?;
    }
    Ok(())
}

/// Windows that started or ended since the last look. Each is told once.
pub async fn maintenance(app: &App) -> anyhow::Result<()> {
    let started: Vec<String> = sqlx::query_scalar(
        "update status_notice set start_notified = true where kind = 'maintenance' and not start_notified and starts_at <= now() and resolved_at is null and (ends_at is null or ends_at > now())
         returning id",
    )
    .fetch_all(&app.db)
    .await?;
    for id in started {
        tell(app, &id, "maintenance-started", Audience::default()).await?;
    }
    // One that was over before anyone heard it start has one message.
    let ended: Vec<String> = sqlx::query_scalar(
        "update status_notice set end_notified = true, start_notified = true where kind = 'maintenance' and not end_notified and resolved_at is null and ends_at <= now() returning id",
    )
    .fetch_all(&app.db)
    .await?;
    for id in ended {
        tell(app, &id, "maintenance-ended", Audience::default()).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        let t: DateTime<Utc> = "2027-01-02T03:04:05Z".parse().unwrap();
        let brand = Brand {
            name: "Acme".into(),
            url: "https://s.acme.test".into(),
            icon_url: Some("https://s.acme.test/icon".into()),
            logo_url: None,
            accent: None,
            words: Words::of(&Value::Null),
        };
        let about =
            About { id: "n".into(), kind: "maintenance", impact: None, components: vec!["API".into(), "<b>".into()], starts_at: Some(t), ends_at: Some(t), resolved_at: None };
        let m = Message {
            page: brand,
            event: "created",
            title: "Move & more".into(),
            state: "Scheduled".into(),
            impact: None,
            text: "Hello".into(),
            level: Level::Maintenance,
            about: Some(about),
        };
        let d = m.discord();
        assert_eq!((d["embeds"][0]["fields"].as_array().unwrap().len(), d["embeds"][0]["color"].as_i64()), (4, Some(0x2f_6fdb)));
        assert_eq!(d["embeds"][0]["fields"][2]["value"], "<t:1798859045:f> (<t:1798859045:R>)");
        let s = m.slack();
        assert_eq!(s["attachments"][0]["blocks"][1]["text"]["text"], "*<https://s.acme.test|Move &amp; more>*\nHello");
        assert_eq!(s["attachments"][0]["blocks"][2]["fields"][2]["text"], "*Starts*\n<!date^1798859045^{date_short_pretty} {time}|Sat, 02 Jan 2027 03:04:05 UTC>");
        assert_eq!((m.plain()["level"].as_str(), m.plain()["incident"]["startsAt"].as_str()), (Some("maintenance"), Some("2027-01-02T03:04:05.000Z")));
    }

    #[test]
    fn addresses() {
        assert!(chat_problem("slack", "https://hooks.slack.com/services/x").is_none() && chat_problem("slack", "https://hooks.slack.com.evil.test/services/x").is_some());
        assert!(chat_problem("discord", "https://ptb.discord.com/api/webhooks/1").is_none() && chat_problem("discord", "http://discord.com/api/webhooks/1").is_some());
        let p = |u: &str| public_picture(Some(u.into())).is_some();
        assert!(p("https://a.test/x") && !p("http://a.test/x") && !p("https://10.0.0.1/x") && !p("https://box.local/x") && !p("https://[::1]/x"));
    }
}
