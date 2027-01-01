//! A member's own overview layout: the shape the dashboard saves.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Layout {
    version: u8,
    rows: Vec<Row>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Row {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    columns: Vec<Column<Item>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Column<T> {
    id: String,
    width: u8,
    items: Vec<T>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Item {
    Widget(Widget),
    Row {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        columns: Vec<Column<Inner>>,
    },
}

/// A widget in a row of its own: it says its kind too.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Inner {
    Widget(Widget),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Widget {
    pub id: String,
    pub r#type: Kind,
    frame: Frame,
    fill: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    pub options: Options,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Frame {
    Card,
    Plain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Glance,
    Attention,
    Projects,
    Project,
    Servers,
    Sites,
    Deploys,
    Progress,
    Activity,
    Builds,
    Updates,
    Uptime,
    Incidents,
    Backups,
    Tasks,
    Certificates,
    Security,
    Traffic,
    Server,
    Service,
    Busiest,
    Storage,
    Ai,
    Greeting,
    Feed,
    Shortcuts,
    Note,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    server_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weeks: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    links: Option<Vec<Link>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Link {
    label: String,
    href: String,
}

impl Widget {
    pub fn new(kind: Kind, id: &str) -> Self {
        Self { id: id.into(), r#type: kind, frame: Frame::Card, fill: false, limit: None, title: None, options: Options::default() }
    }

    /// Most items a list shows.
    pub fn limit(&self) -> i64 {
        let (default, max) = match self.r#type {
            Kind::Deploys => (5, 30),
            Kind::Feed | Kind::Sites => (6, 50),
            Kind::Projects => (8, 50),
            Kind::Attention | Kind::Project | Kind::Servers => (10, 50),
            _ => (5, 50),
        };
        self.limit.unwrap_or(default).clamp(1, max)
    }

    fn is_valid(&self) -> bool {
        let o = &self.options;
        is_id(&self.id)
            && self.limit.is_none_or(|n| (1..=50).contains(&n))
            && o.hours.is_none_or(|h| [24, 168, 720].contains(&h))
            && o.weeks.is_none_or(|w| [12, 26, 52].contains(&w))
            && o.links.iter().flatten().all(|l| !l.label.trim().is_empty() && is_href(&l.href))
    }
}

impl Layout {
    /// A saved layout, or the default one when nothing is saved or it is older than this shape.
    pub fn from_saved(saved: Option<Value>) -> Self {
        saved.and_then(|v| serde_json::from_value::<Self>(v).ok()).filter(Self::is_valid).unwrap_or_else(|| DEFAULT.clone())
    }

    /// One someone wants to save.
    pub fn checked(value: Value) -> Option<Self> {
        serde_json::from_value::<Self>(value).ok().filter(Self::is_valid)
    }

    pub fn widgets(&self) -> impl Iterator<Item = &Widget> {
        self.rows.iter().flat_map(|r| &r.columns).flat_map(|c| &c.items).flat_map(|item| -> Vec<&Widget> {
            match item {
                Item::Widget(w) => vec![w],
                Item::Row { columns, .. } => columns.iter().flat_map(|c| &c.items).map(|Inner::Widget(w)| w).collect(),
            }
        })
    }

    fn is_valid(&self) -> bool {
        fn columns<T>(all: &[Column<T>]) -> bool {
            (1..=4).contains(&all.len()) && all.iter().all(|c| is_id(&c.id) && (1..=4).contains(&c.width) && c.items.len() <= 16)
        }
        let inner = |item: &Item| match item {
            Item::Widget(_) => true,
            Item::Row { id, columns: c, .. } => is_id(id) && columns(c),
        };
        self.version == 2
            && self.rows.len() <= 20
            && self.rows.iter().all(|r| is_id(&r.id) && columns(&r.columns) && r.columns.iter().flat_map(|c| &c.items).all(inner))
            && self.widgets().all(Widget::is_valid)
    }
}

fn is_id(id: &str) -> bool {
    (1..=24).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// A path inside Serve or a web address; never `javascript:` or `//host`.
fn is_href(href: &str) -> bool {
    let href = href.trim();
    let web = ["http://", "https://"].iter().any(|p| href.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)) && href.len() > p.len());
    let path = href.starts_with('/') && !href.starts_with("//");
    !href.chars().any(|c| c == '\\' || c.is_control()) && (path || (web && !href.contains(char::is_whitespace)))
}

static DEFAULT: LazyLock<Layout> = LazyLock::new(|| {
    let widget = |kind: &str, id: &str, frame: &str, fill: bool, limit: Option<i64>| {
        let mut w = json!({ "kind": "widget", "id": id, "type": kind, "frame": frame, "fill": fill, "options": {} });
        if let Some(limit) = limit {
            w["limit"] = json!(limit);
        }
        w
    };
    let column = |id: &str, width: u8, items: Vec<Value>| json!({ "id": id, "width": width, "items": items });
    let layout = json!({
        "version": 2,
        "rows": [
            { "id": "greeting", "columns": [column("greetingc", 1, vec![widget("greeting", "greetingw", "plain", false, None)])] },
            { "id": "now", "columns": [column("nowc", 1, vec![widget("attention", "attentionw", "card", false, None), widget("glance", "glance", "card", false, None)])] },
            { "id": "main", "columns": [
                column("mainl", 2, vec![widget("traffic", "traffic", "card", false, None), widget("deploys", "deploys", "card", true, Some(6))]),
                column("mainr", 1, vec![
                    widget("servers", "servers", "card", false, None),
                    widget("projects", "projects", "card", false, Some(5)),
                    widget("uptime", "uptime", "card", false, Some(3)),
                    widget("backups", "backups", "card", false, Some(3)),
                ]),
            ] },
        ],
    });
    serde_json::from_value(layout).expect("the default layout has the layout's shape")
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anything_but_a_layout_gives_the_default() {
        for saved in [None, Some(json!({})), Some(json!({ "version": 1, "rows": [] })), Some(json!({ "version": 2, "rows": [{ "id": "A B", "columns": [] }] }))] {
            assert_eq!(Layout::from_saved(saved).widgets().count(), 9);
        }
        assert_eq!(Layout::from_saved(Some(json!({ "version": 2, "rows": [] }))).widgets().count(), 0);
    }

    #[test]
    fn links_stay_in_serve_or_on_the_web() {
        assert!(is_href("/servers") && is_href("https://a.test/x"));
        for bad in ["//evil.test", "javascript:alert(1)", "/\\evil", "/\t/evil", "https://", "https://a b"] {
            assert!(!is_href(bad), "{bad}");
        }
    }
}
