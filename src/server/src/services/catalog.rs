//! One-click templates. The list is read from GitHub, so a new template reaches every instance without a release.
//! Nobody waits for GitHub: pages get the last copy (memory, then the data directory, then the one in this program),
//! and a stale copy is refreshed in the background.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, LazyLock, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use chrono::Utc;
use regex::Regex;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::{common::crypto::sha256_hex, compose::security, instance};

const BUNDLED: &str = include_str!("../../../../templates/index.json");
/// Bumped when the file changes in a way older versions cannot read.
const SCHEMA: i64 = 1;
/// A copy younger than this is used as is.
const FRESH: i64 = 5 * 60_000;
/// After a failed refresh, the next try waits this long.
const RETRY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Deserialize, Serialize)]
// A field this version does not know is a feature it cannot fill: the template is left out.
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Var {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generate: Option<Generate>,
    /// Put in front of a generated value (Garage's access keys start with GK).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Filled with the service's public URL (https://domain); follows the primary domain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_url: Option<bool>,
    /// Filled with the service's public hostname; follows the primary domain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_host: Option<bool>,
    /// Filled with the public URL of another compose service's domain (see `domains`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_host: Option<String>,
    /// Shown on the configure step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Generate {
    Password,
    StrongPassword,
    Secret,
    Hex32,
    Hex16,
    Base64key,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Port {
    pub service: String,
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub website: String,
    /// Tile colour behind the logo (or the first letter).
    pub color: String,
    /// Shown first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub popular: bool,
    /// Mounts the Docker socket or host paths: only Root admins may create it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_access: bool,
    /// Shown before creating (first login, extra ports, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing)]
    min_version: Option<String>,
    /// The compose service and port that get the generated domain.
    pub expose: Port,
    /// Created without a domain (a server other services or bots talk to).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_domain: bool,
    /// More compose services that get a domain of their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<Port>,
    pub vars: Vec<Var>,
    pub compose: String,
    /// The logo has its own colours: it is shown on a plain tile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    full_color_logo: bool,
    #[serde(skip_serializing)]
    logo: Option<String>,
    /// Hash of the logo, for its address.
    #[serde(skip_deserializing, rename = "logo")]
    logo_hash: Option<String>,
}

fn matches(pattern: &'static str) -> impl Fn(&str) -> bool {
    let regex = Regex::new(pattern).expect("a valid pattern");
    move |s| regex.is_match(s)
}

/// Logos show as images only, but a remote file is still kept free of scripts and links.
fn safe_svg(svg: &str) -> bool {
    static STARTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*(<\?xml[^>]*>\s*)?<svg[\s>]").expect("a valid pattern"));
    static ACTIVE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<script|<foreignObject|(?-u:\b)on[a-z]+\s*=|javascript:|<use[^>]+href\s*=(?:[^#]|$)").expect("a valid pattern"));
    STARTS.is_match(svg) && !ACTIVE.is_match(svg)
}

impl Template {
    /// Whether every value is one a template may have.
    fn is_valid(&self) -> bool {
        type Test = Box<dyn Fn(&str) -> bool + Send + Sync>;
        static TESTS: LazyLock<[Test; 5]> = LazyLock::new(|| {
            [
                Box::new(matches(r"^[a-z0-9][a-z0-9-]*$")),
                Box::new(matches(r"^#[0-9a-fA-F]{6}$")),
                Box::new(matches(r"^\d+\.\d+\.\d+$")),
                Box::new(matches(r"^[A-Za-z_][A-Za-z0-9_]*$")),
                Box::new(matches(r"^[A-Za-z0-9_-]{1,16}$")),
            ]
        });
        let [id, color, version, key, prefix] = &*TESTS;
        let sized = |s: &str, min: usize, max: usize| (min..=max).contains(&s.encode_utf16().count());
        let port = |p: &Port| !p.service.is_empty() && p.port > 0;
        let var = |v: &Var| {
            key(&v.key)
                && v.prefix.as_deref().is_none_or(prefix)
                && v.value.as_deref().is_none_or(|v| sized(v, 0, 2000))
                && v.label.as_deref().is_none_or(|v| sized(v, 0, 80))
                && [&v.service_url, &v.service_host].into_iter().flatten().all(|v| !v.is_empty())
        };
        id(&self.id)
            && sized(&self.id, 1, 64)
            && sized(&self.name, 1, 60)
            && sized(&self.description, 1, 200)
            && sized(&self.category, 1, 40)
            // Web pages only, never javascript: from a remote file.
            && url::Url::parse(&self.website).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
            && color(&self.color)
            && self.note.as_deref().is_none_or(|n| sized(n, 0, 500))
            && self.min_version.as_deref().is_none_or(version)
            && port(&self.expose)
            && self.domains.len() <= 4
            && self.domains.iter().all(port)
            && self.vars.iter().all(var)
            && sized(&self.compose, 1, 100_000)
            && self.logo.as_deref().is_none_or(|l| sized(l, 0, 50_000) && safe_svg(l))
    }

    /// The oldest version that can run it is newer than this one.
    fn needs_newer(&self, version: &str) -> bool {
        let base = |v: &str| Version::parse(v).ok().map(|v| (v.major, v.minor, v.patch));
        matches!((self.min_version.as_deref().and_then(base), base(version)), (Some(min), Some(now)) if min > now)
    }

    /// The tile and logo of a service made from it.
    fn brand(&self) -> Value {
        let mut brand = json!({ "color": self.color, "logo": self.logo_hash.as_ref().map(|hash| format!("/api/templates/{}/logo?v={hash}", self.id)) });
        if self.logo_hash.is_some() && self.full_color_logo {
            brand["fullColor"] = true.into();
        }
        brand
    }
}

/// Reads a catalog file. None when the file itself is unusable (not JSON, a newer schema); otherwise each
/// template stands alone: a broken one or one for a newer version is left out.
fn parse(text: &str, version: &str) -> Option<Vec<Template>> {
    #[derive(Deserialize)]
    struct File {
        schema: i64,
        templates: Vec<Value>,
    }
    let file: File = serde_json::from_str(text).ok().filter(|f: &File| f.schema <= SCHEMA)?;
    let mut seen = HashSet::new();
    let mut templates = Vec::with_capacity(file.templates.len());
    for item in file.templates {
        let id = item["id"].as_str().unwrap_or("?").to_owned();
        match Template::deserialize(item) {
            Ok(mut t) if t.is_valid() && !t.needs_newer(version) && seen.insert(t.id.clone()) => {
                // The file says what it needs, but what it mounts decides: only Root admins create host access.
                t.host_access = t.host_access || !security::issues(&t.compose).is_empty();
                t.logo_hash = t.logo.as_ref().map(|svg| sha256_hex(svg)[..12].to_owned());
                templates.push(t);
            }
            _ => tracing::debug!("Template {id} is left out"),
        }
    }
    Some(templates)
}

/// The copy in this program.
static OWN: LazyLock<Arc<Vec<Template>>> = LazyLock::new(|| Arc::new(parse(BUNDLED, &instance::version()).unwrap_or_default()));

#[derive(Clone)]
struct Copy {
    templates: Arc<Vec<Template>>,
    /// When it was last confirmed against the source, in milliseconds (0: never).
    checked_at: i64,
    etag: Option<String>,
}

/// As Node writes it, so both read each other's copy.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    checked_at: i64,
    etag: Option<String>,
    catalog: String,
}

#[derive(Default)]
pub struct Catalog {
    copy: RwLock<Option<Copy>>,
    /// Held while the list is fetched; when that last started.
    refreshing: Mutex<Option<Instant>>,
}

/// Where the list comes from; "off" keeps the copy in this program.
fn source() -> Option<String> {
    match std::env::var("SERVE_TEMPLATES_URL") {
        Ok(custom) => Some(custom).filter(|c| !c.is_empty() && c != "off"),
        Err(_) => Some(format!("https://raw.githubusercontent.com/{}/main/templates/index.json", instance::update_repository())),
    }
}

fn cache_file() -> PathBuf {
    instance::data_dir().join("cache/templates.json")
}

impl Catalog {
    fn current(&self) -> Option<Copy> {
        self.copy.read().expect("nothing panics while it is held").clone()
    }

    fn keep(&self, copy: Copy) {
        *self.copy.write().expect("nothing panics while it is held") = Some(copy);
    }

    /// The templates now; a stale copy is refreshed in the background.
    pub async fn all(self: &Arc<Self>) -> Arc<Vec<Template>> {
        let copy = match self.current() {
            Some(copy) => copy,
            None => {
                let saved = tokio::task::spawn_blocking(|| {
                    let saved: Saved = serde_json::from_slice(&std::fs::read(cache_file()).ok()?).ok()?;
                    let templates = parse(&saved.catalog, &instance::version()).filter(|t| !t.is_empty())?;
                    Some(Copy { templates: Arc::new(templates), checked_at: saved.checked_at, etag: saved.etag })
                })
                .await
                .ok()
                .flatten();
                let copy = saved.unwrap_or_else(|| Copy { templates: OWN.clone(), checked_at: 0, etag: None });
                self.keep(copy.clone());
                copy
            }
        };
        if let Some(url) = source().filter(|_| Utc::now().timestamp_millis() - copy.checked_at > FRESH) {
            let this = self.clone();
            tokio::spawn(async move {
                let Ok(mut last) = this.refreshing.try_lock() else { return };
                if last.is_some_and(|at| at.elapsed() < RETRY) {
                    return;
                }
                *last = Some(Instant::now());
                if let Err(e) = this.refresh(&url).await {
                    tracing::warn!("Could not refresh the templates from {url}: {e:#}");
                }
            });
        }
        copy.templates
    }

    /// Fetches the list now and says how many templates it has.
    pub async fn reload(&self) -> anyhow::Result<usize> {
        let url = source().context("SERVE_TEMPLATES_URL turns this off")?;
        *self.refreshing.lock().await = Some(Instant::now());
        self.refresh(&url).await?;
        Ok(self.current().map_or(0, |c| c.templates.len()))
    }

    async fn refresh(&self, url: &str) -> anyhow::Result<()> {
        let current = self.current();
        let version = instance::version();
        let mut request = instance::http().get(url).header("user-agent", format!("serve/{version}")).timeout(Duration::from_secs(10));
        if let Some(etag) = current.as_ref().and_then(|c| c.etag.as_deref()) {
            request = request.header("if-none-match", etag);
        }
        let answer = request.send().await?;
        let now = Utc::now().timestamp_millis();
        if let Some(copy) = current.filter(|_| answer.status().as_u16() == 304) {
            self.keep(Copy { checked_at: now, ..copy });
            return Ok(());
        }
        if !answer.status().is_success() {
            bail!("HTTP {}", answer.status().as_u16());
        }
        let etag = answer.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let text = answer.text().await?;
        let (templates, saved) = tokio::task::spawn_blocking(move || {
            // An empty or unreadable file never replaces a working list.
            let templates = parse(&text, &version).filter(|t| !t.is_empty()).context("the catalog file is empty or unreadable")?;
            let saved = Saved { checked_at: now, etag, catalog: text };
            let file = cache_file();
            let written = file.parent().map(std::fs::create_dir_all).transpose().and_then(|_| std::fs::write(&file, serde_json::to_vec(&saved)?));
            if let Err(e) = written {
                tracing::debug!("The templates are not saved in {}: {e}", file.display());
            }
            anyhow::Ok((templates, saved))
        })
        .await??;
        self.keep(Copy { templates: Arc::new(templates), checked_at: now, etag: saved.etag });
        Ok(())
    }

    /// A template by id. One the list dropped is still found in this program's copy, for services made from it.
    pub async fn get(self: &Arc<Self>, id: &str) -> Option<Template> {
        let find = |all: &[Template]| all.iter().find(|t| t.id == id).cloned();
        find(&self.all().await).or_else(|| find(&OWN))
    }

    pub async fn logo(self: &Arc<Self>, id: &str) -> Option<String> {
        let find = |all: &[Template]| all.iter().find(|t| t.id == id).and_then(|t| t.logo.clone());
        find(&self.all().await).or_else(|| find(&OWN))
    }

    /// Tile colour and logo address of every template (dropped ones too, for services made from them).
    pub async fn brands(self: &Arc<Self>) -> HashMap<String, Value> {
        OWN.iter().chain(self.all().await.iter()).map(|t| (t.id.clone(), t.brand())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_template_is_used() {
        let total = serde_json::from_str::<Value>(BUNDLED).unwrap()["templates"].as_array().unwrap().len();
        assert_eq!(OWN.len(), total);
    }

    #[test]
    fn each_template_stands_alone() {
        let one = |change: Value| {
            let mut t = json!({ "id": "a", "name": "A", "description": "d", "category": "c", "website": "https://a.test", "color": "#ffffff", "expose": { "service": "a", "port": 80 },
                "vars": [], "compose": "services: { a: { image: a } }", "logo": null });
            t.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            t
        };
        let count = |t: Vec<Value>| parse(&json!({ "schema": 1, "templates": t }).to_string(), "1.2.3").map(|t| t.len());
        assert_eq!(count(vec![one(json!({})), one(json!({})), json!(3)]), Some(1));
        for bad in [
            json!({ "website": "javascript:alert(1)" }),
            json!({ "color": "red" }),
            json!({ "minVersion": "1.2.4" }),
            json!({ "expose": { "service": "a", "port": 0 } }),
            json!({ "vars": [{ "key": "A", "unknown": true }] }),
            json!({ "vars": [{ "key": "A-B" }] }),
            json!({ "logo": "<svg onload=alert(1)>" }),
            json!({ "logo": "<svg><use href='https://x'/></svg>" }),
        ] {
            assert_eq!(count(vec![one(bad.clone())]), Some(0), "{bad}");
        }
        assert_eq!(count(vec![one(json!({ "minVersion": "1.2.3", "logo": "<svg><use href=#a /></svg>" }))]), Some(1));
        assert!(parse("{}", "1.0.0").is_none() && parse(r#"{"schema":2,"templates":[]}"#, "1.0.0").is_none());
        let mounted = parse(&json!({ "schema": 1, "templates": [one(json!({ "compose": "services: { a: { image: a, privileged: true } }" }))] }).to_string(), "1.0.0").unwrap();
        assert!(mounted[0].host_access);
    }
}
