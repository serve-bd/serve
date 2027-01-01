//! Tells an organization's channels what happened. Every message is kept as a
//! delivery; a failed one is tried again later by the worker.

pub mod email;
mod payloads;
mod rules;
mod validate;

use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use chrono::{DateTime, Utc};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use self::{
    payloads::{Ask, Plan, plan},
    rules::{Decision, decide, retry_delay, wants},
};
pub use self::{
    payloads::{Config, Message, Named},
    rules::minutes,
    validate::{checked_config, is_timezone},
};
use crate::{
    App,
    common::{ids::new_id, net, settings},
    dashboard::prefer_https,
    instance::now_iso,
    notify::email::Content,
    worker::queue::{Job, enqueue},
};

/// Events and kinds of channel, as the web app shows them.
#[derive(Deserialize)]
pub struct Catalog {
    pub events: Vec<EventKind>,
    pub providers: Vec<Provider>,
}

#[derive(Deserialize)]
pub struct EventKind {
    pub id: String,
    pub label: String,
    pub severity: String,
}

#[derive(Deserialize)]
pub struct Provider {
    pub id: String,
    pub label: String,
    /// Opens and closes alerts: quiet hours and custom text do not apply.
    pub alerting: bool,
    pub fields: Vec<Field>,
}

#[derive(Deserialize)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub secret: bool,
    pub optional: bool,
    /// The address its secrets are sent to.
    pub url: bool,
    pub select: bool,
    pub options: Vec<String>,
}

pub fn catalog() -> &'static Catalog {
    static CATALOG: LazyLock<Catalog> = LazyLock::new(|| serde_json::from_str(include_str!("catalog.json")).expect("the catalog fits its type"));
    &CATALOG
}

pub fn provider(kind: &str) -> Option<&'static Provider> {
    catalog().providers.iter().find(|p| p.id == kind)
}

#[derive(Debug, Clone, FromRow)]
pub struct Channel {
    pub id: String,
    pub organization_id: String,
    pub name: String,
    pub kind: String,
    /// Sealed JSON.
    pub config: String,
    pub events: Vec<String>,
    pub scope: Option<Value>,
    pub quiet_hours: Option<Value>,
    pub throttle_minutes: i32,
    pub template: Option<Value>,
}

const CHANNEL: &str = "select id, organization_id, name, kind, config, events, scope, quiet_hours, throttle_minutes, template from notification_channel";

impl Channel {
    pub async fn find(db: &PgPool, organization_id: &str, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{CHANNEL} where id = $1 and organization_id = $2"))).bind(id).bind(organization_id).fetch_optional(db).await
    }

    pub fn settings(&self, app: &App) -> anyhow::Result<Config> {
        let open = app.cipher.decrypt(&self.config).context("The channel's settings cannot be opened: they were saved with another encryption key.")?;
        Ok(serde_json::from_str(&open)?)
    }
}

/// Something that happened.
#[derive(Debug, Clone, Default)]
pub struct Event {
    pub title: String,
    pub body: String,
    /// A page of the dashboard, like /projects/p/services/s.
    pub url: Option<String>,
    pub ok: bool,
    /// Left out: the event's own, info for a success.
    pub severity: Option<&'static str>,
    /// A short word: failed, succeeded, down, up…
    pub status: Option<std::borrow::Cow<'static, str>>,
    pub error: Option<String>,
    pub service_id: Option<String>,
    pub server_id: Option<String>,
    pub deployment_id: Option<String>,
    pub dedup_key: Option<String>,
    pub data: Value,
}

/// A full link into the dashboard.
pub async fn link(db: &PgPool, page: &str) -> String {
    if page.starts_with("http://") || page.starts_with("https://") {
        return page.to_owned();
    }
    let base = settings::public_base_url(db).await.unwrap_or_else(|_| "http://localhost:3000".into());
    format!("{}{page}", prefer_https(base).await)
}

/// Fills in the names around an event.
async fn message(app: &App, organization_id: &str, event: &str, e: &Event) -> sqlx::Result<Message> {
    #[derive(FromRow)]
    struct Around {
        name: String,
        #[sqlx(rename = "type")]
        kind: String,
        server_id: Option<String>,
        project_id: String,
        project: String,
        environment_id: Option<String>,
        environment: Option<String>,
    }
    let db = &app.db;
    let organization: Option<String> = sqlx::query_scalar("select name from organization where id = $1").bind(organization_id).fetch_optional(db).await?;
    let around: Option<Around> = match &e.service_id {
        Some(id) => {
            sqlx::query_as(
                "select s.name, s.type, s.server_id, p.id as project_id, p.name as project, e.id as environment_id, e.name as environment
                 from service s join project p on p.id = s.project_id left join environment e on e.id = s.environment_id where s.id = $1",
            )
            .bind(id)
            .fetch_optional(db)
            .await?
        }
        None => None,
    };
    let server_id = e.server_id.clone().or_else(|| around.as_ref()?.server_id.clone());
    let server: Option<String> = match &server_id {
        Some(id) => sqlx::query_scalar("select name from server where id = $1").bind(id).fetch_optional(db).await?,
        None => None,
    };
    let known = catalog().events.iter().find(|k| k.id == event);
    let named = |id: &str, name: &str| Named { id: id.into(), name: name.into(), kind: None };
    let severity = e.severity.unwrap_or_else(|| if e.ok { "info" } else { known.map_or("warning", |k| k.severity.as_str()) });
    Ok(Message {
        id: new_id(),
        event: event.into(),
        event_label: known.map_or(event, |k| &k.label).into(),
        severity: severity.into(),
        ok: e.ok,
        status: e.status.clone().unwrap_or((if e.ok { "succeeded" } else { "failed" }).into()).into_owned(),
        title: e.title.clone(),
        body: e.body.clone(),
        url: if let Some(page) = &e.url { Some(link(db, page).await) } else { None },
        error: e.error.clone().or_else(|| (!e.ok && !e.body.is_empty()).then(|| e.body.clone())),
        dedup_key: e.dedup_key.clone(),
        occurred_at: now_iso(),
        organization: named(organization_id, &organization.unwrap_or_default()),
        project: around.as_ref().map(|a| named(&a.project_id, &a.project)),
        environment: around.as_ref().and_then(|a| Some(named(a.environment_id.as_ref()?, a.environment.as_deref().unwrap_or_default()))),
        service: around.as_ref().zip(e.service_id.as_ref()).map(|(a, id)| Named { id: id.clone(), name: a.name.clone(), kind: Some(a.kind.clone()) }),
        server: server_id.zip(server).map(|(id, name)| named(&id, &name)),
        deployment: e.deployment_id.as_ref().map(|id| json!({ "id": id })),
        data: if e.data.is_null() { json!({}) } else { e.data.clone() },
        brand: email::brand(app).await,
        emailed_to: None,
    })
}

/// Replaces {placeholders}; unknown ones stay as typed, so mistakes show.
fn filled(template: &str, m: &Message) -> String {
    let name = |n: &Option<Named>| n.as_ref().map(|n| n.name.clone()).unwrap_or_default();
    let mut out = template.to_owned();
    let error = m.error.clone().unwrap_or_default();
    let values = [
        ("title", m.title.clone()),
        ("body", m.body.clone()),
        ("event", m.event_label.clone()),
        ("status", m.status.clone()),
        ("severity", m.severity.clone()),
        ("service", name(&m.service)),
        ("project", name(&m.project)),
        ("environment", name(&m.environment)),
        ("server", name(&m.server)),
        ("organization", m.organization.name.clone()),
        ("error", error),
        ("url", m.url.clone().unwrap_or_default()),
    ];
    // One pass: a value that holds a placeholder itself is not filled again.
    let mut done = String::new();
    while let Some(start) = out.find('{') {
        done.push_str(&out[..start]);
        let rest = out[start..].to_owned();
        match values.iter().find(|(key, _)| rest[1..].strip_prefix(key).is_some_and(|r| r.starts_with('}'))) {
            Some((key, value)) => {
                done.push_str(value);
                out = rest[key.len() + 2..].to_owned();
            }
            None => {
                done.push('{');
                out = rest[1..].to_owned();
            }
        }
    }
    done + &out
}

/// The channel's own title and text. On-call services keep the standard one.
pub fn with_template(kind: &str, template: Option<&Value>, m: Message) -> Message {
    let own = |key: &str| template.and_then(|t| t[key].as_str()).filter(|t| !t.trim().is_empty());
    if provider(kind).is_some_and(|p| p.alerting) {
        return m;
    }
    let title = own("title").map(|t| filled(t, &m).trim().to_owned()).filter(|t| !t.is_empty());
    let body = own("body").map(|t| filled(t, &m).trim().to_owned());
    Message { title: title.unwrap_or_else(|| m.title.clone()), body: body.unwrap_or_else(|| m.body.clone()), ..m }
}

/// Why a message did not go out; for email, whom it did reach.
struct Unsent {
    reason: String,
    emailed_to: Option<Vec<String>>,
}

impl From<anyhow::Error> for Unsent {
    fn from(e: anyhow::Error) -> Self {
        Self { reason: format!("{e:#}"), emailed_to: None }
    }
}

/// Sends one message. Some: why this kind of channel does not take it.
async fn deliver(app: &App, kind: &str, config: &Config, m: &Message) -> Result<Option<&'static str>, Unsent> {
    match plan(kind, config, m, Utc::now()).map_err(|e| anyhow!(e))? {
        Plan::Skip(why) => return Ok(Some(why)),
        Plan::Email(to) => send_emails(app, &to, m).await?,
        Plan::Http(asks) => {
            for ask in asks {
                send_http(ask).await?;
            }
        }
    }
    Ok(None)
}

async fn send_emails(app: &App, to: &[String], m: &Message) -> Result<(), Unsent> {
    if to.is_empty() {
        return Err(anyhow!("No email addresses to send to.").into());
    }
    let excerpt = m.excerpt(900);
    let open = format!("Open in {}", m.brand);
    let content = Content {
        brand: &m.brand,
        heading: &format!("{} {}", if m.ok { "✅" } else { "❌" }, m.title),
        paragraphs: m.body.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect(),
        details: m.facts(),
        code: excerpt.as_deref(),
        action: m.url.as_deref().map(|u| (open.as_str(), u)),
        ..Content::default()
    };
    let mut reached = m.emailed_to.clone().unwrap_or_default();
    let mut failed = None;
    for address in to.iter().filter(|a| !m.emailed_to.as_ref().is_some_and(|done| done.contains(a))) {
        match email::send(app, address, &m.title, &content, &[]).await {
            Ok(()) => reached.push(address.clone()),
            Err(e) => failed = failed.or(Some(format!("Email failed: {e:#}"))),
        }
    }
    failed.map_or(Ok(()), |reason| Err(Unsent { reason, emailed_to: Some(reached) }))
}

async fn send_http(ask: Ask) -> anyhow::Result<()> {
    const WAIT: Duration = Duration::from_secs(15);
    if ask.url.is_empty() {
        bail!("The channel has no URL.");
    }
    let mut headers = HeaderMap::new();
    for (name, value) in &ask.headers {
        headers.insert(HeaderName::from_bytes(name.as_bytes())?, HeaderValue::from_str(value).with_context(|| format!("The {name} header has characters HTTP does not allow."))?);
    }
    let method = Method::from_bytes(ask.method.as_bytes())?;
    let (status, text) = if ask.trusted {
        let res = crate::instance::http_direct().request(method, &ask.url).headers(headers).body(ask.body).timeout(WAIT).send().await.map_err(|e| anyhow!(net::reason(&e)))?;
        (res.status(), res.text().await.unwrap_or_default())
    } else {
        net::send(method, &ask.url, headers, Some(ask.body), WAIT).await?
    };
    if status.is_success() {
        return Ok(());
    }
    let start: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
    if start.is_empty() { bail!("HTTP {}", status.as_u16()) } else { bail!("HTTP {}: {start}", status.as_u16()) }
}

/// Sends a test. On-call services get an alert that is resolved right after.
pub async fn send_test(app: &App, kind: &str, config: &Config, m: &Message) -> Result<(), String> {
    deliver(app, kind, config, m).await.map_err(|e| e.reason)?;
    if provider(kind).is_some_and(|p| p.alerting) {
        deliver(app, kind, config, &Message { ok: true, ..m.clone() }).await.map_err(|e| e.reason)?;
    }
    Ok(())
}

/// A sample for "Send test".
pub fn sample(organization: Named, kind: &str, brand: String, url: String) -> Message {
    let alerting = provider(kind).is_some_and(|p| p.alerting);
    let named = |id: &str, name: &str| Some(Named { id: id.into(), name: name.into(), kind: None });
    Message {
        id: new_id(),
        event: "test".into(),
        event_label: "Test".into(),
        severity: "info".into(),
        ok: !alerting,
        status: "test".into(),
        title: format!("Test notification from {brand}"),
        body: "This channel is set up. Real notifications look like this.".into(),
        url: Some(url),
        dedup_key: alerting.then(|| format!("serve-test:{}", new_id())),
        occurred_at: now_iso(),
        organization,
        project: named("example", "Shop"),
        environment: named("example", "production"),
        service: Some(Named { id: "example".into(), name: "api".into(), kind: Some("app".into()) }),
        server: named("local", "localhost"),
        data: json!({}),
        brand,
        ..Message::default()
    }
}

#[derive(Debug, FromRow, Serialize)]
pub struct Delivery {
    pub id: String,
    pub status: String,
    pub error: Option<String>,
    pub attempts: i32,
}

/// Tries a delivery once. A failure is queued to be tried again, unless `once`.
pub async fn attempt(app: &App, id: &str, once: bool) -> anyhow::Result<Option<Delivery>> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        delivery: Delivery,
        message: Value,
        channel_id: String,
    }
    let db = &app.db;
    let row: Option<Row> = sqlx::query_as("select id, status, error, attempts, message, channel_id from notification_delivery where id = $1").bind(id).fetch_optional(db).await?;
    let Some(Row { delivery, message, channel_id }) = row else { return Ok(None) };
    if delivery.status == "sent" {
        return Ok(Some(delivery));
    }
    // Claims the try: a retry and the look for lost ones may both come here.
    let attempts = delivery.attempts + 1;
    let mine = sqlx::query("update notification_delivery set attempts = $2 where id = $1 and attempts = $3").bind(id).bind(attempts).bind(delivery.attempts).execute(db).await?;
    if mine.rows_affected() == 0 {
        return Ok(Some(delivery));
    }
    let channel: Channel = sqlx::query_as(sqlx::AssertSqlSafe(format!("{CHANNEL} where id = $1"))).bind(&channel_id).fetch_one(db).await?;
    let sent = async { deliver(app, &channel.kind, &channel.settings(app)?, &serde_json::from_value(message).map_err(anyhow::Error::from)?).await }.await;
    let (status, error, again, reached) = match sent {
        Ok(None) => ("sent", None, None, None),
        Ok(Some(why)) => ("suppressed", Some(why.to_owned()), None, None),
        Err(e) => ("failed", Some(e.reason.chars().take(1000).collect()), retry_delay(attempts).filter(|_| !once).map(|d| Utc::now() + d), e.emailed_to),
    };
    let updated: Delivery = sqlx::query_as(
        "update notification_delivery set status = $2, error = $3, next_attempt_at = $4, sent_at = case when $2 = 'sent' then now() end,
           message = case when $5::jsonb is null then message else jsonb_set(message, '{emailedTo}', $5) end
         where id = $1 returning id, status, error, attempts",
    )
    .bind(id)
    .bind(status)
    .bind(&error)
    .bind(again)
    .bind(reached.map(|r| json!(r)))
    .fetch_one(db)
    .await?;
    if status != "suppressed" {
        note_last(db, &channel_id, status, error.as_deref()).await?;
    }
    if let Some(at) = again {
        enqueue(db, Job { kind: "notification.deliver", payload: json!({ "deliveryId": id }), at: Some(at), ..Job::default() }).await?;
    }
    Ok(Some(updated))
}

/// What the channel's row shows about its newest message.
pub async fn note_last(db: &PgPool, channel_id: &str, status: &str, error: Option<&str>) -> sqlx::Result<()> {
    sqlx::query("update notification_channel set last_delivery_at = now(), last_delivery_status = $2, last_delivery_error = $3 where id = $1")
        .bind(channel_id)
        .bind(status)
        .bind(error)
        .execute(db)
        .await
        .map(drop)
}

fn group_of(m: &Message) -> String {
    format!("{}:{}", m.event, m.service.as_ref().or(m.server.as_ref()).map_or("", |n| &n.id))
}

async fn record(db: &PgPool, channel: &Channel, m: &Message, status: &str, error: Option<&str>) -> sqlx::Result<()> {
    sqlx::query(
        "insert into notification_delivery (id, organization_id, channel_id, event, severity, title, status, group_key, message, error)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(&m.id)
    .bind(&channel.organization_id)
    .bind(&channel.id)
    .bind(&m.event)
    .bind(&m.severity)
    .bind(m.title.chars().take(500).collect::<String>())
    .bind(status)
    .bind(group_of(m))
    .bind(json!(m))
    .bind(error)
    .execute(db)
    .await
    .map(drop)
}

/// The state the channel showed last about the same problem, whatever its event.
async fn last_of_problem(db: &PgPool, channel_id: &str, dedup_key: Option<&str>) -> sqlx::Result<Option<String>> {
    let Some(key) = dedup_key else { return Ok(None) };
    let status: Option<Option<String>> = sqlx::query_scalar(
        "select message->>'status' from notification_delivery where channel_id = $1 and not test and status in ('sent', 'failed', 'pending') and message->>'dedupKey' = $2
         order by created_at desc limit 1",
    )
    .bind(channel_id)
    .bind(key)
    .fetch_optional(db)
    .await?;
    Ok(status.flatten())
}

async fn to_channel(app: &App, channel: &Channel, base: &Message) -> anyhow::Result<()> {
    let db = &app.db;
    let mut m = Message { id: new_id(), ..with_template(&channel.kind, channel.template.as_ref(), base.clone()) };
    let recovered = m.status == "recovered";
    let throttled = channel.throttle_minutes > 0 && !recovered;
    let previous: Option<DateTime<Utc>> = if throttled {
        sqlx::query_scalar(
            "select created_at from notification_delivery where channel_id = $1 and group_key = $2 and not test and status in ('sent', 'failed', 'pending') order by created_at desc limit 1",
        )
        .bind(&channel.id)
        .bind(group_of(&m))
        .fetch_optional(db)
        .await?
    } else {
        None
    };
    // Neither a recovery nor the alert after one is held back: the channel must end up showing the real state.
    let told = last_of_problem(db, &channel.id, m.dedup_key.as_deref()).await?;
    let since = previous.filter(|_| told.as_deref() != Some("recovered"));
    let quiet = channel.quiet_hours.as_ref().filter(|_| !provider(&channel.kind).is_some_and(|p| p.alerting));
    match decide(quiet, &m.severity, i64::from(channel.throttle_minutes), since, Utc::now()) {
        Decision::Hold => return Ok(record(db, channel, &m, "held", None).await?),
        // A recovery of an alert the channel got waits until after quiet hours, or it would keep showing it down.
        Decision::Suppress if recovered && told.is_some_and(|t| t != "recovered") => return Ok(record(db, channel, &m, "held", None).await?),
        Decision::Suppress => return Ok(record(db, channel, &m, "suppressed", Some("Quiet hours")).await?),
        Decision::Group => return Ok(record(db, channel, &m, "grouped", None).await?),
        Decision::Send => {}
    }
    if let Some(previous) = previous {
        let n: i64 = sqlx::query_scalar("select count(*) from notification_delivery where channel_id = $1 and group_key = $2 and status = 'grouped' and created_at > $3")
            .bind(&channel.id)
            .bind(group_of(&m))
            .bind(previous)
            .fetch_one(db)
            .await?;
        if n > 0 {
            m.body = format!("{}\n\n{n} similar notification{} grouped into this one.", m.body, if n == 1 { " was" } else { "s were" }).trim().to_owned();
        }
    }
    record(db, channel, &m, "pending", None).await?;
    attempt(app, &m.id, false).await?;
    Ok(())
}

/// Who gets an event: every channel that wants it, or the ones named (whatever events they follow).
pub enum To {
    Followers,
    Channels(Vec<String>),
}

/// Sends an event to the organization's channels that are on. Never fails: what went wrong is logged and
/// kept with the delivery.
pub async fn notify(app: &App, organization_id: &str, event: &str, e: Event, to: To) {
    let sent = async {
        let channels: Vec<Channel> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("{CHANNEL} where enabled and organization_id = $1"))).bind(organization_id).fetch_all(&app.db).await?;
        if channels.is_empty() {
            return anyhow::Ok(());
        }
        let m = message(app, organization_id, event, &e).await?;
        let wanted = channels.iter().filter(|c| match &to {
            To::Followers => wants(c, &m),
            To::Channels(ids) => ids.contains(&c.id),
        });
        for channel in wanted {
            if let Err(e) = to_channel(app, channel, &m).await {
                tracing::error!("[notify] {event} to {}: {e:#}", channel.id);
            }
        }
        Ok(())
    };
    if let Err(e) = sent.await {
        tracing::error!("[notify] {event}: {e:#}");
    }
}

/// The same without waiting for it.
pub fn notify_later(app: &Arc<App>, organization_id: String, event: &'static str, e: Event) {
    let app = app.clone();
    tokio::spawn(async move { notify(&app, &organization_id, event, e, To::Followers).await });
}

/* The worker's rounds */

/// One message for each channel whose quiet hours are over, with what was held back.
pub async fn send_held(app: &App) -> anyhow::Result<()> {
    #[derive(FromRow)]
    struct Held {
        id: String,
        event: String,
        severity: String,
        title: String,
        message: Value,
        created_at: DateTime<Utc>,
    }
    let db = &app.db;
    let channels: Vec<(String, bool)> =
        sqlx::query_as("select id, enabled from notification_channel c where exists (select 1 from notification_delivery where channel_id = c.id and status = 'held')")
            .fetch_all(db)
            .await?;
    for (id, enabled) in channels {
        let channel: Channel = sqlx::query_as(sqlx::AssertSqlSafe(format!("{CHANNEL} where id = $1"))).bind(&id).fetch_one(db).await?;
        if rules::is_quiet(channel.quiet_hours.as_ref(), Utc::now()) {
            continue;
        }
        let rows: Vec<Held> =
            sqlx::query_as("select id, event, severity, title, message, created_at from notification_delivery where channel_id = $1 and status = 'held' order by created_at")
                .bind(&id)
                .fetch_all(db)
                .await?;
        let ids: Vec<&String> = rows.iter().map(|r| &r.id).collect();
        let settle = async |status: &str, why: &str| {
            sqlx::query("update notification_delivery set status = $2, error = $3, sent_at = case when $2 = 'sent' then now() else sent_at end where id = any($1)")
                .bind(&ids)
                .bind(status)
                .bind(why)
                .execute(db)
                .await
                .map(drop)
        };
        let Some(first) = rows.first() else { continue };
        if !enabled {
            settle("suppressed", "Channel turned off").await?;
            continue;
        }
        let n = rows.len();
        let mut lines: Vec<String> = rows.iter().take(15).map(|r| format!("• {}", r.title)).collect();
        if n > 15 {
            lines.push(format!("…and {} more", n - 15));
        }
        let worst = ["critical", "warning"].into_iter().find(|s| rows.iter().any(|r| r.severity == *s)).unwrap_or("info");
        let m = Message {
            id: new_id(),
            event: "digest".into(),
            event_label: "Quiet hours summary".into(),
            severity: worst.into(),
            ok: rows.iter().all(|r| r.message["ok"] == true),
            status: "summary".into(),
            title: format!("{n} notification{} during quiet hours", if n == 1 { "" } else { "s" }),
            body: lines.join("\n"),
            url: Some(link(db, "/integrations/notifications").await),
            error: None,
            dedup_key: None,
            occurred_at: now_iso(),
            project: None,
            environment: None,
            service: None,
            server: None,
            deployment: None,
            data: json!({ "events": rows.iter().map(|r| json!({ "id": r.id, "event": r.event, "title": r.title, "at": crate::api::iso_text(r.created_at) })).collect::<Vec<_>>() }),
            ..serde_json::from_value(first.message.clone())?
        };
        settle("sent", "Sent in the quiet-hours summary").await?;
        record(db, &channel, &m, "pending", None).await?;
        attempt(app, &m.id, false).await?;
    }
    Ok(())
}

/// Deliveries whose next try was lost, for example to a restart, and first tries that Serve stopped in: they would wait for
/// good.
pub async fn retry_lost(app: &App) -> anyhow::Result<()> {
    let due: Vec<String> = sqlx::query_scalar(
        "select id from notification_delivery where (status = 'failed' and next_attempt_at < now() - interval '2 minutes') or (status = 'pending' and created_at < now() - interval '10 minutes') limit 50",
    )
    .fetch_all(&app.db)
    .await?;
    for id in due {
        attempt(app, &id, false).await?;
    }
    Ok(())
}

/// The history stays 30 days.
pub async fn prune(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query("delete from notification_delivery where created_at < now() - interval '30 days' and (next_attempt_at is null or next_attempt_at < now())")
        .execute(db)
        .await
        .map(drop)
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;

    #[test]
    fn templates() {
        let m = Message { title: "a {body} b".into(), body: "text".into(), severity: "info".into(), ..Message::default() };
        assert_eq!(filled("{title}: {body} {nope} {service}{", &m), "a {body} b: text {nope} {");
        let own = json!({ "title": "{severity}!", "body": "" });
        assert_eq!(with_template("slack", Some(&own), m.clone()).title, "info!");
        assert_eq!(with_template("slack", Some(&own), m.clone()).body, "text");
        assert_eq!(with_template("pagerduty", Some(&own), m).title, "a {body} b");
    }

    /// What the Node version of Serve made from the same input.
    #[test]
    fn channels_get_what_node_sent() {
        #[derive(Deserialize)]
        struct Case {
            kind: String,
            config: Config,
            message: Message,
            plan: Value,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!("../../tests/notifications.json")).unwrap();
        let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        for c in cases {
            let got = match plan(&c.kind, &c.config, &c.message, now).unwrap() {
                Plan::Skip(why) => json!({ "kind": "skip", "reason": why }),
                Plan::Email(to) => json!({ "kind": "email", "to": to }),
                Plan::Http(asks) => json!({ "kind": "http", "requests": asks.iter().map(|a| {
                    let headers: serde_json::Map<String, Value> = a.headers.iter().map(|(k, v)| (k.to_lowercase(), json!(v))).collect();
                    // The last part of a Matrix address is different every time.
                    let url = a.url.split("/m.room.message/").next().unwrap();
                    json!({ "url": url, "method": a.method, "headers": headers, "trusted": a.trusted, "body": serde_json::from_str(&a.body).unwrap_or(json!(a.body)) })
                }).collect::<Vec<_>>() }),
            };
            let mut expected = c.plan;
            // Signed over the body's exact text, whose keys may stand in another order.
            for (g, e) in got["requests"].as_array().into_iter().flatten().zip(expected.get_mut("requests").and_then(Value::as_array_mut).into_iter().flatten()) {
                if let Some(signature) = g["headers"].get("x-serve-signature") {
                    e["headers"]["x-serve-signature"] = signature.clone();
                }
            }
            assert_eq!(got, expected, "{} {}", c.kind, c.message.title);
        }
    }

    #[test]
    fn a_retry_waits_longer_each_time() {
        assert_eq!(retry_delay(1), Some(TimeDelta::minutes(1)));
        assert_eq!(retry_delay(4), None);
    }
}
