//! References in variable values, `${{KEY}}` and `${{service.KEY}}`.

use std::{collections::HashSet, sync::LazyLock};

use regex::Regex;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::variables::vars::Vars;

pub static REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{\{\s*([A-Za-z0-9_.\-/:+=@]+)\s*\}\}").expect("a valid pattern"));

/// What each reference in a value names: `KEY` or `scope.KEY`.
pub fn names(value: &str) -> impl Iterator<Item = &str> {
    REF.captures_iter(value).filter_map(|c| c.get(1)).map(|m| m.as_str())
}

/// What differs per replica: `${{replica.index}}`, `number`, `count`, and `${{replica.pick(a, b)}}`.
pub static REPLICA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\$\{\{\s*replica\.(?:(index|number|count)|pick\(((?:[^)\\]|\\[\s\S])*)\))\s*\}\}").expect("a valid pattern"));

/// The values in each `${{replica.pick(a, b)}}` of a text, each of which may hold references of its own.
pub fn picks(value: &str) -> Vec<String> {
    REPLICA.captures_iter(value).filter_map(|c| c.get(2)).flat_map(|list| pick_list(list.as_str())).collect()
}

/// The values of a list. A `\\` keeps the character after it as it is.
pub fn pick_list(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    // Each character with whether a \ stood before it.
    let mut current: Vec<(char, bool)> = Vec::new();
    let mut chars = list.chars();
    let mut done = |current: &mut Vec<(char, bool)>| {
        let blank = |(c, kept): &(char, bool)| !kept && c.is_whitespace();
        let start = current.iter().position(|c| !blank(c)).unwrap_or(current.len());
        let end = current.iter().rposition(|c| !blank(c)).map_or(start, |i| i + 1);
        out.push(current[start..end].iter().map(|(c, _)| c).collect());
        current.clear();
    };
    while let Some(c) = chars.next() {
        match c {
            '\\' => current.push((chars.next().unwrap_or('\\'), true)),
            ',' => done(&mut current),
            c => current.push((c, false)),
        }
    }
    done(&mut current);
    out
}

/// `${{replica.pick(...)}}` for these values, with what would end one kept by a `\\`.
pub fn pick(values: &[String]) -> String {
    let safe = |v: &String| {
        let (start, end) = (v.len() - v.trim_start().len(), v.trim_end().len());
        v.char_indices().fold(String::new(), |mut out, (i, c)| {
            if matches!(c, '\\' | ',' | ')') || i < start || i >= end {
                out.push('\\');
            }
            out.push(c);
            out
        })
    };
    format!("${{{{replica.pick({})}}}}", values.iter().map(safe).collect::<Vec<_>>().join(","))
}

/// The replicas of an app in all: 1 to 20 on its own server, and as many on each other one.
pub fn replica_count(runtime: &Value, distribution: Option<&Value>) -> usize {
    let servers = 1 + distribution.and_then(|d| d["extraServerIds"].as_array()).map_or(0, Vec::len);
    replicas_per_server(runtime) * servers
}

pub fn replicas_per_server(runtime: &Value) -> usize {
    runtime["replicas"].as_u64().filter(|n| *n > 0).map_or(1, |n| usize::try_from(n).unwrap_or(20).min(20))
}

/// The variables of one replica, counted from 0.
pub fn replica_env(env: &Vars, index: usize, count: usize, literal: &HashSet<String>) -> Vars {
    let mut out = Vars::from_iter([("SERVE_REPLICA_INDEX".to_owned(), index.to_string()), ("SERVE_REPLICA_COUNT".to_owned(), count.to_string())]);
    for (key, value) in env {
        let filled = REPLICA.replace_all(value, |c: &regex::Captures<'_>| match (c.get(1).map(|m| m.as_str().to_lowercase()).as_deref(), c.get(2)) {
            (Some("index"), _) => index.to_string(),
            (Some("number"), _) => (index + 1).to_string(),
            (Some(_), _) => count.to_string(),
            (None, list) => pick_list(list.map_or("", |l| l.as_str())).into_iter().nth(index).unwrap_or_default(),
        });
        out.insert(key.clone(), if literal.contains(key) { value.clone() } else { filled.into_owned() });
    }
    out
}

/// Variables whose list has fewer values than there are replicas.
pub fn short_picks(env: &Vars, count: usize) -> Vec<&str> {
    env.iter().filter(|(_, v)| REPLICA.captures_iter(v).filter_map(|c| c.get(2)).any(|l| pick_list(l.as_str()).len() < count)).map(|(k, _)| k.as_str()).collect()
}

/// Names that mean shared variables, not a service: they win over services with the same name.
const SCOPES: [&str; 7] = ["shared", "environment", "project", "org", "team", "replica", "secrets"];

/// The name a service has in references: "Postgresql SD" is postgresql-sd.
pub fn reference_name(service: &str) -> String {
    let mut out = String::new();
    for c in service.to_lowercase().nfkd() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let name = out.trim_matches('-');
    if name.is_empty() { "service".into() } else { name.into() }
}

/// Whether a variable holds a private name: it only works on the same server or across a shared private network.
pub fn is_private(key: &str) -> bool {
    const NAMES: [&str; 8] = ["HOST", "PORT", "DATABASE_URL", "REDIS_URL", "MONGO_URL", "POSTGRES_URL", "MYSQL_URL", "SERVE_PRIVATE_DOMAIN"];
    let suffix = key.strip_prefix("SERVE_PRIVATE_DOMAIN_").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
    NAMES.contains(&key) || suffix
}

/// Whether a name means shared variables, or a service would be called what they are.
pub fn is_scope(name: &str) -> bool {
    SCOPES.contains(&name.to_lowercase().as_str())
}

pub trait Named {
    fn name(&self) -> &str;
    fn slug(&self) -> &str;
}

/// The service of `all` a `${{name.KEY}}` means: by slug first, by name only when no other service shares it.
pub fn referenced<'a, T: Named>(all: &'a [T], name: &str) -> Option<&'a T> {
    let name = name.to_lowercase();
    if SCOPES.contains(&name.as_str()) {
        return None;
    }
    if let Some(s) = all.iter().find(|s| s.slug().to_lowercase() == name) {
        return Some(s);
    }
    let mut called = all.iter().filter(|s| s.name().to_lowercase() == name || reference_name(s.name()) == name);
    let (Some(found), None) = (called.next(), called.next()) else { return None };
    // Two services with the same dashed name answer to neither name.
    let dashed = reference_name(found.name());
    (all.iter().filter(|s| reference_name(s.name()) == dashed).count() == 1).then_some(found)
}

/// The services a value ends up using, as (name, KEY), through the service's own variables (`own`) and
/// shared ones (`shared`, by scope): five levels deep, as variables are resolved.
pub fn services_in<'a>(value: &str, own: &impl Fn(&str) -> Option<&'a str>, shared: &impl Fn(&str, &str) -> Option<&'a str>) -> Vec<(String, String)> {
    fn walk<'a>(value: &str, depth: u8, own: &impl Fn(&str) -> Option<&'a str>, shared: &impl Fn(&str, &str) -> Option<&'a str>, out: &mut Vec<(String, String)>) {
        for found in REF.captures_iter(value) {
            let inner = match found[1].split_once('.') {
                None => own(&found[1]),
                Some((scope, key)) if SCOPES.contains(&scope.to_lowercase().as_str()) => shared(&scope.to_lowercase(), key),
                Some((name, key)) => {
                    out.push((name.into(), key.into()));
                    continue;
                }
            };
            if let Some(inner) = inner.filter(|_| depth < 5) {
                walk(inner, depth + 1, own, shared, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(value, 0, own, shared, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct S(&'static str, &'static str);
    impl Named for S {
        fn name(&self) -> &str {
            self.0
        }
        fn slug(&self) -> &str {
            self.1
        }
    }

    #[test]
    fn values_to_pick() {
        assert_eq!(picks(r"x ${{ replica.pick( a , ${{db.HOST}},\, \ ,) }} ${{a}}"), ["a", "${{db.HOST}}", ",  ", ""]);
        assert!(picks("${{replica.index}}").is_empty());
    }

    #[test]
    fn names_as_references_have_them() {
        assert_eq!(reference_name("Postgresql SD"), "postgresql-sd");
        assert_eq!(reference_name("--Ünï (2)--"), "u-ni-2");
        assert_eq!(reference_name("✓"), "service");
    }

    #[test]
    fn a_name_two_services_share_means_neither() {
        let all = [S("Web App", "web-1"), S("web-app", "web-2"), S("db", "db-9"), S("shared", "sh-1")];
        assert_eq!(referenced(&all, "WEB-1").map(|s| s.1), Some("web-1"));
        assert_eq!(referenced(&all, "web-app").map(|s| s.1), None);
        assert_eq!(referenced(&all, "DB").map(|s| s.1), Some("db-9"));
        assert!(referenced(&all, "shared").is_none());
    }

    #[test]
    fn follows_variables_but_not_in_circles() {
        let own = |k: &str| match k {
            "A" => Some("${{B}} ${{ db.HOST }}"),
            "B" => Some("${{A}}"),
            _ => None,
        };
        let shared = |scope: &str, key: &str| (scope == "project" && key == "X").then_some("${{api.PORT}}");
        let found = services_in("${{A}}-${{Project.X}}-${{nope}}", &own, &shared);
        assert_eq!(found.iter().filter(|(n, k)| n == "db" && k == "HOST").count(), 3);
        assert!(found.contains(&("api".into(), "PORT".into())));
    }
}
