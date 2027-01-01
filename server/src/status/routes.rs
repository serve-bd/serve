//! The public side of a status page, on the dashboard's address under /status/<slug> and on a domain of its own at the
//! root.

use std::{sync::Arc, time::Duration};

use axum::{
    Form, Json as Answered, Router,
    body::Bytes,
    extract::{
        Path, Query, State,
        rejection::{FormRejection, JsonRejection},
    },
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Access, Level, Page, Words, powered_by,
    subscribers::{self, Refused, Subscriber},
    usual_word,
    view::{NoticeView, View, view},
};
use crate::{
    App, Shared,
    common::{error::Result, net::component, settings},
    gateway::host_name,
};

pub fn routes(html: String) -> Router<Shared> {
    let html: Arc<str> = html.into();
    let page = move |State(app): State<Shared>, Path(slug): Path<String>, Query(q): Query<Opened>, headers: HeaderMap| {
        let html = html.clone();
        async move { open(&app, &html, &slug, &q, &headers).await }
    };
    Router::new()
        .route("/status/{slug}", get(page.clone()))
        .route("/status/{slug}/", get(page))
        .route("/status/{slug}/data.json", get(data))
        .route("/status/{slug}/summary.json", get(summary))
        .route("/status/{slug}/feed.xml", get(feed))
        .route("/status/{slug}/badge", get(badge))
        .route("/status/{slug}/icon", get(icon))
        .route("/status/{slug}/logo", get(logo))
        .route("/status/{slug}/widget.js", get(widget))
        .route("/status/{slug}/unlock", axum::routing::post(unlock))
        .route("/status/{slug}/subscribe", axum::routing::post(subscribe))
        .route("/status/{slug}/confirm", get(confirm_link).post(confirm))
        .route("/status/{slug}/unsubscribe", get(unsubscribe_link).post(unsubscribe))
}

fn missing() -> Response {
    (StatusCode::NOT_FOUND, "Not found").into_response()
}

fn escaped(s: &str) -> String {
    crate::notify::email::escaped(s)
}

const NOSNIFF: (HeaderName, &str) = (header::X_CONTENT_TYPE_OPTIONS, "nosniff");

/// "" for a visitor on the page's own domain.
fn base(page: &Page, headers: &HeaderMap) -> String {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).map(host_name);
    if host.is_some() && host == page.domain.as_ref().map(|d| d.to_lowercase()) { String::new() } else { page.path() }
}

struct Found {
    page: Page,
    access: Access,
    base: String,
}

/// The page, and what this visitor sees of it. None: nothing, also of a draft.
async fn found(app: &App, slug: &str, headers: &HeaderMap) -> Result<Option<Found>> {
    let Some(page) = Page::by_slug(app, slug).await? else { return Ok(None) };
    let access = page.access(app, headers).await?;
    let base = base(&page, headers);
    Ok((access != Access::Hidden).then_some(Found { page, access, base }))
}

/// The same for what only an open page answers.
async fn opened(app: &App, slug: &str, headers: &HeaderMap) -> Result<Option<Found>> {
    Ok(found(app, slug, headers).await?.filter(|f| matches!(f.access, Access::Open { .. })))
}

/* The page */

#[derive(Deserialize)]
struct Opened {
    wrong: Option<String>,
}

/// Everything that the page in web/ draws.
async fn props(app: &App, f: &Found) -> Result<Value> {
    let design = f.page.design();
    let is_member = f.access == Access::Open { is_member: true };
    let note = match f.page.visibility.as_str() {
        "draft" if is_member => Some("Draft: only members of your organization can see this page."),
        "password" if is_member => Some("Visitors need the password. You see the page because you are signed in."),
        _ => None,
    };
    Ok(json!({
        "view": view(app, &f.page, &f.base, &design).await?, "design": design, "base": f.base, "note": note, "poweredBy": powered_by(app).await,
        "subscribe": subscribers::options(app, &f.page).await?,
    }))
}

async fn open(app: &App, html: &str, slug: &str, q: &Opened, headers: &HeaderMap) -> Result<Response> {
    let no_store = (header::CACHE_CONTROL, "private, no-cache");
    let Some(f) = found(app, slug, headers).await? else {
        let body = small_page(&json!({}), "Not found", "", "Not found", "There is no status page at this address.", "");
        return Ok((StatusCode::NOT_FOUND, [no_store], Html(body)).into_response());
    };
    let design = f.page.design();
    if f.access == Access::Locked {
        let wrong = if q.wrong.as_deref() == Some("1") { r#"<p class="wrong" role="alert">That password is not right.</p>"# } else { "" };
        let form = format!(
            r#"<form method="post" action="{}/unlock"><input type="password" name="password" required autofocus autocomplete="current-password" aria-label="Password">{wrong}<button type="submit">Open</button></form>"#,
            escaped(&f.base)
        );
        return Ok(([no_store], Html(small_page(&design, &f.page.name, "", &f.page.name, "Enter the password to see this status page.", &form))).into_response());
    }
    let (title, icon) = (format!("{} status", f.page.name), f.page.icon_url(app, &f.base).await?);
    let about = design["description"].as_str().filter(|d| !d.is_empty()).map_or_else(|| format!("Current status of {}.", f.page.name), str::to_owned);
    let hidden = design["noindex"] == true || f.page.visibility != "public";
    let head = format!(
        "<title>{}</title>\n    <meta name=\"description\" content=\"{}\" />{}\n    <link rel=\"icon\" href=\"{icon}\" />\n    <link rel=\"apple-touch-icon\" href=\"{icon}\" />\n    <link rel=\"alternate\" type=\"application/rss+xml\" href=\"{}/feed.xml\" />",
        escaped(&title),
        escaped(&about),
        if hidden { "\n    <meta name=\"robots\" content=\"noindex, nofollow\" />" } else { "" },
        escaped(&f.base),
        icon = escaped(&icon),
    );
    // `<` must not end the script element.
    let boot = format!(r#"<script id="boot" type="application/json">{}</script>"#, props(app, &f).await?.to_string().replace('<', "\\u003c"));
    let lang = design["locale"].as_str().filter(|l| !l.is_empty()).unwrap_or("en");
    let html = html.replacen("lang=\"en\"", &format!("lang=\"{}\"", escaped(lang)), 1).replacen("<!--head-->", &head, 1).replacen("<!--boot-->", &boot, 1);
    Ok(([no_store], Html(html)).into_response())
}

/// The page asks for this each minute.
async fn data(State(app): State<Shared>, Path(slug): Path<String>, headers: HeaderMap) -> Result<Response> {
    let Some(f) = opened(&app, &slug, &headers).await? else { return Ok(missing()) };
    Ok(([(header::CACHE_CONTROL, "no-store")], Answered(props(&app, &f).await?)).into_response())
}

/* For programs */

async fn summary(State(app): State<Shared>, Path(slug): Path<String>, headers: HeaderMap) -> Result<Response> {
    let Some(f) = found(&app, &slug, &headers).await? else { return Ok((StatusCode::NOT_FOUND, Answered(json!({ "error": "Not found" }))).into_response()) };
    if f.access == Access::Locked {
        return Ok((StatusCode::UNAUTHORIZED, Answered(json!({ "error": "This status page needs a password." }))).into_response());
    }
    let design = f.page.design();
    let (v, w) = (view(&app, &f.page, &f.base, &design).await?, Words::of(&design));
    let notice = |n: &NoticeView| {
        json!({
            "id": n.id, "kind": n.kind, "title": n.title, "state": n.state, "impact": n.impact, "components": n.components, "startsAt": n.starts_at, "endsAt": n.ends_at,
            "resolvedAt": n.resolved_at, "updates": n.updates, "postmortem": n.postmortem,
        })
    };
    let components: Vec<Value> = v
        .groups
        .iter()
        .flat_map(|g| g.components.iter().map(move |c| (g, c)))
        .map(|(g, c)| json!({ "id": c.id, "name": c.name, "group": g.name, "status": c.level, "description": w.get(&format!("level.{}", c.level.id())), "uptime": c.uptime }))
        .collect();
    let body = json!({
        "page": { "name": v.name, "updatedAt": v.generated_at }, "status": { "level": v.overall, "description": w.get(&format!("overall.{}", v.overall.id())) }, "components": components,
        "ongoing": v.active.iter().map(notice).collect::<Vec<_>>(), "planned": v.upcoming.iter().map(notice).collect::<Vec<_>>(),
    });
    let origin = if f.page.visibility == "public" { "*" } else { "null" };
    Ok(([(header::CACHE_CONTROL, "no-store"), (header::ACCESS_CONTROL_ALLOW_ORIGIN, origin)], Answered(body)).into_response())
}

/// Incidents and maintenance for feed readers, the newest first.
async fn feed(State(app): State<Shared>, Path(slug): Path<String>, headers: HeaderMap) -> Result<Response> {
    let Some(f) = opened(&app, &slug, &headers).await? else { return Ok(missing()) };
    // A month at least, whatever the page shows.
    let mut design = f.page.design();
    design["historyDays"] = design["historyDays"].as_i64().unwrap_or_default().max(30).into();
    let v = view(&app, &f.page, &f.base, &design).await?;
    let text = |name: &str| headers.get(name).and_then(|h| h.to_str().ok());
    let scheme = text("x-forwarded-proto").and_then(|p| p.split(',').next()).filter(|p| *p == "https").unwrap_or("http");
    let link = format!("{scheme}://{}{}", text("host").unwrap_or("localhost"), if f.base.is_empty() { "/" } else { &f.base });
    let mut seen = Vec::new();
    let mut items = String::new();
    for n in v.active.iter().chain(&v.upcoming).chain(v.history.iter().flat_map(|d| &d.notices)) {
        if seen.contains(&&n.id) {
            continue;
        }
        seen.push(&n.id);
        let parts = if n.components.is_empty() { n.state.clone() } else { format!("{} · {}", n.state, n.components.join(", ")) };
        let body = std::iter::once(parts).chain(n.updates.iter().map(|u| format!("{}: {}", u.state, u.body))).collect::<Vec<_>>().join("\n\n");
        let at = n.updates.first().map(|u| &u.at).or(n.resolved_at.as_ref()).or(n.starts_at.as_ref()).unwrap_or(&v.generated_at);
        let date = at.parse::<chrono::DateTime<chrono::Utc>>().map(|t| t.format("%a, %d %b %Y %H:%M:%S GMT").to_string()).unwrap_or_default();
        let guid = format!("{}:{}:{}", n.id, n.state, n.updates.len());
        items += &format!(
            r#"<item><title>{}</title><link>{}</link><guid isPermaLink="false">{}</guid><pubDate>{date}</pubDate><description>{}</description></item>"#,
            escaped(&n.title),
            escaped(&link),
            escaped(&guid),
            escaped(&body)
        );
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\"><channel><title>{}</title><link>{}</link><description>{}</description>{items}</channel></rss>\n",
        escaped(&format!("{} status", v.name)),
        escaped(&link),
        escaped(&format!("Incidents and maintenance of {}", v.name))
    );
    Ok(([(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8"), (header::CACHE_CONTROL, "public, max-age=60")], xml).into_response())
}

#[derive(Deserialize)]
struct Badge {
    component: Option<String>,
    label: Option<String>,
}

fn short(level: Level) -> &'static str {
    match level {
        Level::Partial => "partial outage",
        Level::Major => "major outage",
        Level::Unknown => "no data",
        other => other.id(),
    }
}

/// An SVG for a README: the status of the page, or of one component.
async fn badge(State(app): State<Shared>, Path(slug): Path<String>, Query(q): Query<Badge>, headers: HeaderMap) -> Result<Response> {
    let Some(f) = opened(&app, &slug, &headers).await? else { return Ok(missing()) };
    let mut design = f.page.design();
    for (k, v) in [("autoIncidents", json!(false)), ("historyDays", json!(0)), ("days", json!(30))] {
        design[k] = v;
    }
    let v: View = view(&app, &f.page, &f.base, &design).await?;
    let wanted = q.component.filter(|c| !c.is_empty());
    let component = wanted.as_ref().map(|id| v.groups.iter().flat_map(|g| &g.components).find(|c| c.id == *id));
    if matches!(component, Some(None)) {
        return Ok(missing());
    }
    let component = component.flatten();
    let level = component.map_or(v.overall, |c| c.level);
    let label: String =
        q.label.map(|l| l.chars().take(40).collect()).filter(|l: &String| !l.is_empty()).unwrap_or_else(|| component.map_or_else(|| "status".into(), |c| c.name.clone()));
    let width = |s: &str| (s.encode_utf16().count() as f64 * 6.4 + 12.0).round();
    let (value, title) = (short(level), escaped(&format!("{label}: {}", usual_word(&format!("level.{}", level.id())).unwrap_or_default())));
    let (a, b) = (width(&label), width(value));
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="20" role="img" aria-label="{title}"><title>{title}</title><clipPath id="r"><rect width="{w}" height="20" rx="3"/></clipPath><g clip-path="url(#r)"><rect width="{a}" height="20" fill="#3b3f46"/><rect x="{a}" width="{b}" height="20" fill="{}"/></g><g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11"><text x="{}" y="14">{}</text><text x="{}" y="14">{value}</text></g></svg>"##,
        level.color(),
        a / 2.0,
        escaped(&label),
        a + b / 2.0,
        w = a + b,
    );
    Ok(([(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"), (header::CACHE_CONTROL, "public, max-age=60"), NOSNIFF], svg).into_response())
}

#[derive(Deserialize)]
struct Picture {
    v: Option<String>,
    dark: Option<String>,
}

/// A picture that was uploaded: {hash, mime, data}.
fn picture(image: &Value, q: &Picture, headers: &HeaderMap) -> Response {
    let (hash, mime) = (image["hash"].as_str().unwrap_or_default(), image["mime"].as_str().unwrap_or_default());
    let tag = format!("\"{hash}\"");
    let cache = if q.v.as_deref() == Some(hash) { "public, max-age=31536000, immutable" } else { "public, max-age=300" };
    let mut out = HeaderMap::new();
    for (name, value) in [(header::CONTENT_TYPE, mime), (header::ETAG, tag.as_str()), (header::CACHE_CONTROL, cache), NOSNIFF] {
        if let Ok(v) = HeaderValue::from_str(value) {
            out.insert(name, v);
        }
    }
    if mime == "image/svg+xml" {
        out.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"));
    }
    if headers.get(header::IF_NONE_MATCH).is_some_and(|t| t.as_bytes() == tag.as_bytes()) {
        return (StatusCode::NOT_MODIFIED, out).into_response();
    }
    let data = STANDARD.decode(image["data"].as_str().unwrap_or_default()).unwrap_or_default();
    (out, Bytes::from(data)).into_response()
}

async fn pictures(app: &App, slug: &str) -> Result<Option<Value>> {
    Ok(sqlx::query_scalar("select images from status_page where slug = $1").bind(slug.to_lowercase()).fetch_optional(&app.db).await?)
}

/// Also of a locked page: a logo is no secret.
async fn logo(State(app): State<Shared>, Path(slug): Path<String>, Query(q): Query<Picture>, headers: HeaderMap) -> Result<Response> {
    let all = pictures(&app, &slug).await?.unwrap_or_default();
    let image = &all[if q.dark.as_deref().is_some_and(|d| !d.is_empty()) { "logoDark" } else { "logo" }];
    Ok(if image.is_object() { picture(image, &q, &headers) } else { missing() })
}

/// The page's own icon, else its logo, else those of the instance: on its own domain nothing else answers.
async fn icon(State(app): State<Shared>, Path(slug): Path<String>, Query(q): Query<Picture>, headers: HeaderMap) -> Result<Response> {
    let Some(all) = pictures(&app, &slug).await? else { return Ok(missing()) };
    for image in [&all["favicon"], &all["logo"]] {
        if image.is_object() {
            return Ok(picture(image, &q, &headers));
        }
    }
    for key in ["brandAsset:favicon", "brandAsset:logo"] {
        if let Some(image) = settings::get(&app.db, key).await?.filter(Value::is_object) {
            return Ok(picture(&image, &q, &headers));
        }
    }
    Ok(Redirect::temporary("/icon.svg").into_response())
}

/// For other websites, where no password and no session reaches: only of a public page.
async fn widget(State(app): State<Shared>, Path(slug): Path<String>) -> Result<Response> {
    let script = (header::CONTENT_TYPE, "application/javascript; charset=utf-8");
    if Page::by_slug(&app, &slug).await?.is_none_or(|p| p.visibility != "public") {
        return Ok((StatusCode::NOT_FOUND, [script], "/* Status page not found or not public. */\n").into_response());
    }
    let headers = [script, (header::CACHE_CONTROL, "public, max-age=300"), (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"), NOSNIFF];
    Ok((headers, include_str!("../../data/status/widget.js")).into_response())
}

/* Visitors */

/// Who asks, to count their tries.
fn visitor(headers: &HeaderMap) -> String {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(|v| v.split(',').next().unwrap_or_default().trim().to_owned()).filter(|v| !v.is_empty());
    text("x-real-ip").or_else(|| text("x-forwarded-for")).unwrap_or_else(|| "unknown".into())
}

#[derive(Deserialize)]
struct Password {
    #[serde(default)]
    password: String,
}

/// The right password opens the page for a month.
async fn unlock(State(app): State<Shared>, Path(slug): Path<String>, headers: HeaderMap, form: std::result::Result<Form<Password>, FormRejection>) -> Result<Response> {
    let Some(page) = Page::by_slug(&app, &slug).await?.filter(|p| p.visibility == "password") else { return Ok(missing()) };
    let Some(hash) = page.password_hash.clone() else { return Ok(missing()) };
    if app.attempts.too_many(format!("status-unlock:{}:{}", page.id, visitor(&headers)), 10, Duration::from_secs(600)) {
        return Ok((StatusCode::TOO_MANY_REQUESTS, "Too many tries. Wait a few minutes.").into_response());
    }
    let base = base(&page, &headers);
    let back = if base.is_empty() { "/" } else { &base };
    let given = form.map(|Form(f)| f.password).unwrap_or_default();
    let right = !given.is_empty() && tokio::task::spawn_blocking(move || bcrypt::verify(given, &hash).unwrap_or(false)).await.unwrap_or(false);
    if !right {
        return Ok((StatusCode::SEE_OTHER, [(header::LOCATION, format!("{back}?wrong=1"))]).into_response());
    }
    let secure = headers.get("x-forwarded-proto").is_some_and(|p| p.as_bytes().starts_with(b"https"));
    let cookie = format!("{}={}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{}", page.cookie(), page.proof(&app), 30 * 86_400, if secure { "; Secure" } else { "" });
    Ok((StatusCode::SEE_OTHER, [(header::LOCATION, back.to_owned()), (header::SET_COOKIE, cookie)]).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wish {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    component_ids: Vec<String>,
}

async fn subscribe(State(app): State<Shared>, Path(slug): Path<String>, headers: HeaderMap, wish: std::result::Result<Answered<Wish>, JsonRejection>) -> Result<Response> {
    let no = |status: StatusCode, why: &str| Ok((status, Answered(json!({ "error": why }))).into_response());
    let Some(page) = Page::by_slug(&app, &slug).await?.filter(|p| p.visibility == "public") else { return no(StatusCode::NOT_FOUND, "Not found") };
    // Each one sends an email or asks an address.
    if app.attempts.too_many(format!("status-subscribe:{}:{}", page.id, visitor(&headers)), 8, Duration::from_secs(3600)) {
        return no(StatusCode::TOO_MANY_REQUESTS, "Too many tries. Wait a while and try again.");
    }
    let Ok(Answered(w)) = wish else { return no(StatusCode::BAD_REQUEST, "Send the form again.") };
    match subscribers::subscribe(&app, &page, &w.kind, &w.target, &w.component_ids).await {
        Ok(state) => Ok(Answered(json!({ "state": state })).into_response()),
        Err(Refused::Told(why)) => no(StatusCode::BAD_REQUEST, &why),
        Err(Refused::Failed(e)) => {
            tracing::warn!("A subscription to {}: {e:#}", page.name);
            no(StatusCode::BAD_REQUEST, if w.kind == "email" { "The email could not be sent. Try again later." } else { "That did not work. Check the address and try again." })
        }
    }
}

/* The links in emails */

#[derive(Deserialize)]
struct Token {
    #[serde(default)]
    token: String,
}

struct Link {
    subscriber: Subscriber,
    page: Page,
    base: String,
}

async fn link(app: &App, slug: &str, token: &str, headers: &HeaderMap) -> Result<Option<Link>> {
    let found = subscribers::by_token(app, token).await?.filter(|(_, p)| p.slug == slug.to_lowercase());
    Ok(found.map(|(subscriber, page)| Link { base: base(&page, headers), subscriber, page }))
}

fn gone() -> Response {
    (StatusCode::NOT_FOUND, "This link is not valid any more.").into_response()
}

fn linked(l: &Link, title: &str, text: &str, button: Option<(&str, String)>) -> Response {
    let back = format!(r#"<a href="{}">Back to the status page</a>"#, if l.base.is_empty() { "/".into() } else { escaped(&l.base) });
    let rest = match button {
        // Mail scanners open links by themselves: that must change nothing.
        Some((label, action)) => format!(r#"<form method="post" action="{}"><button type="submit">{label}</button></form><p class="back">{back}</p>"#, escaped(&action)),
        None => back,
    };
    let body = small_page(&l.page.design(), &format!("{title} · {}", l.page.name), &l.page.name, title, text, &rest);
    ([(header::CACHE_CONTROL, "no-store"), (header::REFERRER_POLICY, "no-referrer")], Html(body)).into_response()
}

async fn confirm_link(State(app): State<Shared>, Path(slug): Path<String>, Query(q): Query<Token>, headers: HeaderMap) -> Result<Response> {
    let Some(l) = link(&app, &slug, &q.token, &headers).await? else { return Ok(gone()) };
    let to = format!("{}/confirm?token={}", l.base, component(&q.token));
    Ok(linked(&l, "Confirm your subscription", "You will get incident and maintenance updates by email.", Some(("Confirm", to))))
}

async fn confirm(State(app): State<Shared>, Path(slug): Path<String>, Query(q): Query<Token>, headers: HeaderMap) -> Result<Response> {
    let Some(l) = link(&app, &slug, &q.token, &headers).await? else { return Ok(gone()) };
    subscribers::confirm(&app, &l.subscriber.id).await?;
    Ok(linked(&l, "You are subscribed", "Updates of this page now come to your inbox. Every email has a link to unsubscribe.", None))
}

async fn unsubscribe_link(State(app): State<Shared>, Path(slug): Path<String>, Query(q): Query<Token>, headers: HeaderMap) -> Result<Response> {
    let Some(l) = link(&app, &slug, &q.token, &headers).await? else { return Ok(gone()) };
    let to = format!("{}/unsubscribe?token={}", l.base, component(&q.token));
    Ok(linked(&l, "Unsubscribe", "You will no longer get updates of this page.", Some(("Unsubscribe", to))))
}

/// Mail programs post here too, for one click.
async fn unsubscribe(State(app): State<Shared>, Path(slug): Path<String>, Query(q): Query<Token>, headers: HeaderMap) -> Result<Response> {
    let Some(l) = link(&app, &slug, &q.token, &headers).await? else { return Ok(gone()) };
    subscribers::remove(&app, &l.subscriber.id).await?;
    Ok(linked(&l, "You are unsubscribed", "No more updates of this page will be sent to you.", None))
}

/// A page of a few words in the look of the status page. It needs no script.
fn small_page(design: &Value, title: &str, name: &str, heading: &str, text: &str, rest: &str) -> String {
    const DARK: &str = "--bg:#0c0d10;--fg:#f2f3f5;--muted:#8b9099;--card:#15171b;--line:rgb(255 255 255/.08);--button:#f2f3f5;--on:#0c0d10";
    let (scheme, dark) = match design["theme"].as_str() {
        Some("light") => ("light", String::new()),
        Some("dark") => ("dark", format!(":root{{{DARK}}}")),
        _ => ("light dark", format!("@media (prefers-color-scheme:dark){{:root{{{DARK}}}}}")),
    };
    // It was checked when it was saved.
    let accent = design["accent"].as_str().map(|a| format!(":root{{--button:{};--on:#fff}}", escaped(a))).unwrap_or_default();
    let name = if name.is_empty() { String::new() } else { format!(r#"<p class="name">{}</p>"#, escaped(name)) };
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="robots" content="noindex">
<title>{}</title>
<style>
:root{{color-scheme:{scheme};--bg:#f6f7f9;--fg:#14161a;--muted:#6b7079;--card:#fff;--line:rgb(20 22 26/.09);--button:#14161a;--on:#fff}}
{dark}
{accent}
body{{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--bg);color:var(--fg);font:15px/1.6 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif;padding:24px;box-sizing:border-box}}
main{{max-width:400px;width:100%;box-sizing:border-box;background:var(--card);border:1px solid var(--line);border-radius:14px;padding:28px;text-align:center}}
.name{{font-size:13px;color:var(--muted);margin:0 0 10px}}h1{{font-size:20px;margin:0 0 8px}}p{{color:var(--muted);margin:0 0 18px}}
input{{font:inherit;width:100%;box-sizing:border-box;padding:9px 12px;margin:0 0 12px;border:1px solid var(--line);border-radius:10px;background:transparent;color:inherit}}
input:focus-visible,button:focus-visible{{outline:2px solid var(--button);outline-offset:2px}}
button{{font:inherit;font-weight:600;border:0;border-radius:10px;padding:10px 18px;background:var(--button);color:var(--on);cursor:pointer}}
input~button{{width:100%}}.wrong{{color:#d9342b;font-size:13px;margin:0 0 12px}}.back{{margin:18px 0 0}}
a{{color:var(--muted);font-size:13px}}
</style></head><body><main>
{name}<h1>{}</h1><p>{}</p>
{rest}
</main></body></html>"#,
        escaped(title),
        escaped(heading),
        escaped(text)
    )
}
