//! Public status pages: what they may look like, the levels they show, and who sees them.

pub mod editor;
pub mod routes;
pub mod subscribers;
pub mod view;

use std::sync::LazyLock;

use axum::http::{HeaderMap, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use sqlx::{FromRow, types::Json};

use crate::{
    App,
    access::session,
    common::{crypto::same, settings},
};

/* Levels */

/// Worse ones come later. Unknown, without a check yet, never hides a real state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Unknown,
    Operational,
    Maintenance,
    Degraded,
    Partial,
    Major,
}

impl Level {
    pub fn id(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Operational => "operational",
            Self::Maintenance => "maintenance",
            Self::Degraded => "degraded",
            Self::Partial => "partial",
            Self::Major => "major",
        }
    }

    pub fn color(self) -> &'static str {
        match self {
            Self::Operational => "#1a9a52",
            Self::Maintenance => "#2f6fdb",
            Self::Degraded => "#c47a00",
            Self::Partial => "#e0601b",
            Self::Major => "#d9342b",
            Self::Unknown => "#8b9099",
        }
    }

    /// What a posted incident means for its components.
    pub fn of_impact(impact: &str) -> Self {
        match impact {
            "minor" => Self::Degraded,
            "major" => Self::Partial,
            _ => Self::Major,
        }
    }
}

pub fn worst(all: impl IntoIterator<Item = Level>) -> Level {
    all.into_iter().max().unwrap_or(Level::Unknown)
}

pub const STATES: [&str; 4] = ["investigating", "identified", "monitoring", "resolved"];

type Time = DateTime<Utc>;

pub fn iso(t: Time) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Where a maintenance window is: by its times, unless someone ended it.
pub fn phase(starts: Option<Time>, ends: Option<Time>, resolved: Option<Time>, now: Time) -> &'static str {
    if resolved.is_some() {
        "completed"
    } else if starts.is_some_and(|t| t > now) {
        "scheduled"
    } else if ends.is_some_and(|t| t <= now) {
        "completed"
    } else {
        "in-progress"
    }
}

/* Look and words */

#[derive(Deserialize)]
struct Defaults {
    labels: Map<String, Value>,
    design: Map<String, Value>,
    subscribe: Map<String, Value>,
    impact: Map<String, Value>,
}

static DEFAULTS: LazyLock<Defaults> = LazyLock::new(|| serde_json::from_str(include_str!("../../data/status/defaults.json")).expect("the file fits its type"));

fn with(defaults: &Map<String, Value>, saved: &Value) -> Value {
    let mut out = defaults.clone();
    out.extend(saved.as_object().cloned().unwrap_or_default());
    Value::Object(out)
}

pub fn design(saved: &Value) -> Value {
    with(&DEFAULTS.design, saved)
}

/// Which ways to subscribe it offers, and what subscribers hear.
pub fn offers(saved: &Value) -> Value {
    with(&DEFAULTS.subscribe, saved)
}

/// The fixed texts of a page: its own words over the usual ones.
pub struct Words(Map<String, Value>);

impl Words {
    pub fn of(design: &Value) -> Self {
        let mut all = DEFAULTS.labels.clone();
        for (k, v) in design["labels"].as_object().into_iter().flatten() {
            if let (Some(to), Some(text)) = (all.get_mut(k), v.as_str().map(str::trim).filter(|t| !t.is_empty())) {
                *to = text.into();
            }
        }
        Self(all)
    }

    pub fn get(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    pub fn state(&self, key: &str) -> String {
        self.0.get(&format!("state.{key}")).and_then(Value::as_str).unwrap_or(key).to_owned()
    }
}

/// A word's usual text. None: there is no such word.
pub fn usual_word(key: &str) -> Option<&'static str> {
    DEFAULTS.labels.get(key).and_then(Value::as_str)
}

pub fn impact_text(impact: &str) -> &'static str {
    DEFAULTS.impact.get(impact).and_then(Value::as_str).unwrap_or_default()
}

/* Pages */

#[derive(Debug, Clone, FromRow)]
pub struct Page {
    pub id: String,
    pub organization_id: String,
    pub name: String,
    pub slug: String,
    pub domain: Option<String>,
    pub https: bool,
    pub certificate_id: Option<String>,
    pub tunnel_id: Option<String>,
    pub visibility: String,
    pub password_hash: Option<String>,
    pub design: Value,
    pub subscribe: Value,
    pub team_channel_ids: Json<Vec<String>>,
    /// The marks of its pictures, by their kind: the pictures themselves can be large.
    pub pictures: Value,
}

const PAGE: &str = "select id, organization_id, name, slug, domain, https, certificate_id, tunnel_id, visibility, password_hash, design, subscribe, team_channel_ids,
  (select coalesce(jsonb_object_agg(k, v->'hash'), '{}') from jsonb_each(images) as i(k, v)) as pictures from status_page";

impl Page {
    pub async fn by_slug(app: &App, slug: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{PAGE} where slug = $1"))).bind(slug.to_lowercase()).fetch_optional(&app.db).await
    }

    pub async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{PAGE} where id = $1"))).bind(id).fetch_optional(&app.db).await
    }

    pub async fn of_organization(app: &App, organization_id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{PAGE} where organization_id = $1 order by name"))).bind(organization_id).fetch_all(&app.db).await
    }

    pub fn design(&self) -> Value {
        design(&self.design)
    }

    /// The page's path on the dashboard's address.
    pub fn path(&self) -> String {
        format!("/status/{}", self.slug)
    }

    /// Where visitors open it. Cloudflare serves HTTPS for one that goes through a tunnel.
    pub async fn url(&self, app: &App) -> sqlx::Result<String> {
        if let Some(domain) = self.domain.as_ref().filter(|d| !d.is_empty()) {
            return Ok(format!("{}://{domain}", if self.https || self.tunnel_id.is_some() { "https" } else { "http" }));
        }
        Ok(format!("{}{}", settings::public_base_url(&app.db).await?, self.path()))
    }

    fn picture(&self, kind: &str) -> Option<&str> {
        self.pictures[kind].as_str()
    }

    /// Its icon, with the mark of the picture that it shows now: a new one shows at once.
    pub async fn icon_url(&self, app: &App, base: &str) -> sqlx::Result<String> {
        let mark = match self.picture("favicon").or_else(|| self.picture("logo")) {
            Some(own) => Some(own.to_owned()),
            None => {
                let brand = settings::get(&app.db, "branding").await?.unwrap_or_default();
                [&brand["favicon"], &brand["logo"]].into_iter().find(|v| v.is_object()).and_then(|v| v["hash"].as_str()).map(str::to_owned)
            }
        };
        Ok(format!("{base}/icon?v={}", mark.as_deref().unwrap_or("default")))
    }

    pub fn logo_url(&self, base: &str, dark: bool) -> Option<String> {
        if dark { self.picture("logoDark").map(|h| format!("{base}/logo?dark=1&v={h}")) } else { self.picture("logo").map(|h| format!("{base}/logo?v={h}")) }
    }

    /// Proof that a visitor knew the password. A new password ends every old one.
    fn proof(&self, app: &App) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(app.auth_secret.as_bytes()).expect("any length of key is fine");
        mac.update(format!("status-unlock:{}:{}", self.id, self.password_hash.as_deref().unwrap_or_default()).as_bytes());
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    fn cookie(&self) -> String {
        format!("serve_status_{}", self.id)
    }

    /// Who sees it. A draft is there only for members, and one with a password asks for it.
    async fn access(&self, app: &App, headers: &HeaderMap) -> crate::common::error::Result<Access> {
        if self.visibility == "public" {
            return Ok(Access::Open { is_member: false });
        }
        if let Some(user_id) = session::user_id(app, headers).await? {
            let is_member: bool = sqlx::query_scalar("select exists (select 1 from member where organization_id = $1 and user_id = $2)")
                .bind(&self.organization_id)
                .bind(user_id)
                .fetch_one(&app.db)
                .await?;
            if is_member {
                return Ok(Access::Open { is_member });
            }
        }
        if self.visibility == "draft" || self.password_hash.is_none() {
            return Ok(Access::Hidden);
        }
        let name = self.cookie();
        let cookies = headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';'));
        let given = cookies.filter_map(|c| c.trim().split_once('=')).find(|(n, _)| *n == name).map(|(_, v)| v);
        Ok(if given.is_some_and(|g| same(g, &self.proof(app))) { Access::Open { is_member: false } } else { Access::Locked })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Access {
    Open { is_member: bool },
    Locked,
    Hidden,
}

/// The line at the end of a page.
pub async fn powered_by(app: &App) -> Value {
    match crate::notify::email::brand(app).await {
        name if name == "Serve" => json!({ "name": name, "url": "https://serve.bd" }),
        name => json!({ "name": name, "url": null }),
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;

    #[test]
    fn rules() {
        assert_eq!((worst([]), worst([Level::Operational, Level::Partial, Level::Unknown])), (Level::Unknown, Level::Partial));
        let now = Utc::now();
        let at = |h: i64| Some(now + TimeDelta::hours(h));
        assert_eq!(
            [phase(at(1), at(2), None, now), phase(at(-1), at(1), None, now), phase(at(-2), at(-1), None, now), phase(at(-1), at(1), at(0), now), phase(None, None, None, now)],
            ["scheduled", "in-progress", "completed", "completed", "in-progress"]
        );
        let d = design(&json!({ "days": 30, "labels": { "today": " Heute ", "nope": "x", "updated": " " } }));
        let w = Words::of(&d);
        assert_eq!((w.get("today"), w.get("updated"), w.get("nope"), w.state("resolved"), w.state("x")), ("Heute", "Updated", "", "Resolved".into(), "x".into()));
        assert!(d["days"] == 30 && d["historyDays"] == 14 && offers(&Value::Null)["rss"] == true);
    }
}
