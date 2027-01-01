//! What newer builds of an image mean.

pub mod scan;
pub mod updates;

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

/// Images whose second number is a big step too: their data changes form, or steps cannot be skipped.
static SECOND_NUMBER_IS_BIG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|/)(mysql|mariadb|mongo|mongodb-community-server|percona|percona-server|meilisearch|qdrant|cockroach|rabbitmq|gitlab-ce|gitlab-ee|goauthentik/server)$")
        .expect("a valid pattern")
});
/// A version tag: optional v, up to four numbers, then a suffix (-alpine, -bookworm).
static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v?([0-9]+(?:\.[0-9]+){0,3})(?:-[A-Za-z0-9.-]+)?$").expect("a valid pattern"));

/// An image reference as its name and tag.
fn split(reference: &str) -> (&str, &str) {
    match reference.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name, tag),
        _ => (reference, "latest"),
    }
}

/// Whether going from one version to another stays on the same line: the same first number, and for
/// 0.x versions and some images the same second number too.
fn same_line(image: &str, from: &str, to: &str) -> bool {
    let numbers = |v: &str| VERSION.captures(v).map(|m| m[1].split('.').map(str::to_owned).collect::<Vec<_>>());
    let (Some(a), Some(b)) = (numbers(from), numbers(to)) else { return false };
    let second = |v: &[String]| v.get(1).cloned().unwrap_or_default();
    a[0] == b[0] && (!(a[0] == "0" || SECOND_NUMBER_IS_BIG.is_match(image)) || second(&a) == second(&b))
}

/// What a newer build of a tag means. 8-alpine stays version 8; latest follows every new version.
pub fn build_note(image: &Value) -> String {
    let reference = image["ref"].as_str().unwrap_or_default();
    let (name, tag) = split(reference);
    let version = |key: &str| image[key].as_str().filter(|v| !v.is_empty());
    if tag.bytes().any(|b| b.is_ascii_digit()) {
        return "same version, usually security fixes".into();
    }
    match (version("from"), version("to")) {
        (Some(from), Some(to)) if from == to => format!("still version {to}, usually security fixes"),
        (Some(from), Some(to)) if same_line(name, from, to) => format!("version {from} to {to}"),
        (Some(from), Some(to)) => format!("version {from} to {to}, a big step: make a backup first"),
        (None, Some(to)) => format!("version {to}, can be a big step: make a backup first"),
        _ => "can be a new main version: make a backup first".into(),
    }
}

/// latest, stable, alpine: a tag that follows newer versions.
fn is_moving(tag: &str) -> bool {
    !tag.contains(|c: char| c.is_ascii_digit())
}

/// The numbers of a version, to compare: "v1.10" is [1, 10].
fn numbers(tag: &str) -> Vec<u64> {
    VERSION.captures(tag).map(|m| m[1].split('.').map(|n| n.parse().unwrap_or(0)).collect()).unwrap_or_default()
}

/// What stands after a version's numbers: "-alpine".
fn suffix(tag: &str) -> &str {
    VERSION.captures(tag).and_then(|m| m.get(1)).map_or("", |n| &tag[n.end()..])
}

fn first(tag: &str) -> u64 {
    numbers(tag).first().copied().unwrap_or_default()
}

fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    let padded = |t: &str| {
        let mut n = numbers(t);
        n.resize(4, 0);
        n
    };
    padded(a).cmp(&padded(b))
}

/// The highest tag of the same form above one: as many numbers, the same start and end (9-alpine for 8-alpine,
/// never 9.1-alpine). None for tags like latest.
pub fn newer(current: &str, tags: &[String]) -> Option<String> {
    if !VERSION.is_match(current) {
        return None;
    }
    let count = numbers(current).len();
    // A lone number can be a stray build (511 beside 5): it counts when that version has releases too, as the
    // one of now has.
    let released = |t: &str| {
        let start = format!("{}.", first(t));
        tags.iter().any(|x| VERSION.captures(x).is_some_and(|m| m[1].starts_with(&start)))
    };
    let look = count == 1 && released(current);
    let mut best: Option<&String> = None;
    for t in tags {
        let same = VERSION.is_match(t) && t.starts_with('v') == current.starts_with('v') && suffix(t) == suffix(current) && numbers(t).len() == count;
        // An old date or build number (2021.11.28 beside 1.6.3) is no later version.
        if !same || (first(t) >= 1000 && first(current) < 1000) {
            continue;
        }
        if compare(t, best.map_or(current, String::as_str)).is_gt() && (!look || released(t)) {
            best = Some(t);
        }
    }
    best.cloned()
}

/// The highest one above it on the same line.
pub fn small_update(image: &str, current: &str, tags: &[String]) -> Option<String> {
    let line: Vec<String> = tags.iter().filter(|t| same_line(image, current, t)).cloned().collect();
    newer(current, &line)
}

/// The newest versions of an image, to find out which one a moving tag is.
fn newest(moving: &str, tags: &[String], count: usize) -> Vec<String> {
    choices(moving, tags).into_iter().filter(|t| VERSION.is_match(t) && first(t) <= 9999).take(count).collect()
}

/// The versions to offer beside the current one, which comes first: of the same form, from high to low.
pub fn choices(current: &str, tags: &[String]) -> Vec<String> {
    let is_version = VERSION.is_match(current);
    let by_date = numbers(current).first().is_some_and(|n| *n >= 1000);
    let prefixed = |t: &str| t.starts_with('v');
    let of = |end: &str| {
        let fits = |t: &&String| {
            VERSION.is_match(t)
                && *t != current
                && suffix(t) == end
                && (!is_version || prefixed(t) == prefixed(current))
                && (by_date || !is_version || numbers(t).first().is_some_and(|n| *n < 1000))
        };
        tags.iter().filter(fits).cloned().collect::<Vec<_>>()
    };
    // "alpine" has versions like 1.2-alpine; "latest" and its like have plain ones.
    let same = if is_version || !is_moving(current) { of(suffix(current)) } else { of(&format!("-{current}")) };
    let mut versions = if same.is_empty() { of("") } else { same };
    let padded = |t: &str| {
        let mut n = numbers(t);
        n.resize(4, 0);
        n
    };
    versions.sort_by(|a, b| padded(b).cmp(&padded(a)).then(a.len().cmp(&b.len())));
    let mut out = vec![current.to_owned()];
    if current != "latest" && suffix(current).is_empty() && tags.iter().any(|t| t == "latest") {
        out.push("latest".into());
    }
    out.extend(versions);
    out
}

/// The image that is an app itself, and the parts that must have its version.
pub struct Main {
    pub image: String,
    pub tag: String,
    /// Every reference with that version, the app's own first.
    pub refs: Vec<String>,
}

/// Puts another image in the place of one in a compose file: only in `image:` lines, with the rest as it was.
pub fn replace(compose: &str, from: &str, to: &str) -> String {
    let line = Regex::new(&format!(r#"(?m)^(\s+image:\s*["']?){}(["'\s#]|$)"#, regex::escape(from))).expect("an escaped image is a valid pattern");
    line.replace_all(compose, |c: &regex::Captures<'_>| format!("{}{to}{}", &c[1], &c[2])).into_owned()
}

/// The same image with another tag.
pub fn with_tag(image: &str, tag: &str) -> String {
    format!("{}:{tag}", split(image).0)
}

/// The image of the service with the domain, or the only one of a file. Images of the same owner with the
/// same tag are parts of the app (server and worker).
pub fn main_image(content: &str, service: Option<&str>) -> Option<Main> {
    /// Only passes requests on: its version is not the version of the app behind it.
    static PROXY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|/)(nginx|nginx-unprivileged|caddy|traefik|haproxy|envoy|httpd)$").expect("a valid pattern"));
    let file = crate::compose::yaml::parse_any(content).ok()?;
    let services = file.get("services")?.as_object()?;
    let mut refs: Vec<&str> = Vec::new();
    for image in services.values().filter_map(|s| s["image"].as_str()) {
        if !refs.contains(&image) {
            refs.push(image);
        }
    }
    let main = match service {
        Some(name) => services.get(name)?["image"].as_str()?,
        None if refs.len() == 1 => refs[0],
        None => return None,
    };
    if main.contains(['$', '@']) {
        return None;
    }
    let (image, tag) = split(main);
    if refs.len() > 1 && PROXY.is_match(image) {
        return None;
    }
    let owner = |image: &str| image.rsplit_once('/').map_or(image, |(owner, _)| owner).to_owned();
    let parts = refs.iter().filter(|r| **r != main && split(r).1 == tag && owner(split(r).0) == owner(image)).map(|r| (*r).to_owned());
    Some(Main { image: image.into(), tag: tag.into(), refs: std::iter::once(main.to_owned()).chain(parts).collect() })
}

/// What follows a deploy: a scan of its images, and a look for newer ones. A deploy never fails over it.
pub async fn after_deploy(app: &crate::Shared, s: &crate::dashboard::Service) {
    if s.parent_service_id.is_none()
        && let Err(e) = scan::queue(app, &s.id).await
    {
        tracing::warn!("The scan of {}: {e}", s.id);
    }
    // A finding from before is not true any more. The registry may take its time.
    if s.image_check.as_ref().is_some_and(Value::is_object) {
        let (app, id) = (app.clone(), s.id.clone());
        tokio::spawn(async move {
            if let Err(e) = updates::check(&app, &id).await {
                tracing::warn!("The look for newer images of {id}: {e:#}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn other_versions() {
        let file = "services:\n  a:\n    image: x/y:1 # app\n  b:\n    image: 'x/y:1'\n  c:\n    image: x/y:1.2\n  # image: x/y:1\n";
        assert_eq!(
            replace(file, "x/y:1", &with_tag("x/y:1", "2")),
            "services:\n  a:\n    image: x/y:2 # app\n  b:\n    image: 'x/y:2'\n  c:\n    image: x/y:1.2\n  # image: x/y:1\n"
        );
    }

    #[test]
    fn notes() {
        let note = |r: &str, from: Option<&str>, to: Option<&str>| build_note(&json!({ "ref": r, "from": from, "to": to }));
        assert_eq!(note("redis:8-alpine", None, None), "same version, usually security fixes");
        assert_eq!(note("reg.test:5000/app", Some("1.2.0"), Some("1.9.0")), "version 1.2.0 to 1.9.0");
        assert_eq!(note("library/mysql:latest", Some("8.0"), Some("8.4")), "version 8.0 to 8.4, a big step: make a backup first");
        assert_eq!(note("x:edge", Some("0.4.1"), Some("0.5.0")), "version 0.4.1 to 0.5.0, a big step: make a backup first");
        assert_eq!(note("x", Some("2"), Some("2")), "still version 2, usually security fixes");
        assert_eq!(note("x", None, Some("2")), "version 2, can be a big step: make a backup first");
    }
}
