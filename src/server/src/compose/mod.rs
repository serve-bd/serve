//! Docker Compose files that people write for their stacks.

pub mod mounts;
pub mod security;
pub mod yaml;

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

/// The names of the services in a file, in its order; none when it cannot be read.
pub fn service_names(content: &str) -> Vec<String> {
    services(content).into_iter().map(|(name, _)| name).collect()
}

fn services(content: &str) -> Map<String, Value> {
    match yaml::parse_any(content).ok().and_then(|mut doc| doc.remove("services")) {
        Some(Value::Object(services)) => services,
        _ => Map::new(),
    }
}

/// The ports each service says it listens on (`expose`, `ports`), for suggestions.
pub fn service_ports(content: &str) -> Map<String, Value> {
    let port = |v: &Value| {
        let text = match v {
            Value::Object(o) => o.get("target").map(shown).unwrap_or_default(),
            v => shown(v),
        };
        let last = text.rsplit(':').next()?.split('/').next()?.to_owned();
        last.bytes().all(|b| b.is_ascii_digit()).then(|| last.parse::<i64>().ok())?
    };
    services(content)
        .into_iter()
        .map(|(name, service)| {
            let mut ports: Vec<i64> = Vec::new();
            for p in ["expose", "ports"].iter().filter_map(|k| service[*k].as_array()).flatten().filter_map(port) {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
            (name, ports.into())
        })
        .collect()
}

/// A variable a compose file fills in.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Variable {
    pub name: String,
    /// The file still works without it: `${VAR-x}`, `${VAR:-x}`, `${VAR+x}` and `${VAR:+x}`.
    pub has_default: bool,
    /// `${VAR:?message}`: it must not be empty.
    pub required: bool,
    pub message: Option<String>,
}

/// The `${VAR}` names a file fills in, without those in comments and `$${...}`.
pub fn variables(content: &str) -> Vec<Variable> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(:?[-?+][^}]*)?\}").expect("a valid pattern"));
    let text = content.split('\n').map(without_comment).collect::<Vec<_>>().join("\n").replace("$$", "");
    let mut out: Vec<Variable> = Vec::new();
    for found in NAME.captures_iter(&text) {
        let rest = found.get(2).map_or("", |m| m.as_str());
        let kind = rest.strip_prefix(':').unwrap_or(rest);
        let has_default = kind.starts_with(['-', '+']);
        let required = rest.starts_with(":?");
        let message = kind.strip_prefix('?').map(|m| m.trim().to_owned()).filter(|m| !m.is_empty());
        if let Some(known) = out.iter_mut().find(|v| v.name == found[1]) {
            known.has_default |= has_default;
            known.required |= required;
            known.message = known.message.take().or(message);
        } else {
            out.push(Variable { name: found[1].into(), has_default, required, message });
        }
    }
    out
}

/// A line up to its comment: a `#` at its start or after a space, outside quotes.
fn without_comment(line: &str) -> &str {
    let mut quote = None;
    let mut before = ' ';
    for (i, c) in line.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') => quote = Some(c),
            None if c == '#' && before.is_whitespace() => return &line[..i],
            None => {}
        }
        before = c;
    }
    line
}

/// How many volumes, server paths and files the services of a stack use.
pub fn mount_count(content: &str) -> usize {
    let Ok(doc) = yaml::parse_any(content) else { return 0 };
    let Some(Value::Object(services)) = doc.get("services") else { return 0 };
    let of = |service: &Value| {
        let list = |key: &str| service[key].as_array().cloned().unwrap_or_default();
        let volumes = list("volumes").iter().filter(|v| is_plain_volume(v)).count();
        // A file whose content is in the compose file.
        let inline = |name: &str| doc.get("configs").is_some_and(|c| c[name]["content"].is_string());
        let files = list("configs")
            .iter()
            .filter(|c| match c {
                Value::String(name) => inline(name),
                Value::Object(o) => o.keys().all(|k| k == "source" || k == "target") && o.get("source").and_then(Value::as_str).is_some_and(inline),
                _ => false,
            })
            .count();
        volumes + files
    };
    services.values().map(of).sum()
}

/// Whether the storage page can show a mount: no unusual options and no path from a variable.
fn is_plain_volume(volume: &Value) -> bool {
    match volume {
        Value::String(raw) => {
            // The colons between the fields, not the ones inside ${VAR:-default}.
            let mut parts = vec![String::new()];
            for (i, c) in raw.char_indices() {
                if c == ':' && raw[i + 1..].chars().find(|c| matches!(c, '{' | '}')) != Some('}') {
                    parts.push(String::new());
                } else if let Some(last) = parts.last_mut() {
                    last.push(c);
                }
            }
            let modes = parts.get(2).map_or("", String::as_str);
            parts.len() > 1 && !parts[0].contains('$') && modes.split(',').all(|m| matches!(m, "" | "ro" | "rw"))
        }
        Value::Object(o) => {
            let source = o.get("source").and_then(Value::as_str).unwrap_or_default();
            let bind = o.get("bind").filter(|b| !b.is_null());
            let is_file = bind.and_then(Value::as_object).is_some_and(|b| b.len() == 1 && b.get("create_host_path") == Some(&Value::Bool(false)));
            let known = o.keys().all(|k| matches!(k.as_str(), "type" | "source" | "target" | "read_only") || (k == "bind" && is_file));
            let kind = o.get("type").and_then(Value::as_str);
            known && !source.is_empty() && !source.contains('$') && (kind == Some("bind") || (kind == Some("volume") && bind.is_none()))
        }
        _ => false,
    }
}

/// The databases of a stack Serve can back up, by their images: (service, engine, image).
pub fn databases(content: &str) -> Vec<(String, &'static str, String)> {
    let of = |(name, service): (String, Value)| {
        let image = service["image"].as_str().unwrap_or_default().to_owned();
        Some((name, engine_of_image(&image)?, image))
    };
    services(content).into_iter().filter_map(of).collect()
}

/// The engine of a database image, from the last part of its name: postgres, bitnami/postgresql, ...
/// Exact names only: postgres-exporter and friends are not databases.
pub fn engine_of_image(image: &str) -> Option<&'static str> {
    let image = image.to_lowercase();
    let image = image.split('@').next()?;
    let last = image.rsplit('/').next()?;
    let (name, tag) = last.split_once(':').unwrap_or((last, ""));
    Some(match name {
        "postgres" | "postgresql" | "postgis" | "pgvector" | "timescaledb" | "timescaledb-ha" | "supabase-postgres" | "postgresql-repmgr" => "postgres",
        "mariadb" => "mariadb",
        "mysql" | "mysql-server" | "percona-server" => "mysql",
        "mongo" | "mongodb" | "mongodb-community-server" => "mongodb",
        "valkey" => "valkey",
        "redis" | "redis-stack-server" | "redis-stack" => "redis",
        "clickhouse" | "clickhouse-server" => "clickhouse",
        // Version 2 only: 1 and 3 have other backup tools. Without a tag the version is not known.
        "influxdb" if tag == "2" || tag.starts_with("2.") || tag.starts_with("2-") => "influxdb",
        _ => return None,
    })
}

fn shown(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// The parts of `source:target:mode`. A colon inside ${VAR:-default} is none between them.
fn short_parts(mount: &str) -> Vec<&str> {
    let (mut out, mut start, mut depth) = (Vec::new(), 0, 0_u32);
    for (i, c) in mount.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => {
                out.push(&mount[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&mount[start..]);
    out
}

/// The named volumes that services of a file mount.
pub fn named_volumes(content: &str) -> Vec<String> {
    let file = yaml::parse_any(content).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for v in file.get("services").and_then(Value::as_object).into_iter().flatten().filter_map(|(_, s)| s["volumes"].as_array()).flatten() {
        let source = match v {
            Value::String(text) => Some(short_parts(text)).filter(|p| p.len() > 1).map(|p| p[0]),
            v if v["type"] == "volume" => v["source"].as_str(),
            _ => None,
        };
        if let Some(name) = source.filter(|s| !s.is_empty() && !s.starts_with(['/', '.', '~']) && !s.contains('$'))
            && !out.iter().any(|o| o == name)
        {
            out.push(name.to_owned());
        }
    }
    out
}

/// Docker's name for a volume of a stack: the one the file gives it, else with the project in front.
pub fn volume_name(content: &str, project: &str, volume: &str) -> String {
    let file = yaml::parse_any(content).unwrap_or_default();
    let own = file.get("volumes").and_then(|v| v[volume]["name"].as_str()).filter(|n| !n.is_empty());
    own.map_or_else(|| format!("{project}_{volume}"), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_ports() {
        let file = "services:\n  web: { image: x, expose: [80, '81/udp'], ports: ['8080:80', '127.0.0.1:1:82/tcp', { target: 83 }, '9000-9001:9000-9001'] }\n  db: !override { image: y }\n";
        assert_eq!(service_names(file), ["web", "db"]);
        assert_eq!(Value::Object(service_ports(file)), serde_json::json!({ "web": [80, 81, 82, 83], "db": [] }));
        let file = "a: ${A} ${B:-x:y} ${C:?tell me} $${D} $$${E} # ${F}\n#${G}\nx#${H}: '# ${I}' ${A-}";
        let found: Vec<String> =
            variables(file).into_iter().map(|v| format!("{}{}{}{}", v.name, u8::from(v.has_default), u8::from(v.required), v.message.unwrap_or_default())).collect();
        assert_eq!(found, ["A10", "B10", "C01tell me", "E00", "H00", "I00"]);
        let mounts = "services:\n  a:\n    volumes: ['a:/a', '/x', './b:/b:ro', '${X:-/y}:/y', 'c:/c:z', { type: tmpfs, target: /t }, { type: bind, source: /f, target: /f, bind: { create_host_path: false } }]\n    configs: [one, two, { source: one, mode: 4 }]\nconfigs: { one: { content: hi }, two: { file: x } }\n";
        assert_eq!(mount_count(mounts), 4);
        assert_eq!(engine_of_image("ghcr.io:5000/bitnami/PostgreSQL:16@sha256:x"), Some("postgres"));
        assert_eq!((engine_of_image("influxdb:2.7"), engine_of_image("influxdb"), engine_of_image("postgres-exporter")), (Some("influxdb"), None, None));
        assert!(service_names("services: [").is_empty() && service_names("").is_empty());
    }

    #[test]
    fn volumes_of_a_stack() {
        let file = "services:\n  a:\n    volumes:\n      - data:/d\n      - ./x:/x\n      - /only\n      - ${DIR:-/a}:/b\n      - { type: volume, source: long, target: /l }\n      - data:/again\nvolumes:\n  data: { name: own }\n  long:\n";
        assert_eq!(named_volumes(file), ["data", "long"]);
        assert_eq!((volume_name(file, "p", "data").as_str(), volume_name(file, "p", "long").as_str()), ("own", "p_long"));
    }
}
