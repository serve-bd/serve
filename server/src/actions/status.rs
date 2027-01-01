//! Status pages in the dashboard.

use std::sync::LazyLock;

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::types::Json;
use unicode_normalization::UnicodeNormalization;
use url::Url;

use super::{
    Call, Done, Result, given,
    instance::{Upload, checked_image, hex_color},
    sized, told, whole,
};
use crate::{
    App,
    access::{permissions::Permission, session::Member},
    api::org::by_name,
    cloudflare::tunnels::{self, Tunnel},
    common::{activity::Entry, crypto::sha256_hex_of, ids::new_id, settings},
    dashboard::Service,
    domains,
    domains::{
        certificates,
        dns::{self, Client, Expected, Kind, MARK},
    },
    machine::LOCAL,
    proxy,
    status::{
        Page, STATES, editor,
        subscribers::{self, KINDS},
        usual_word,
        view::{NOTICE, Notice},
    },
    worker::queue::{Job, enqueue},
};

const RESERVED: [&str; 5] = ["new", "api", "admin", "login", "status"];

async fn manager(call: &Call) -> Result<Member> {
    let me = call.member_who_can(Permission::StatusPagesManage).await?;
    if me.project_ids.is_some() {
        return Err(told("Status pages span every project: only members with access to all projects manage them."));
    }
    Ok(me)
}

async fn page(call: &Call, me: &Member, id: &str) -> Result<Page> {
    Page::find(&call.app, id).await?.filter(|p| p.organization_id == me.org.id).ok_or_else(|| told("Status page not found."))
}

/// The manager, and the page that the first argument names.
async fn managed(call: &Call) -> Result<(Member, Page)> {
    let me = manager(call).await?;
    let p = page(call, &me, &call.text(0)?).await?;
    Ok((me, p))
}

async fn log(call: &Call, me: &Member, action: &'static str, message: String, page_id: &str) {
    call.log(me, Entry { action, message, target: Some(("status-page", page_id)), ..Entry::default() }).await;
}

async fn touch(call: &Call, id: &str) -> sqlx::Result<()> {
    sqlx::query("update status_page set updated_at = now() where id = $1").bind(id).execute(call.db()).await.map(drop)
}

/* Pages */

/// "Acme Cloud": acme-cloud.
fn slug_of(name: &str) -> String {
    let plain: String =
        name.to_lowercase().nfkd().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() { c } else { ' ' }).collect();
    let slug = plain.split_whitespace().collect::<Vec<_>>().join("-");
    slug.chars().take(48).collect()
}

async fn is_taken(call: &Call, slug: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("select exists (select 1 from status_page where slug = $1)").bind(slug).fetch_one(call.db()).await
}

async fn need_free(call: &Call, slug: &str) -> Result<()> {
    static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$").expect("the pattern is valid"));
    if !SLUG.is_match(slug) {
        return Err(told("Use lower-case letters, digits and dashes for the address, like acme or acme-cloud."));
    }
    if RESERVED.contains(&slug) {
        return Err(told(format!("The address {slug} is reserved. Pick another one.")));
    }
    if is_taken(call, slug).await? {
        return Err(told(format!("The address /status/{slug} is taken. Pick another one.")));
    }
    Ok(())
}

fn page_name(name: &str) -> Result<String> {
    sized(name, "", 1, 80, "Give the page a name.")
}

pub async fn create(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct New {
        name: String,
        slug: Option<String>,
    }
    let me = manager(call).await?;
    let new: New = call.arg(0)?;
    let name = page_name(&new.name)?;
    let mut slug = new.slug.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    if slug.is_none() {
        // acme, acme-2, acme-3…
        let base = Some(slug_of(&name)).filter(|s| !s.is_empty()).unwrap_or_else(|| "status".into());
        let mut next = base.clone();
        for i in 2.. {
            if !RESERVED.contains(&next.as_str()) && !is_taken(call, &next).await? {
                break;
            }
            next = format!("{}-{i}", base.chars().take(44).collect::<String>());
        }
        slug = Some(next);
    }
    let slug = slug.unwrap_or_default();
    need_free(call, &slug).await?;
    let id = new_id();
    sqlx::query("insert into status_page (id, organization_id, name, slug) values ($1, $2, $3, $4)").bind(&id).bind(&me.org.id).bind(&name).bind(&slug).execute(call.db()).await?;
    // Every service with a check, to start from: who made it takes away what should not be public.
    let mut all: Vec<(String, String)> = sqlx::query_as(
        "select m.service_id, s.name from monitor m join service s on s.id = m.service_id join project p on p.id = s.project_id where p.organization_id = $1 order by s.id",
    )
    .bind(&me.org.id)
    .fetch_all(call.db())
    .await?;
    all.sort_by(|a, b| by_name(&a.1, &b.1));
    for (i, (service, name)) in all.iter().enumerate() {
        sqlx::query("insert into status_component (id, page_id, service_id, name, position) values ($1, $2, $3, $4, $5)")
            .bind(new_id())
            .bind(&id)
            .bind(service)
            .bind(name)
            .bind(i as i32)
            .execute(call.db())
            .await?;
    }
    log(call, &me, "status-page.create", format!("Created the status page {name}"), &id).await;
    Ok(json!({ "id": id }))
}

fn warned(all: Vec<String>) -> Value {
    if all.is_empty() { Value::Null } else { json!({ "warning": all.join(" ") }) }
}

pub async fn delete(call: &Call) -> Done {
    let (me, p) = managed(call).await?;
    sqlx::query("delete from status_page where id = $1").bind(&p.id).execute(call.db()).await?;
    let mut warnings = Vec::new();
    if let Some(domain) = &p.domain {
        if let Some(tunnel) = &p.tunnel_id {
            warnings.extend(drop_cname(&call.app, tunnel, domain).await?);
            if let Err(e) = tunnels::sync_routes(&call.app, tunnel).await {
                warnings.push(format!("The tunnel still routes {domain}: {e:#}. Use Sync routes on the tunnel."));
            }
        } else {
            warnings.extend(drop_address(&call.app, &me.org.id, domain).await);
        }
        certificates::retire_for(&call.app, domain, LOCAL, &me.org.id).await?;
        sync_proxy(call).await?;
    }
    call.log(&me, Entry { action: "status-page.delete", message: format!("Deleted the status page {}", p.name), ..Entry::default() }).await;
    Ok(warned(warnings))
}

async fn sync_proxy(call: &Call) -> sqlx::Result<()> {
    enqueue(call.db(), Job { kind: "proxy.sync", ..Job::default() }).await.map(drop)
}

/* Look */

#[derive(Deserialize, Serialize)]
struct Announcement {
    text: String,
    tone: String,
}

#[derive(Deserialize, Serialize)]
struct WebLink {
    label: String,
    url: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Design {
    theme: String,
    accent: Option<String>,
    description: Option<String>,
    website: Option<String>,
    show_name: bool,
    days: i64,
    show_bars: bool,
    show_uptime: bool,
    show_latency: bool,
    history_days: i64,
    auto_incidents: bool,
    announcement: Option<Announcement>,
    links: Vec<WebLink>,
    footer: Option<String>,
    hide_badge: bool,
    font: String,
    corners: String,
    density: String,
    css: Option<String>,
    noindex: bool,
    labels: Map<String, Value>,
    locale: Option<String>,
}

/// An address that is fine on a public page: no javascript:.
fn web_url(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let has_scheme = text
        .split_once(':')
        .is_some_and(|(s, _)| s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')));
    let url = Url::parse(&if has_scheme { text.to_owned() } else { format!("https://{text}") }).ok()?;
    matches!(url.scheme(), "https" | "http" | "mailto").then(|| url.into())
}

fn language(text: &str) -> Option<String> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z]{2,8}(-[a-z0-9]{1,8})*$").expect("the pattern is valid"));
    if !TAG.is_match(text) {
        return None;
    }
    // "pt-br": pt-BR, "zh-hant": zh-Hant.
    let parts = text.split('-').enumerate().map(|(i, p)| match (i, p.len()) {
        (0, _) => p.to_lowercase(),
        (_, 2) => p.to_uppercase(),
        (_, 4) if p.bytes().all(|b| b.is_ascii_alphabetic()) => p[..1].to_uppercase() + &p[1..].to_lowercase(),
        _ => p.to_lowercase(),
    });
    Some(parts.collect::<Vec<_>>().join("-"))
}

impl Design {
    fn checked(mut self) -> Result<Self> {
        static STYLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</?\s*style").expect("the pattern is valid"));
        let one_of = |v: &str, field: &str, all: &[&str]| if all.contains(&v) { Ok(()) } else { Err(told(format!("{field}: Choose one of {}", all.join(", ")))) };
        one_of(&self.theme, "theme", &["auto", "light", "dark"])?;
        one_of(&self.font, "font", &["sans", "serif", "mono"])?;
        one_of(&self.corners, "corners", &["round", "square"])?;
        one_of(&self.density, "density", &["comfortable", "compact"])?;
        if ![30, 60, 90].contains(&self.days) {
            return Err(told("days: Choose 30, 60 or 90"));
        }
        whole(self.history_days, "historyDays", 0, 90)?;
        let text = |v: Option<String>, field: &str, most: usize| -> Result<Option<String>> { Ok(v.map(|t| sized(&t, field, 0, most, "")).transpose()?.filter(|t| !t.is_empty())) };
        self.accent = match text(self.accent, "accent", 20)? {
            Some(a) => Some(hex_color(&a).ok_or_else(|| told("Enter the accent color as a hex value, like #0a84ff."))?),
            None => None,
        };
        self.website = match text(self.website, "website", 500)? {
            Some(w) => Some(web_url(&w).ok_or_else(|| told("The website link must be an http or https address."))?),
            None => None,
        };
        if self.links.len() > 50 {
            return Err(told("links: Use at most 50 links"));
        }
        self.links.retain(|l| !l.label.trim().is_empty() || !l.url.trim().is_empty());
        for l in &mut self.links {
            l.label = sized(&l.label, "links", 0, 40, "")?;
            if l.label.is_empty() {
                return Err(told("Every link needs a label."));
            }
            l.url = web_url(&l.url).ok_or_else(|| told(format!("The link {} needs an http, https or mailto address.", l.label)))?;
        }
        self.description = text(self.description, "description", 500)?;
        self.footer = text(self.footer, "footer", 500)?;
        if let Some(a) = &mut self.announcement {
            one_of(&a.tone, "announcement", &["info", "warn"])?;
            a.text = sized(&a.text, "announcement", 0, 500, "")?;
        }
        self.announcement = self.announcement.filter(|a| !a.text.is_empty());
        // It goes in a style element, which it must not end.
        self.css = text(self.css, "css", 20_000)?.map(|c| STYLE.replace_all(&c, "").trim().to_owned()).filter(|c| !c.is_empty());
        let mut labels = Map::new();
        for (k, v) in &self.labels {
            let v = sized(v.as_str().unwrap_or_default(), "labels", 0, 200, "")?;
            // Only words that are there and that say something else.
            if usual_word(k).is_some_and(|usual| !v.is_empty() && v != usual) {
                labels.insert(k.clone(), v.into());
            }
        }
        self.labels = labels;
        self.locale = match text(self.locale, "locale", 35)? {
            Some(l) => Some(language(&l).ok_or_else(|| told(format!("{l} is not a language code. Use one like en, de or pt-BR.")))?),
            None => None,
        };
        Ok(self)
    }
}

pub async fn save(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        name: String,
        slug: String,
        design: Design,
    }
    let (me, p) = managed(call).await?;
    let i: Input = call.arg(1)?;
    let (name, slug) = (page_name(&i.name)?, i.slug.trim().to_lowercase());
    if slug != p.slug {
        need_free(call, &slug).await?;
    }
    let mut design = p.design();
    if let (Some(all), Ok(Value::Object(new))) = (design.as_object_mut(), serde_json::to_value(i.design.checked()?)) {
        all.extend(new);
    }
    sqlx::query("update status_page set name = $2, slug = $3, design = $4, updated_at = now() where id = $1")
        .bind(&p.id)
        .bind(&name)
        .bind(slug)
        .bind(design)
        .execute(call.db())
        .await?;
    log(call, &me, "status-page.update", format!("Updated the status page {name}"), &p.id).await;
    Ok(Value::Null)
}

fn picture(call: &Call) -> Result<String> {
    let kind = call.text(1)?;
    if matches!(kind.as_str(), "logo" | "logoDark" | "favicon") { Ok(kind) } else { Err(told("Unknown image.")) }
}

pub async fn upload(call: &Call) -> Done {
    let (_, p) = managed(call).await?;
    let kind = picture(call)?;
    let bytes = call.arg::<Upload>(2).map_err(|_| told("Choose a file."))?.bytes()?;
    let mime = checked_image(&kind, &bytes)?;
    let hash = &sha256_hex_of(&bytes)[..16];
    sqlx::query("update status_page set images = images || jsonb_build_object($2::text, $3::jsonb), updated_at = now() where id = $1")
        .bind(&p.id)
        .bind(kind)
        .bind(json!({ "hash": hash, "mime": mime, "data": STANDARD.encode(&bytes) }))
        .execute(call.db())
        .await?;
    Ok(json!({ "hash": hash }))
}

pub async fn remove_picture(call: &Call) -> Done {
    let (_, p) = managed(call).await?;
    sqlx::query("update status_page set images = images - $2, updated_at = now() where id = $1").bind(&p.id).bind(picture(call)?).execute(call.db()).await?;
    Ok(Value::Null)
}

/* Who sees it, and where */

pub async fn set_visibility(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        visibility: String,
        password: Option<String>,
    }
    let (me, p) = managed(call).await?;
    let i: Input = call.arg(1)?;
    let said = match i.visibility.as_str() {
        "public" => "Published",
        "password" => "Put behind a password",
        "draft" => "Unpublished",
        _ => return Err(told("visibility: Choose who sees the page")),
    };
    let mut hash = p.password_hash.clone();
    if let Some(password) = i.password.filter(|p| !p.is_empty()) {
        match password.encode_utf16().count() {
            n if n < 6 => return Err(told("Use at least 6 characters for the password.")),
            n if n > 200 => return Err(told("password: Use at most 200 characters")),
            _ => {}
        }
        // bcrypt reads 72 bytes: a longer one counts up to there, as it always did.
        let hashed = tokio::task::spawn_blocking(move || bcrypt::non_truncating_hash(&password, 10).or_else(|_| bcrypt::hash(&password.as_bytes()[..72.min(password.len())], 10)));
        hash = Some(hashed.await.map_err(anyhow::Error::from)?.map_err(anyhow::Error::from)?);
    }
    if i.visibility == "password" && hash.is_none() {
        return Err(told("Set a password first."));
    }
    sqlx::query("update status_page set visibility = $2, password_hash = $3, updated_at = now() where id = $1")
        .bind(&p.id)
        .bind(&i.visibility)
        .bind(hash)
        .execute(call.db())
        .await?;
    log(call, &me, "status-page.visibility", format!("{said} the status page {}", p.name), &p.id).await;
    Ok(Value::Null)
}

/// A tunnel that reaches the dashboard's proxy: not one that an app shares between its servers.
async fn local_tunnel(app: &App, id: &str, organization_id: &str) -> Result<Tunnel> {
    let t = Tunnel::find(app, id).await?.filter(|t| t.organization_id == organization_id && t.service_id.is_none()).ok_or_else(|| told("Tunnel not found."))?;
    if t.server_id == LOCAL { Ok(t) } else { Err(told("Choose a tunnel on the server the dashboard runs on: it serves the status page.")) }
}

/// Gives the page a name of its own, or takes it away.
pub async fn set_domain(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        domain: String,
        https: bool,
        tunnel_id: Option<String>,
        certificate_id: Option<String>,
    }
    let (me, p) = managed(call).await?;
    let app = &call.app;
    let i: Input = call.arg(1)?;
    let domain = Some(i.domain.trim().to_lowercase()).filter(|d| !d.is_empty());
    if let Some(d) = &domain {
        if !super::servers::is_domain(d) {
            return Err(told("domain: Enter a domain like status.example.com"));
        }
        if let Some(why) = domains::dashboard_conflict(app, false, d).await? {
            return Err(told(why));
        }
        let (of_service, of_page): (bool, bool) =
            sqlx::query_as("select exists (select 1 from domain where hostname = $1), exists (select 1 from status_page where domain = $1 and id <> $2)")
                .bind(d)
                .bind(&p.id)
                .fetch_one(call.db())
                .await?;
        if of_service {
            let parts: Vec<&str> = d.split('.').collect();
            return Err(told(format!("{d} is a domain of a service already. Use another name, like status.{}.", parts[parts.len().saturating_sub(2)..].join("."))));
        }
        if of_page {
            return Err(told(format!("{d} is the domain of another status page.")));
        }
        if let Some(why) = domains::ownership(app, &me.org.id, me.is_root, d).await?.problem(d) {
            return Err(told(why));
        }
    }
    let tunnel_id = i.tunnel_id.filter(|t| domain.is_some() && !t.is_empty());
    let moved = tunnel_id != p.tunnel_id || domain != p.domain;
    if tunnel_id.is_some() && moved && !me.is_admin {
        return Err(told("Only organization admins can route a domain through a tunnel."));
    }
    let tunnel = match &tunnel_id {
        Some(id) => Some(local_tunnel(app, id, &me.org.id).await?),
        None => None,
    };
    let certificate_id = i.certificate_id.filter(|c| domain.is_some() && i.https && tunnel.is_none() && !c.is_empty());
    if let (Some(id), Some(d)) = (&certificate_id, &domain) {
        let found: Option<(String, Vec<String>)> = sqlx::query_as("select name, domains from certificate where id = $1 and organization_id = $2 and server_id = $3")
            .bind(id)
            .bind(&me.org.id)
            .bind(LOCAL)
            .fetch_optional(call.db())
            .await?;
        let (name, names) = found.ok_or_else(|| told("Choose a certificate of your organization on the dashboard's server."))?;
        if !proxy::covers(&names, d) {
            return Err(told(format!("{name} does not cover {d}.")));
        }
    }
    if let (Some(t), Some(d)) = (&tunnel, &domain)
        && moved
    {
        let c = Client::of_account(app, &t.cloudflare_account_id).await?;
        let Ok(Some(zone)) = c.zone_of(d).await else { return Err(told(format!("{d} is not in a zone of the tunnel's Cloudflare account."))) };
        c.point_at_tunnel(&zone, d, &t.cf_tunnel_id, MARK).await.map_err(|e| told(format!("Could not point {d} at the tunnel: {e:#}")))?;
    }
    let mut warnings: Vec<String> = Vec::new();
    // Made, or set right, each time it is saved: also when the name comes from a tunnel.
    if let Some(d) = domain.as_ref().filter(|_| tunnel.is_none() && me.is_admin) {
        warnings.extend(point(app, &me.org.id, d, i.https, certificate_id.as_deref()).await?);
    }
    if let Some(old) = &p.domain {
        if p.tunnel_id.is_none() && (domain.as_ref() != Some(old) || tunnel.is_some()) && me.is_admin {
            warnings.extend(drop_address(app, &me.org.id, old).await);
        }
        if domain.as_ref() != Some(old) {
            certificates::retire_for(app, old, LOCAL, &me.org.id).await?;
        }
        if let Some(t) = p.tunnel_id.as_ref().filter(|_| moved) {
            warnings.extend(drop_cname(app, t, old).await?);
        }
    }
    sqlx::query("update status_page set domain = $2, https = $3, tunnel_id = $4, certificate_id = $5, updated_at = now() where id = $1")
        .bind(&p.id)
        .bind(&domain)
        .bind(i.https && tunnel.is_none())
        .bind(tunnel.as_ref().map(|t| &t.id))
        .bind(&certificate_id)
        .execute(call.db())
        .await?;
    let mut all: Vec<&String> = p.tunnel_id.iter().chain(&tunnel_id).collect();
    all.dedup();
    for id in all {
        if let Err(e) = tunnels::sync_routes(app, id).await {
            tracing::warn!("The routes of the tunnel {id}: {e:#}");
        }
    }
    if let Some(d) = domain.as_ref().filter(|_| i.https && tunnel.is_none() && certificate_id.is_none()) {
        ask_certificate(app, &me.org.id, d).await?;
    }
    sync_proxy(call).await?;
    let message = match &domain {
        Some(d) => format!("Set the domain of the status page {} to {d}{}", p.name, if tunnel.is_some() { " through a Cloudflare Tunnel" } else { "" }),
        None => format!("Removed the domain of the status page {}", p.name),
    };
    log(call, &me, "status-page.domain", message, &p.id).await;
    Ok(warned(warnings))
}

async fn account_of(app: &App, organization_id: &str, name: &str) -> Option<String> {
    dns::account_for(app, &[name.to_owned()], organization_id, Some(Kind::Cloudflare)).await.ok().flatten()
}

/// Removes Serve's records of a name. The answer is why it could not.
async fn drop_records(app: &App, account_id: &str, name: &str, kind: &'static str, content: Option<&str>) -> anyhow::Result<()> {
    let c = Client::of_account(app, account_id).await?;
    let Some(zone) = c.zone_of(name).await? else { return Ok(()) };
    for r in c.records(&zone, Some(name), Some(kind)).await? {
        // One that someone else made stays.
        if r.comment.as_deref() == Some(MARK) && content.is_none_or(|t| r.content == t) {
            c.remove(&zone, &r.id).await?;
        }
    }
    Ok(())
}

async fn drop_cname(app: &App, tunnel_id: &str, name: &str) -> Result<Option<String>> {
    let Some(t) = Tunnel::find(app, tunnel_id).await? else { return Ok(None) };
    let done = drop_records(app, &t.cloudflare_account_id, name, "CNAME", Some(&format!("{}.cfargotunnel.com", t.cf_tunnel_id))).await;
    Ok(done.err().map(|e| format!("The record Serve made for {name} was not removed: {e:#}. Remove it at your DNS provider.")))
}

async fn drop_address(app: &App, organization_id: &str, name: &str) -> Option<String> {
    let account = account_of(app, organization_id, name).await?;
    let done = drop_records(app, &account, name, "A", None).await;
    done.err().map(|e| format!("The A record Serve made for {name} was not removed: {e:#}. Remove it at your DNS provider."))
}

/// Only Cloudflare's proxy trusts a certificate of its own kind, so the page has to go through it.
async fn needs_cloudflare(app: &App, organization_id: &str, name: &str, https: bool, certificate_id: Option<&str>) -> sqlx::Result<bool> {
    Ok(https && proxy::best_certificate(app, organization_id, LOCAL, name, certificate_id).await?.is_some_and(|(_, provider)| provider == "cloudflare-origin"))
}

async fn own_ip(app: &App) -> sqlx::Result<Option<String>> {
    let ip: Option<Option<String>> = sqlx::query_scalar("select public_ip from server where id = $1").bind(LOCAL).fetch_optional(&app.db).await?;
    Ok(ip.flatten().filter(|i| !i.is_empty()))
}

/// Has the name lead to this server, when a Cloudflare account of the organization has it. The answer is why it could not.
async fn point(app: &App, organization_id: &str, name: &str, https: bool, certificate_id: Option<&str>) -> Result<Option<String>> {
    let Some(account) = account_of(app, organization_id, name).await else { return Ok(None) };
    let Some(ip) = own_ip(app).await? else { return Ok(Some(format!("Serve did not create the A record for {name}: set this server's public IP in Server settings."))) };
    let proxied = needs_cloudflare(app, organization_id, name, https, certificate_id).await?;
    let made = async {
        let c = Client::of_account(app, &account).await?;
        let Some(zone) = c.zone_of(name).await? else { return anyhow::Ok(true) };
        Ok(c.point(&zone, name, &ip, proxied, MARK).await?.is_some())
    };
    Ok(match made.await {
        // One that someone else made, and that leads here, stays as it is.
        Ok(false) if proxied => {
            Some(format!("{name} has an A record you made. Its certificate is a Cloudflare Origin certificate: turn on the proxy (orange cloud) for it in Cloudflare."))
        }
        Ok(_) => None,
        Err(e) => Some(format!("Serve could not create the A record for {name}: {e:#}")),
    })
}

/// A certificate for the page's name, unless one covers it. Caddy and Traefik get their own.
async fn ask_certificate(app: &App, organization_id: &str, name: &str) -> Result<()> {
    let kind: Option<String> = sqlx::query_scalar("select proxy_kind from server where id = $1").bind(LOCAL).fetch_optional(&app.db).await?;
    if kind.is_some_and(|k| k != "nginx") || settings::text(&app.db, "acmeEmail").await?.is_none() {
        return Ok(());
    }
    let all: Vec<(String, Vec<String>, String, String)> =
        sqlx::query_as("select id, domains, provider, status from certificate where organization_id = $1 and server_id = $2 order by created_at, id")
            .bind(organization_id)
            .bind(LOCAL)
            .fetch_all(&app.db)
            .await?;
    let covering: Vec<_> = all.iter().filter(|(_, names, ..)| proxy::covers(names, name)).collect();
    if covering.iter().any(|(.., s)| matches!(s.as_str(), "active" | "pending" | "issuing")) {
        return Ok(());
    }
    if let Some((id, ..)) = covering.iter().find(|(_, _, provider, _)| provider != "custom") {
        return Ok(certificates::ask(app, id, 2).await?);
    }
    let account = account_of(app, organization_id, name).await;
    let provider = if account.is_some() { "letsencrypt-cloudflare" } else { "letsencrypt-http" };
    certificates::request(app, organization_id, LOCAL, name, &[name.to_owned()], provider, account.as_deref(), 2).await?;
    Ok(())
}

/// Where the name leads now, and where it should.
pub async fn check_domain(call: &Call) -> Done {
    let (me, p) = managed(call).await?;
    let app = &call.app;
    let name = p.domain.as_ref().ok_or_else(|| told("The page has no domain."))?;
    let expected = own_ip(app).await?;
    let found = dns::status(app, name, expected.as_deref(), Expected { organization_id: Some(&me.org.id), tunnel: p.tunnel_id.is_some(), ..Expected::default() }).await;
    let status = found["status"].as_str().unwrap_or("unknown");
    // "ok" without an origin is straight to this server: a browser refuses Cloudflare's own kind of certificate there.
    let straight = status == "ok" && found["origin"].is_null();
    let needs_proxy = p.tunnel_id.is_none() && straight && needs_cloudflare(app, &me.org.id, name, p.https, p.certificate_id.as_deref()).await?;
    let can_create =
        me.is_admin && p.tunnel_id.is_none() && expected.is_some() && (!matches!(status, "ok" | "proxied") || needs_proxy) && account_of(app, &me.org.id, name).await.is_some();
    Ok(json!({ "status": status, "records": found["records"], "expected": expected, "canCreate": can_create, "needsProxy": needs_proxy }))
}

pub async fn create_record(call: &Call) -> Done {
    let (me, p) = managed(call).await?;
    if !me.is_admin {
        return Err(told("Only organization admins can create DNS records."));
    }
    let Some(name) = p.domain.as_ref().filter(|_| p.tunnel_id.is_none()) else { return Err(told("Only a domain on the public IP route has an A record.")) };
    if account_of(&call.app, &me.org.id, name).await.is_none() {
        return Err(told(format!("No connected Cloudflare account manages {name}. Add the A record where its DNS is.")));
    }
    if let Some(why) = point(&call.app, &me.org.id, name, p.https, p.certificate_id.as_deref()).await? {
        return Err(told(why));
    }
    log(call, &me, "status-page.domain", format!("Created the A record of {name} for the status page {}", p.name), &p.id).await;
    Ok(Value::Null)
}

/* Components */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    service_id: Option<String>,
    name: String,
    description: Option<String>,
    group: Option<String>,
}

impl Part {
    /// A page must not show the checks of another organization.
    async fn checked(call: &Call, me: &Member, i: usize) -> Result<Self> {
        let p: Self = call.arg(i)?;
        let filled = |v: String| Some(v).filter(|v| !v.is_empty());
        let name = sized(&p.name, "", 1, 80, "Give the component a name.")?;
        let description = filled(sized(p.description.as_deref().unwrap_or_default(), "description", 0, 300, "")?);
        let group = filled(sized(p.group.as_deref().unwrap_or_default(), "group", 0, 60, "")?);
        let service_id = p.service_id.filter(|s| !s.is_empty());
        if let Some(id) = &service_id {
            Service::load(call.db(), id).await?.filter(|s| s.organization_id == me.org.id).ok_or_else(|| told("Service not found."))?;
        }
        Ok(Self { service_id, name, description, group })
    }
}

pub async fn add_component(call: &Call) -> Done {
    let (me, p) = managed(call).await?;
    let c = Part::checked(call, &me, 1).await?;
    let id = new_id();
    sqlx::query(
        "insert into status_component (id, page_id, service_id, name, description, group_name, position)
         values ($1, $2, $3, $4, $5, $6, (select coalesce(max(position) + 1, 0) from status_component where page_id = $2))",
    )
    .bind(&id)
    .bind(&p.id)
    .bind(c.service_id)
    .bind(c.name)
    .bind(c.description)
    .bind(c.group)
    .execute(call.db())
    .await?;
    touch(call, &p.id).await?;
    Ok(json!({ "id": id }))
}

/// The component that the first argument names, and its page's id.
async fn component(call: &Call, me: &Member) -> Result<(String, String)> {
    let id = call.text(0)?;
    let page: Option<String> = sqlx::query_scalar("select p.id from status_component c join status_page p on p.id = c.page_id where c.id = $1 and p.organization_id = $2")
        .bind(&id)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    Ok((id, page.ok_or_else(|| told("Component not found."))?))
}

pub async fn update_component(call: &Call) -> Done {
    let me = manager(call).await?;
    let (id, page_id) = component(call, &me).await?;
    let c = Part::checked(call, &me, 1).await?;
    sqlx::query("update status_component set service_id = $2, name = $3, description = $4, group_name = $5 where id = $1")
        .bind(id)
        .bind(c.service_id)
        .bind(c.name)
        .bind(c.description)
        .bind(c.group)
        .execute(call.db())
        .await?;
    touch(call, &page_id).await?;
    Ok(Value::Null)
}

pub async fn remove_component(call: &Call) -> Done {
    let me = manager(call).await?;
    let (id, page_id) = component(call, &me).await?;
    sqlx::query("delete from status_component where id = $1").bind(id).execute(call.db()).await?;
    touch(call, &page_id).await?;
    Ok(Value::Null)
}

pub async fn order_components(call: &Call) -> Done {
    let (_, p) = managed(call).await?;
    let ids: Vec<String> = call.arg(1)?;
    let mut known: Vec<String> = sqlx::query_scalar("select id from status_component where page_id = $1").bind(&p.id).fetch_all(call.db()).await?;
    let mut given = ids.clone();
    known.sort_unstable();
    given.sort_unstable();
    if known != given {
        return Err(told("The components changed meanwhile. Reload the page and try again."));
    }
    sqlx::query("update status_component c set position = o.n - 1 from unnest($1::text[]) with ordinality as o(id, n) where c.id = o.id").bind(ids).execute(call.db()).await?;
    touch(call, &p.id).await?;
    Ok(Value::Null)
}

/* Incidents and maintenance */

fn time(text: Option<&str>) -> Result<Option<DateTime<Utc>>> {
    let Some(text) = text.filter(|t| !t.is_empty()) else { return Ok(None) };
    DateTime::parse_from_rfc3339(text).map(|t| Some(t.to_utc())).map_err(|_| told("Enter a valid date and time."))
}

fn window(starts: Option<DateTime<Utc>>, ends: Option<DateTime<Utc>>) -> Result<()> {
    let (Some(starts), Some(ends)) = (starts, ends) else { return Err(told("Set when the maintenance starts and ends.")) };
    if ends <= starts { Err(told("The maintenance must end after it starts.")) } else { Ok(()) }
}

fn impact(v: &str) -> Result<()> {
    if matches!(v, "minor" | "major" | "critical") { Ok(()) } else { Err(told("impact: Choose how bad it is")) }
}

/// Who hears of a post.
#[derive(Deserialize)]
struct Hears {
    /// Left out: the subscribers too.
    notify: Option<bool>,
    kinds: Option<Vec<String>>,
    channels: Option<Vec<String>>,
}

impl Hears {
    /// A channel that is not there is a mistake, and not passed over.
    async fn checked(mut self, call: &Call, me: &Member) -> Result<Self> {
        if self.kinds.iter().flatten().any(|k| !KINDS.contains(&k.as_str())) {
            return Err(told("kinds: Choose who hears about it"));
        }
        if let Some(ids) = self.channels.take() {
            self.channels = Some(channels(call, me, ids).await?);
        }
        Ok(self)
    }

    async fn queue(&self, call: &Call, notice_id: &str, event: &str) -> sqlx::Result<()> {
        let payload = json!({ "noticeId": notice_id, "event": event, "notify": self.notify.unwrap_or(true), "kinds": self.kinds, "channels": self.channels });
        enqueue(call.db(), Job { kind: "status.notify", payload, ..Job::default() }).await.map(drop)
    }
}

async fn channels(call: &Call, me: &Member, ids: Vec<String>) -> Result<Vec<String>> {
    let mut wanted: Vec<String> = Vec::new();
    for id in ids {
        if !wanted.contains(&id) {
            wanted.push(id);
        }
    }
    let n: i64 =
        sqlx::query_scalar("select count(*) from notification_channel where organization_id = $1 and id = any($2)").bind(&me.org.id).bind(&wanted).fetch_one(call.db()).await?;
    if n as usize == wanted.len() { Ok(wanted) } else { Err(told("A notification channel was not found.")) }
}

async fn of_page(call: &Call, page_id: &str, ids: &[String]) -> sqlx::Result<Json<Vec<String>>> {
    sqlx::query_scalar("select id from status_component where page_id = $1 and id = any($2) order by position, id").bind(page_id).bind(ids).fetch_all(call.db()).await.map(Json)
}

pub async fn create_notice(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct New {
        kind: String,
        title: String,
        impact: String,
        state: String,
        component_ids: Vec<String>,
        body: String,
        starts_at: Option<String>,
        ends_at: Option<String>,
        #[serde(flatten)]
        hears: Hears,
    }
    let (me, p) = managed(call).await?;
    let n: New = call.arg(1)?;
    let is_incident = match n.kind.as_str() {
        "incident" => true,
        "maintenance" => false,
        _ => return Err(told("kind: Choose an incident or a maintenance")),
    };
    let title = sized(&n.title, "", 1, 160, "Give it a title.")?;
    impact(&n.impact)?;
    if !STATES.contains(&n.state.as_str()) {
        return Err(told("state: Pick the incident's state."));
    }
    let body = sized(&n.body, "body", 0, 5000, "")?;
    let (starts, ends) = (time(n.starts_at.as_deref())?, time(n.ends_at.as_deref())?);
    if !is_incident {
        window(starts, ends)?;
    } else if body.is_empty() {
        return Err(told("Write what is happening: visitors read this first."));
    }
    // Before anything is saved: a wrong channel must not leave an incident behind.
    let hears = n.hears.checked(call, &me).await?;
    let (id, now) = (new_id(), Utc::now());
    let components = of_page(call, &p.id, &n.component_ids).await?;
    let mut tx = call.db().begin().await?;
    sqlx::query(
        "insert into status_notice (id, page_id, kind, title, impact, state, component_ids, starts_at, ends_at, resolved_at, start_notified, created_by) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(&id)
    .bind(&p.id)
    .bind(&n.kind)
    .bind(&title)
    .bind(&n.impact)
    .bind(if is_incident { n.state.as_str() } else { "investigating" })
    .bind(components)
    .bind(starts.or(is_incident.then_some(now)))
    .bind(ends.filter(|_| !is_incident))
    .bind((is_incident && n.state == "resolved").then_some(now))
    // One that began already is told as it is posted, and not again when its start is noticed.
    .bind(!is_incident && starts.is_some_and(|s| s <= now))
    .bind(&me.user.id)
    .execute(&mut *tx)
    .await?;
    if !body.is_empty() {
        sqlx::query("insert into status_notice_update (id, notice_id, state, body) values ($1, $2, $3, $4)")
            .bind(new_id())
            .bind(&id)
            .bind(if is_incident { n.state.as_str() } else { "scheduled" })
            .bind(body)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    touch(call, &p.id).await?;
    let (action, what) = if is_incident { ("status-page.incident", "Posted the incident") } else { ("status-page.maintenance", "Planned the maintenance") };
    log(call, &me, action, format!("{what} {title}"), &p.id).await;
    hears.queue(call, &id, "created").await?;
    Ok(json!({ "id": id }))
}

/// The notice that the first argument names.
async fn notice(call: &Call, me: &Member) -> Result<Notice> {
    let n: Option<Notice> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{NOTICE} where id = $1 and page_id in (select id from status_page where organization_id = $2)")))
        .bind(call.text(0)?)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    n.ok_or_else(|| told("Not found."))
}

/// "resolved" closes an incident. What is said of a maintenance leaves its times.
pub async fn add_update(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct New {
        state: String,
        body: String,
        #[serde(flatten)]
        hears: Hears,
    }
    let me = manager(call).await?;
    let n = notice(call, &me).await?;
    let new: New = call.arg(1)?;
    let is_incident = n.kind == "incident";
    if !STATES.contains(&new.state.as_str()) && (is_incident || !matches!(new.state.as_str(), "scheduled" | "in-progress" | "completed")) {
        return Err(told("Pick the incident's state."));
    }
    let body = sized(&new.body, "", 1, 5000, "Write the update.")?;
    let hears = new.hears.checked(call, &me).await?;
    let mut tx = call.db().begin().await?;
    let sql = match (is_incident, new.state.as_str()) {
        (true, "resolved") => "update status_notice set state = $2, resolved_at = coalesce(resolved_at, now()) where id = $1",
        (true, _) => "update status_notice set state = $2, resolved_at = null where id = $1",
        // This says it: nobody is told again when its time comes.
        (false, "completed") => {
            "update status_notice set resolved_at = coalesce(resolved_at, now()), start_notified = true, end_notified = true where id = $1 and $2::text is not null"
        }
        (false, "in-progress") => "update status_notice set start_notified = true where id = $1 and $2::text is not null",
        _ => "select 1 where $1::text is not null and $2::text is not null",
    };
    sqlx::query(sql).bind(&n.id).bind(&new.state).execute(&mut *tx).await?;
    sqlx::query("insert into status_notice_update (id, notice_id, state, body) values ($1, $2, $3, $4)")
        .bind(new_id())
        .bind(&n.id)
        .bind(&new.state)
        .bind(body)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    touch(call, &n.page_id).await?;
    hears.queue(call, &n.id, "updated").await?;
    Ok(Value::Null)
}

pub async fn edit_notice(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        title: String,
        impact: String,
        component_ids: Vec<String>,
        starts_at: Option<String>,
        ends_at: Option<String>,
        #[serde(default, deserialize_with = "given")]
        postmortem: Option<Option<String>>,
    }
    let me = manager(call).await?;
    let n = notice(call, &me).await?;
    let i: Input = call.arg(1)?;
    let title = sized(&i.title, "", 1, 160, "Give it a title.")?;
    impact(&i.impact)?;
    let (starts, ends) = (time(i.starts_at.as_deref())?, time(i.ends_at.as_deref())?);
    let is_maintenance = n.kind == "maintenance";
    if is_maintenance {
        window(starts, ends)?;
    }
    let told = match i.postmortem {
        Some(text) => Some(sized(text.as_deref().unwrap_or_default(), "postmortem", 0, 20_000, "")?).filter(|t| !t.is_empty()),
        None => n.postmortem.clone(),
    };
    sqlx::query("update status_notice set title = $2, impact = $3, component_ids = $4, starts_at = coalesce($5, starts_at), ends_at = case when $7 then $6 else ends_at end, postmortem = $8 where id = $1")
        .bind(&n.id)
        .bind(title)
        .bind(i.impact)
        .bind(of_page(call, &n.page_id, &i.component_ids).await?)
        .bind(starts)
        .bind(ends)
        .bind(is_maintenance)
        .bind(told)
        .execute(call.db())
        .await?;
    touch(call, &n.page_id).await?;
    Ok(Value::Null)
}

pub async fn delete_notice(call: &Call) -> Done {
    let me = manager(call).await?;
    let n = notice(call, &me).await?;
    sqlx::query("delete from status_notice where id = $1").bind(&n.id).execute(call.db()).await?;
    touch(call, &n.page_id).await?;
    log(call, &me, "status-page.notice-delete", format!("Deleted {} from a status page", n.title), &n.page_id).await;
    Ok(Value::Null)
}

/* Messages to use again */

async fn templates(call: &Call, id: &str) -> sqlx::Result<Vec<Value>> {
    Ok(sqlx::query_scalar::<_, Json<Vec<Value>>>("select templates from status_page where id = $1").bind(id).fetch_one(call.db()).await?.0)
}

async fn save_templates(call: &Call, id: &str, all: Vec<Value>) -> sqlx::Result<()> {
    sqlx::query("update status_page set templates = $2 where id = $1").bind(id).bind(Json(all)).execute(call.db()).await.map(drop)
}

/// One with the same name is replaced.
pub async fn save_template(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct New {
        name: String,
        title: String,
        impact: String,
        body: String,
    }
    let (_, p) = managed(call).await?;
    let n: New = call.arg(1)?;
    let name = sized(&n.name, "", 1, 60, "Name the template.")?;
    let (title, body) = (sized(&n.title, "title", 0, 160, "")?, sized(&n.body, "body", 0, 5000, "")?);
    impact(&n.impact)?;
    let mut all = templates(call, &p.id).await?;
    all.retain(|t| t["name"].as_str().unwrap_or_default().to_lowercase() != name.to_lowercase());
    all.push(json!({ "id": new_id(), "name": name, "title": title, "impact": n.impact, "body": body }));
    all.sort_by(|a, b| by_name(a["name"].as_str().unwrap_or_default(), b["name"].as_str().unwrap_or_default()));
    save_templates(call, &p.id, all).await?;
    Ok(Value::Null)
}

pub async fn delete_template(call: &Call) -> Done {
    let (_, p) = managed(call).await?;
    let id = call.text(1)?;
    let mut all = templates(call, &p.id).await?;
    all.retain(|t| t["id"] != id);
    save_templates(call, &p.id, all).await?;
    Ok(Value::Null)
}

/* Subscribers */

pub async fn save_subscriptions(call: &Call) -> Done {
    #[derive(Deserialize, Serialize)]
    struct Offers {
        email: bool,
        slack: bool,
        discord: bool,
        webhook: bool,
        rss: bool,
        components: bool,
        outages: bool,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        subscribe: Offers,
        team_channel_ids: Vec<String>,
    }
    let (me, p) = managed(call).await?;
    let i: Input = call.arg(1)?;
    let wanted = channels(call, &me, i.team_channel_ids).await?;
    sqlx::query("update status_page set subscribe = $2, team_channel_ids = $3, updated_at = now() where id = $1")
        .bind(&p.id)
        .bind(Json(i.subscribe))
        .bind(Json(wanted))
        .execute(call.db())
        .await?;
    log(call, &me, "status-page.update", format!("Changed the subscriptions of the status page {}", p.name), &p.id).await;
    Ok(Value::Null)
}

pub async fn remove_subscriber(call: &Call) -> Done {
    let me = manager(call).await?;
    let id: Option<String> = sqlx::query_scalar("select s.id from status_subscriber s join status_page p on p.id = s.page_id where s.id = $1 and p.organization_id = $2")
        .bind(call.text(0)?)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    subscribers::remove(&call.app, &id.ok_or_else(|| told("Subscriber not found."))?).await?;
    Ok(Value::Null)
}

pub async fn list_subscribers(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        q: Option<String>,
        kind: Option<String>,
        offset: Option<i64>,
    }
    let (_, p) = managed(call).await?;
    let i: Input = call.arg(1)?;
    let offset = whole(i.offset.unwrap_or(0), "offset", 0, 1_000_000)?;
    if i.kind.as_ref().is_some_and(|k| !KINDS.contains(&k.as_str())) || i.q.as_ref().is_some_and(|q| q.len() > 800) {
        return Err(told("Invalid input: that list is not there."));
    }
    Ok(editor::rows(&call.app, &p.id, i.q.as_deref(), i.kind.as_deref(), offset).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!((slug_of("Acmé  Cloud!"), slug_of("日本")), ("acme-cloud".into(), String::new()));
        assert_eq!(
            ["acme.test", "mailto:a@b.co", "javascript:alert(1)", "data:x", " ", "http://x/y"].map(web_url),
            [Some("https://acme.test/".into()), Some("mailto:a@b.co".into()), None, None, None, Some("http://x/y".into())]
        );
        assert_eq!(["pt-br", "DE", "zh-hant-tw", "x y", "1"].map(language), [Some("pt-BR".into()), Some("de".into()), Some("zh-Hant-TW".into()), None, None]);
        assert!(time(Some("2027-01-02T03:04:05.000Z")).is_ok_and(|t| t.is_some()) && time(Some("x")).is_err() && time(None).is_ok_and(|t| t.is_none()));
    }
}
