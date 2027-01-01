//! An environment as a file that makes its services again somewhere else.

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::{FILE, file::stack_name, plan::Row};
use crate::App;

/// A value as YAML.
pub fn yaml(v: &Value) -> anyhow::Result<String> {
    use saphyr::{Scalar, Yaml, YamlEmitter};
    fn node(v: &Value) -> Yaml<'_> {
        match v {
            Value::Null => Yaml::Value(Scalar::Null),
            Value::Bool(b) => Yaml::Value(Scalar::Boolean(*b)),
            Value::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(n), _) => Yaml::Value(Scalar::Integer(n)),
                (None, f) => Yaml::Value(Scalar::FloatingPoint(f.unwrap_or_default().into())),
            },
            Value::String(s) => Yaml::Value(Scalar::String(s.as_str().into())),
            Value::Array(a) => Yaml::Sequence(a.iter().map(node).collect()),
            Value::Object(o) => Yaml::Mapping(o.iter().map(|(k, v)| (Yaml::Value(Scalar::String(k.as_str().into())), node(v))).collect()),
        }
    }
    let mut out = String::new();
    YamlEmitter::new(&mut out).dump(&node(v)).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    Ok(out.trim_start_matches("---\n").to_owned() + "\n")
}

/// A value of nothing but links reads the same wherever the services keep their names, and is no secret: everyone sees
/// it on the page of variables. Text beside a link is a value like any other.
fn is_only_links(value: &str) -> bool {
    static LINKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\$\{\{[^}]+\}\})+$").expect("the pattern is valid"));
    LINKS.is_match(value.trim()) && !value.to_lowercase().contains("replica.pick(")
}

fn quoted(v: &str) -> String {
    let plain = v.bytes().all(|b| b.is_ascii_alphanumeric() || b"_./:@,+=-".contains(&b));
    if plain { v.to_owned() } else { format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")) }
}

pub struct How<'a> {
    pub stack: Option<&'a str>,
    /// Names or ids.
    pub services: Vec<String>,
    /// With the values of variables; else only their names.
    pub values: bool,
    pub name: &'a str,
    /// Compose files can hold passwords: only for those who manage services.
    pub compose_files: bool,
}

pub async fn export(app: &App, environment_id: &str, how: How<'_>) -> anyhow::Result<Value> {
    let wanted: Vec<String> = how.services.iter().map(|s| s.to_lowercase()).collect();
    let mut services: Vec<Row> = Row::of_environment(&app.db, environment_id).await?;
    services.retain(|s| {
        s.parent_service_id.is_none()
            && how.stack.is_none_or(|n| s.stack_name.as_deref() == Some(n))
            && (wanted.is_empty() || wanted.contains(&s.name.to_lowercase()) || how.services.contains(&s.id))
    });
    services.sort_by_key(|s| (s.r#type != "database", s.name.to_lowercase()));
    let build: Vec<(String, Option<Value>)> = sqlx::query_as("select id, build from service where environment_id = $1").bind(environment_id).fetch_all(&app.db).await?;
    let (mut notes, mut files, mut out) = (Vec::new(), IndexMap::new(), Map::new());
    for s in &services {
        let build = build.iter().find(|(id, _)| *id == s.id).and_then(|(_, b)| b.as_ref()).unwrap_or(&Value::Null);
        let Some(mut entry) = source(s, build, &mut notes, how.compose_files, &mut files) else { continue };
        if s.r#type != "database" {
            details(app, s, &mut entry, how.values, &mut files).await?;
        }
        out.insert(s.name.clone(), entry);
    }
    if !how.values && files.keys().any(|f| f.starts_with(".env.")) {
        notes.push("Variable values were left out: fill in the .env files, or export again with values.".into());
    }
    let name = Some(stack_name(how.name)).filter(|n| !n.is_empty()).unwrap_or_else(|| "stack".into());
    let text = yaml(&json!({ "name": name, "services": out }))?;
    let file = format!("# {FILE}: serve compose up rebuilds these services. Database data is not in it: restore a backup.\n{text}");
    Ok(json!({ "file": file, "files": files, "notes": notes }))
}

/// Its port, names, copies and variables.
async fn details(app: &App, s: &Row, entry: &mut Value, values: bool, files: &mut IndexMap<String, String>) -> anyhow::Result<()> {
    let is_app = s.r#type == "app";
    if let Some(port) = s.port().filter(|p| is_app && *p != 0) {
        entry["port"] = port.into();
    }
    let domains: Vec<(String, Option<i32>, Option<String>)> =
        sqlx::query_as("select hostname, port, compose_service from domain where service_id = $1 and not generated order by created_at, id").bind(&s.id).fetch_all(&app.db).await?;
    if !domains.is_empty() {
        let one = |(host, port, service): &(String, Option<i32>, Option<String>)| {
            let (port, service) = (port.filter(|p| *p != 0), service.as_ref().filter(|s| !s.is_empty()));
            if port.is_none() && service.is_none() {
                return json!(host);
            }
            let mut out = json!({ "host": host });
            if let Some(port) = port {
                out["port"] = port.into();
            }
            if let Some(service) = service {
                out["service"] = json!(service);
            }
            out
        };
        entry["domains"] = domains.iter().map(one).collect();
    }
    if let Some(n) = s.runtime["replicas"].as_i64().filter(|n| is_app && *n > 1) {
        entry["deploy"] = json!({ "replicas": n });
    }
    let vars: Vec<(String, String, bool)> =
        sqlx::query_as("select key, value, literal from env_var where service_id = $1 order by lower(key), key").bind(&s.id).fetch_all(&app.db).await?;
    let (mut env, mut lines) = (Map::new(), Vec::new());
    for (key, sealed, literal) in vars {
        let value = app.cipher.decrypt(&sealed).unwrap_or_default();
        if !literal && is_only_links(&value) {
            env.insert(key, value.into());
        } else {
            lines.push(format!("{key}={}", if values { quoted(&value) } else { String::new() }));
        }
    }
    if !env.is_empty() {
        entry["env"] = env.into();
    }
    if !lines.is_empty() {
        let path = format!(".env.{}", s.name);
        files.insert(path.clone(), format!("{}{}\n", if values { "" } else { "# Fill in the values.\n" }, lines.join("\n")));
        entry["env_file"] = path.into();
    }
    Ok(())
}

/// Where it comes from, as a file says it. None, with a note, when a file cannot.
fn source(s: &Row, b: &Value, notes: &mut Vec<String>, compose_files: bool, files: &mut IndexMap<String, String>) -> Option<Value> {
    let (name, nothing) = (&s.name, Value::Null);
    let text = |v: &Value, key: &str| v[key].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    if let Some(d) = s.database.as_ref().filter(|d| d.is_object()) {
        return Some(json!({ "database": format!("{}:{}", d["engine"].as_str().unwrap_or_default(), d["version"].as_str().unwrap_or_default()) }));
    }
    if s.r#type == "compose" {
        if !compose_files {
            notes.push(format!("{name}: its compose file is shown only to members who manage services. Skipped."));
            return None;
        }
        let Some(content) = s.compose.as_ref().and_then(|c| text(c, "content")) else {
            notes.push(format!("{name}: its compose file comes from a repository, which a stack cannot name yet. Skipped."));
            return None;
        };
        let path = format!("{name}.compose.yml");
        files.insert(path.clone(), content);
        return Some(json!({ "compose": path }));
    }
    let mut build = Map::new();
    if let Some(v) = text(b, "builder").filter(|v| v != "auto") {
        build.insert("builder".into(), v.into());
    }
    if let Some(v) = text(b, "dockerfile").filter(|v| v != "Dockerfile") {
        build.insert("dockerfile".into(), v.into());
    }
    for key in ["installCommand", "buildCommand", "startCommand", "publishDir", "target"] {
        if let Some(v) = text(b, key) {
            build.insert(key.into(), v.into());
        }
    }
    if let Some(root) = text(b, "rootDir").map(|r| r.trim_start_matches('/').to_owned()).filter(|r| !r.is_empty()) {
        build.insert("rootDir".into(), root.into());
    }
    let src = s.source.as_ref().unwrap_or(&nothing);
    match src["type"].as_str() {
        Some("git") => {
            let mut out = json!({ "git": { "repo": src["repository"], "branch": src["branch"] } });
            if !build.is_empty() {
                out["build"] = build.into();
            }
            Some(out)
        }
        Some("image") => {
            if text(src, "registryId").or_else(|| text(src, "registryUsername")).is_some() {
                notes.push(format!("{name}: its image needs a registry login. Add the registry in the other Serve too."));
            }
            Some(json!({ "image": src["image"] }))
        }
        Some("upload") => {
            notes.push(format!("{name}: it is deployed from the CLI. Put its folder at ./{name} next to {FILE}."));
            let mut own = Map::from_iter([("context".to_owned(), json!(format!("./{name}")))]);
            own.extend(build);
            Some(json!({ "build": own }))
        }
        _ => {
            notes.push(format!("{name}: its Dockerfile is pasted in Serve, which a stack cannot hold yet. Skipped."));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_and_read_again() {
        let v = json!({ "name": "shop", "services": { "a": { "image": "x:1", "env": { "A": "yes", "B": "1", "C": "${{ db.URL }}", "D": "a: b #c", "E": "", "F": "multi\nline", "G": "null" }, "port": 80, "domains": ["a.test", { "host": "b.test", "port": 1 }] } } });
        let text = yaml(&v).unwrap();
        assert_eq!(Value::Object(crate::compose::yaml::parse(&text).unwrap()), v, "{text}");
        assert!(is_only_links(" ${{ a.B }}${{C}} ") && !is_only_links("x${{ a.B }}") && !is_only_links("${{ replica.pick(a, b) }}") && !is_only_links(""));
        assert_eq!((quoted("a/b:1"), quoted("a b\"\n")), ("a/b:1".into(), "\"a b\\\"\\n\"".into()));
    }
}
