//! Reading the file.

use std::{collections::HashMap, sync::LazyLock};

use indexmap::{IndexMap, IndexSet};
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::FILE;
use crate::{
    common::schema::{STACK, place},
    compose::yaml::{self, Unreadable},
    variables::refs::REF,
};

/// It is settings, not data.
const MOST: usize = 256_000;
/// Problems that are told at once.
const TOLD: usize = 20;

#[derive(Debug, Clone)]
pub struct Stack {
    pub name: String,
    /// What each service is, as it stands in the file.
    pub services: IndexMap<String, Value>,
}

pub type Wrong = Vec<String>;

/// The file's values, before `${VAR}` is filled in.
pub fn read(text: &str) -> Result<Map<String, Value>, Wrong> {
    if text.len() > MOST {
        return Err(vec![format!("{FILE} is larger than {} KB.", MOST / 1000)]);
    }
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    yaml::parse(&text).map_err(|e| {
        let why = match e {
            Unreadable::Invalid => yaml::problem(&text).unwrap_or_else(|| "it cannot be read".into()),
            e => e.to_string(),
        };
        if why.starts_with("it has to be") {
            return vec![format!("{FILE} must hold a map with services:, like services: {{ api: {{ image: nginx }} }}.")];
        }
        vec![format!("{FILE} is not valid YAML: {}", why.lines().next().unwrap_or_default())]
    })
}

/* ${VAR} */

/// `${VAR}`, `${VAR:-default}`, `${VAR-default}`, `${VAR:?message}`, `${VAR?message}`; `$$` is a plain `$`. Never
/// `${{ … }}`, which is a link.
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\$|\$\{([A-Za-z_][A-Za-z0-9_]*)(?:(:?[-?])([^}]*))?\}").expect("the pattern is valid"));

/// The names that the file's values ask for, in order, each once.
pub fn variables(doc: &Map<String, Value>) -> Vec<String> {
    fn walk(v: &Value, out: &mut IndexSet<String>) {
        match v {
            Value::String(s) => out.extend(VARIABLE.captures_iter(s).filter_map(|c| Some(c.get(1)?.as_str().to_owned()))),
            Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            Value::Object(o) => o.values().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = IndexSet::new();
    doc.values().for_each(|v| walk(v, &mut out));
    out.into_iter().collect()
}

fn fill(v: &mut Value, values: &HashMap<String, String>, at: &str, errors: &mut IndexSet<String>) {
    match v {
        Value::String(s) if s.contains('$') => {
            let filled = VARIABLE.replace_all(s, |c: &Captures<'_>| {
                let Some(key) = c.get(1).map(|k| k.as_str()) else { return "$".to_owned() };
                let (op, rest) = (c.get(2).map_or("", |m| m.as_str()), c.get(3).map_or("", |m| m.as_str()));
                let value = values.get(key);
                let missing = if op.starts_with(':') { value.is_none_or(String::is_empty) } else { value.is_none() };
                match (missing, op) {
                    (true, ":-" | "-") => rest.to_owned(),
                    (true, ":?" | "?") if !rest.trim().is_empty() => {
                        errors.insert(format!("{}{}", place(at), rest.trim()));
                        String::new()
                    }
                    (true, ":?" | "?") => {
                        errors.insert(format!("{}{key} is not set.", place(at)));
                        String::new()
                    }
                    _ => value.cloned().unwrap_or_else(|| {
                        errors.insert(format!("{}{key} is not set. Set it in your shell or in a .env file next to {FILE}.", place(at)));
                        String::new()
                    }),
                }
            });
            *s = filled.into_owned();
        }
        Value::Array(a) => a.iter_mut().enumerate().for_each(|(i, v)| fill(v, values, &format!("{at}/{i}"), errors)),
        Value::Object(o) => o.iter_mut().for_each(|(k, v)| fill(v, values, &format!("{at}/{}", k.replace('~', "~0").replace('/', "~1")), errors)),
        _ => {}
    }
}

/* Reading it */

/// A folder's name as the stack's: "My Shop" is "My-Shop". Empty when nothing is left of it.
pub fn stack_name(folder: &str) -> String {
    let dashed = folder.split_whitespace().collect::<Vec<_>>().join("-");
    let plain: String = dashed.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let mut name = plain.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    name.truncate(60);
    name.trim_end_matches('-').to_owned()
}

fn is_name(name: &str) -> bool {
    let fine = |c: char| c.is_ascii_alphanumeric() || c == '-';
    (1..=60).contains(&name.len()) && name.chars().all(fine) && !name.starts_with('-') && !name.ends_with('-')
}

pub fn parse(doc: Map<String, Value>, values: &HashMap<String, String>, folder: &str) -> Result<Stack, Wrong> {
    let mut doc = Value::Object(doc);
    let mut errors = IndexSet::new();
    fill(&mut doc, values, "", &mut errors);
    if !errors.is_empty() {
        return Err(errors.into_iter().take(TOLD).collect());
    }
    STACK.trim(&mut doc);
    for s in doc["services"].as_object_mut().into_iter().flat_map(Map::values_mut) {
        for d in s["domains"].as_array_mut().into_iter().flatten() {
            let host = if d.is_object() { &mut d["host"] } else { d };
            if let Some(name) = host.as_str() {
                *host = name.to_lowercase().into();
            }
        }
        // `s["x"]` makes a key that is not there.
        s.as_object_mut().into_iter().for_each(|o| {
            if o.get("domains").is_some_and(Value::is_null) {
                o.remove("domains");
            }
        });
    }
    let mut wrong = STACK.problems(&doc);
    if wrong.is_empty() {
        wrong = more_problems(&doc);
    }
    if !wrong.is_empty() {
        wrong.truncate(TOLD);
        return Err(wrong);
    }
    let name = doc["name"].as_str().map_or_else(|| stack_name(folder), str::to_owned);
    if name.is_empty() {
        return Err(vec![format!("name: give the stack a name (name: shop) in {FILE}.")]);
    }
    let mut services: IndexMap<String, Value> = doc["services"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect();
    for s in services.values_mut() {
        for v in s.get_mut("env").and_then(Value::as_object_mut).into_iter().flat_map(Map::values_mut) {
            if !v.is_string() {
                *v = v.to_string().into();
            }
        }
    }
    let stack = Stack { name, services };
    let wrong = stack.graph().problems();
    if wrong.is_empty() { Ok(stack) } else { Err(wrong) }
}

const SETTINGS: [&str; 8] = ["deploy", "healthcheck", "tasks", "volumes", "files", "http", "monitor", "resources"];

/// What a schema cannot say.
fn more_problems(doc: &Value) -> Wrong {
    let mut out = Vec::new();
    let services = doc["services"].as_object().cloned().unwrap_or_default();
    if services.is_empty() {
        out.push("services: List at least one service".into());
    }
    for (key, s) in &services {
        let at = format!("services.{key}");
        if !is_name(key) {
            out.push(format!("{at}: Use letters, numbers and dashes (it becomes the service's name)"));
        } else if crate::variables::refs::is_scope(key) {
            out.push(format!("{at}: This name means shared variables in ${{{{ }}}} links. Pick another."));
        }
        let has = |k: &str| s.get(k).is_some_and(|v| !v.is_null());
        let is_folder = upload_folder(s).is_some();
        let sources: Vec<&str> = [("git", has("git")), ("image", has("image")), ("build", is_folder), ("database", has("database")), ("compose", has("compose"))]
            .into_iter()
            .filter(|(_, on)| *on)
            .map(|(n, _)| n)
            .collect();
        match sources.len() {
            1 => {}
            0 => out.push(format!("{at}: Give a source: git, image, build (a folder), database or compose.")),
            _ => out.push(format!("{at}: Pick one source, not {}.", sources.join(" and "))),
        }
        if has("build") && !is_folder && !has("git") {
            out.push(format!("{at}.build: Build settings need git, or a folder in build.context."));
        }
        if has("database") {
            if has("build") || has("port") || s["domains"].as_array().is_some_and(|d| !d.is_empty()) {
                out.push(format!("{at}: A database takes no build, port or domains."));
            }
            if let Some(k) = SETTINGS.iter().find(|k| has(k)) {
                out.push(format!("{at}.{k}: Change a database's settings in the dashboard: the file only names its engine and version."));
            }
        }
        out.extend(crate::deploy::config_file::more_problems(s).into_iter().map(|p| format!("{at}.{p}")));
    }
    out
}

/* What a service is */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Git,
    Image,
    Upload,
    Database,
    Compose,
}

impl Kind {
    pub fn of(spec: &Value) -> Self {
        let has = |k: &str| spec.get(k).is_some_and(|v| !v.is_null());
        if has("database") {
            Self::Database
        } else if has("compose") {
            Self::Compose
        } else if has("image") {
            Self::Image
        } else if has("git") {
            Self::Git
        } else {
            Self::Upload
        }
    }

    /// What Serve calls such a service.
    pub fn service(self) -> &'static str {
        match self {
            Self::Database => "database",
            Self::Compose => "compose",
            _ => "app",
        }
    }
}

/// The folder that the CLI sends for a service.
pub fn upload_folder(spec: &Value) -> Option<&str> {
    let build = spec.get("build")?;
    build.as_str().or_else(|| build["context"].as_str())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Git {
    pub repository: String,
    pub branch: Option<String>,
    /// The name of a login: only that one is tried.
    pub account: Option<String>,
}

fn with_scheme(repo: &str) -> String {
    static WHOLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^((https?|ssh|git)://|[\w.-]+@[\w.-]+:)").expect("the pattern is valid"));
    let repo = repo.trim();
    if WHOLE.is_match(repo) { repo.to_owned() } else { format!("https://{}", repo.trim_start_matches('/')) }
}

/// "github.com/me/api@main", "https://github.com/me/api.git#main", "git@github.com:me/api.git@dev", or the long form.
pub fn git(v: &Value) -> Git {
    let text = |key: &str| v[key].as_str().map(str::to_owned);
    let Some(short) = v.as_str() else { return Git { repository: with_scheme(v["repo"].as_str().unwrap_or_default()), branch: text("branch"), account: text("account") } };
    // An @ after the last slash names the branch; the one in git@host: is a user.
    let slash = short.rfind('/').filter(|i| *i > 0);
    let at = short.rfind('#').filter(|i| *i > 0).or_else(|| short.rfind('@').filter(|i| slash.is_some_and(|s| s < *i)));
    let (repo, branch) = at.map_or((short, None), |i| (&short[..i], Some(short[i + 1..].to_owned()).filter(|b| !b.is_empty())));
    Git { repository: with_scheme(repo), branch, account: None }
}

const ENGINES: [&str; 8] = ["postgres", "mysql", "mariadb", "mongodb", "redis", "valkey", "clickhouse", "influxdb"];

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Database {
    pub engine: String,
    pub version: Option<String>,
    pub username: Option<String>,
    pub database: Option<String>,
    pub password: Option<String>,
}

/// "postgres:17", "redis", or the long form.
pub fn database(v: &Value) -> Result<Database, String> {
    let Some(short) = v.as_str() else { return serde_json::from_value(v.clone()).map_err(|e| e.to_string()) };
    let mut parts = short.split(':');
    let engine = parts.next().unwrap_or_default();
    if !ENGINES.contains(&engine) {
        return Err(format!("Unknown database \"{engine}\". Use one of {}.", ENGINES.join(", ")));
    }
    Ok(Database { engine: engine.into(), version: parts.next().filter(|v| !v.is_empty()).map(str::to_owned), ..Database::default() })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Domain {
    pub host: String,
    pub port: Option<i64>,
    /// Which service of a compose file gets it.
    pub service: Option<String>,
}

pub fn domains(spec: &Value) -> Vec<Domain> {
    let one = |d: &Value| Domain {
        host: d.as_str().or(d["host"].as_str()).unwrap_or_default().to_owned(),
        port: d.get("port").and_then(Value::as_i64),
        service: d.get("service").and_then(Value::as_str).map(str::to_owned),
    };
    spec.get("domains").and_then(Value::as_array).into_iter().flatten().map(one).collect()
}

/// "./a//b/" is "a/b": one way to write each file.
pub fn clean(path: &str) -> String {
    path.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect::<Vec<_>>().join("/")
}

/// The env files of a service, in order.
pub fn env_files(spec: &Value) -> Vec<&str> {
    match spec.get("env_file") {
        Some(Value::String(one)) => vec![one],
        Some(Value::Array(all)) => all.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// Files beside the stack that have to come with it.
pub fn files(stack: &Stack) -> Vec<String> {
    let mut out = IndexSet::new();
    for s in stack.services.values() {
        out.extend(env_files(s).into_iter().map(clean));
        out.extend(s.get("compose").and_then(Value::as_str).map(clean));
    }
    out.into_iter().collect()
}

/// KEY=value lines as Docker Compose reads them: comments, `export`, and quotes ('…' as it is, "…" with \n).
pub fn env_file(text: &str) -> Result<IndexMap<String, String>, String> {
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^(?:export\s+)?([A-Za-z_][A-Za-z0-9_.-]*)\s*=\s*(.*)$").expect("the pattern is valid"));
    static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+#.*$").expect("the pattern is valid"));
    let closes = |v: &str, quote: char| {
        let mut chars = v.chars().skip(1);
        while let Some(c) = chars.next() {
            if quote == '"' && c == '\\' {
                chars.next();
            } else if c == quote {
                return true;
            }
        }
        false
    };
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let (mut out, mut i) = (IndexMap::new(), 0);
    while i < lines.len() {
        let (n, line) = (i + 1, lines[i].trim());
        i += 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(m) = LINE.captures(line) else { return Err(format!("line {n}: use KEY=value")) };
        let mut v = m[2].to_owned();
        if let Some(quote) = v.chars().next().filter(|c| matches!(c, '\'' | '"')) {
            // One in quotes may go on over more lines.
            while !closes(&v, quote) && i < lines.len() {
                v = format!("{v}\n{}", lines[i]);
                i += 1;
            }
            let end = v.rfind(quote).filter(|e| *e > 0).ok_or_else(|| format!("line {n}: the quote is not closed"))?;
            v = v[1..end].to_owned();
            if quote == '"' {
                let mut plain = String::new();
                let mut chars = v.chars();
                while let Some(c) = chars.next() {
                    plain.push(match (c, if c == '\\' { chars.next() } else { None }) {
                        ('\\', Some('n')) => '\n',
                        ('\\', Some('r')) => '\r',
                        ('\\', Some('t')) => '\t',
                        ('\\', Some(c)) => c,
                        (c, _) => c,
                    });
                }
                v = plain;
            }
        } else {
            v = COMMENT.replace(&v, "").trim().to_owned();
        }
        out.insert(m[1].to_owned(), v);
    }
    Ok(out)
}

/* Which waits for which */

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Need {
    pub on: String,
    /// "healthy" or "started".
    pub condition: String,
}

pub struct Graph {
    needs: IndexMap<String, Vec<Need>>,
    /// Names in depends_on that are wrong.
    wrong: Wrong,
}

impl Stack {
    /// A service waits for those in its depends_on, and those that its variables link to.
    pub fn graph(&self) -> Graph {
        let mut wrong = Vec::new();
        let mut keys: HashMap<String, &String> = HashMap::new();
        for k in self.services.keys() {
            if let Some(other) = keys.insert(k.to_lowercase(), k) {
                wrong.push(format!("services.{k}: \"{k}\" and \"{other}\" differ only in case. Links would not know which one is meant."));
            }
        }
        let mut needs = IndexMap::new();
        for (key, s) in &self.services {
            let mut own: IndexMap<String, Need> = IndexMap::new();
            let mut add = |on: &str, condition: &str| {
                own.entry(on.to_owned()).or_insert_with(|| Need { on: on.into(), condition: condition.into() });
            };
            match s.get("depends_on") {
                Some(Value::Array(all)) => all.iter().filter_map(Value::as_str).for_each(|on| add(on, "healthy")),
                Some(Value::Object(all)) => all.iter().for_each(|(on, d)| add(on, d["condition"].as_str().unwrap_or("healthy"))),
                _ => {}
            }
            for on in own.keys() {
                if on == key {
                    wrong.push(format!("services.{key}.depends_on: a service cannot depend on itself."));
                } else if !self.services.contains_key(on) {
                    wrong.push(format!("services.{key}.depends_on: \"{on}\" is not a service in this file."));
                }
            }
            for v in s.get("env").and_then(Value::as_object).into_iter().flat_map(Map::values).filter_map(Value::as_str) {
                for name in crate::variables::refs::names(v).filter_map(|r| r.split_once('.')).map(|(name, _)| name.to_lowercase()) {
                    if let Some(on) = keys.get(&name).filter(|on| **on != key) {
                        own.entry((*on).clone()).or_insert_with(|| Need { on: (*on).clone(), condition: "healthy".into() });
                    }
                }
            }
            needs.insert(key.clone(), own.into_values().collect());
        }
        wrong.truncate(TOLD);
        Graph { needs, wrong }
    }
}

impl Graph {
    pub fn of(&self, key: &str) -> &[Need] {
        self.needs.get(key).map_or(&[], Vec::as_slice)
    }

    /// In waves: each has the services whose needs are all in waves before it.
    pub fn waves(&self) -> Vec<Vec<String>> {
        let mut left: IndexMap<&str, usize> = self.needs.iter().map(|(k, n)| (k.as_str(), n.len())).collect();
        let mut users: HashMap<&str, Vec<&str>> = HashMap::new();
        for (k, needs) in &self.needs {
            needs.iter().for_each(|n| users.entry(&n.on).or_default().push(k));
        }
        let mut out: Vec<Vec<String>> = Vec::new();
        let mut wave: Vec<&str> = left.iter().filter(|(_, n)| **n == 0).map(|(k, _)| *k).collect();
        while !wave.is_empty() {
            let mut next = Vec::new();
            for user in wave.iter().filter_map(|k| users.get(k)).flatten() {
                if let Some(n) = left.get_mut(user) {
                    *n -= 1;
                    if *n == 0 {
                        next.push(*user);
                    }
                }
            }
            out.push(wave.into_iter().map(str::to_owned).collect());
            wave = next;
        }
        out
    }

    /// Names that are no service, and loops.
    pub fn problems(&self) -> Wrong {
        if !self.wrong.is_empty() {
            return self.wrong.clone();
        }
        match self.find_loop() {
            Some(way) => vec![format!("services: the services wait for each other in a loop: {}. Remove one depends_on or link.", way.join(" -> "))],
            None => Vec::new(),
        }
    }

    /// Without a function that calls itself: a long chain must not be too deep.
    fn find_loop(&self) -> Option<Vec<&str>> {
        let mut state: HashMap<&str, bool> = HashMap::new();
        for start in self.needs.keys() {
            if state.contains_key(start.as_str()) {
                continue;
            }
            // The way so far, and the next need of each to look at.
            let mut way: Vec<(&str, usize)> = vec![(start, 0)];
            state.insert(start, true);
            while let Some((key, next)) = way.last_mut() {
                let Some(need) = self.of(key).get(*next) else {
                    state.insert(key, false);
                    way.pop();
                    continue;
                };
                *next += 1;
                match state.get(need.on.as_str()) {
                    Some(true) => {
                        let from = way.iter().position(|(k, _)| *k == need.on).unwrap_or_default();
                        return Some(way[from..].iter().map(|(k, _)| *k).chain([need.on.as_str()]).collect());
                    }
                    Some(false) => {}
                    None => {
                        state.insert(&need.on, true);
                        way.push((&need.on, 0));
                    }
                }
            }
        }
        None
    }
}

/* Applying it again */

/// `${{ db.X }}` in the file means its own db. When that service got another name, since the name was taken, the
/// link is written with it.
pub fn with_names(env: &IndexMap<String, String>, names: &HashMap<String, String>) -> IndexMap<String, String> {
    let one = |v: &String| {
        REF.replace_all(v, |c: &Captures<'_>| {
            let link = c[1].split_once('.').and_then(|(name, key)| Some((names.get(&name.to_lowercase()).filter(|n| *n != name)?, key)));
            link.map_or_else(|| c[0].to_owned(), |(name, key)| format!("${{{{ {name}.{key} }}}}"))
        })
        .into_owned()
    };
    env.iter().map(|(k, v)| (k.clone(), one(v))).collect()
}

#[derive(Debug, Default, PartialEq)]
pub struct Changed {
    pub set: Vec<String>,
    pub kept: Vec<String>,
    pub remove: Vec<String>,
}

/// Which variables of the file to write. One that was changed in the dashboard since the file set it stays, unless
/// forced. One that the file set before and has no more goes, unless it was changed.
pub fn changes(current: &HashMap<String, String>, file: &IndexMap<String, String>, last: &Map<String, Value>, force: bool) -> Changed {
    let mut out = Changed::default();
    let was = |k: &str| last.get(k).and_then(Value::as_str);
    for (k, v) in file {
        match current.get(k) {
            Some(now) if now == v => {}
            Some(now) if !force && was(k).is_some_and(|w| w != now) => out.kept.push(k.clone()),
            _ => out.set.push(k.clone()),
        }
    }
    for k in last.keys().filter(|k| !file.contains_key(*k)) {
        if let Some(now) = current.get(k) {
            if force || was(k) == Some(now) { out.remove.push(k.clone()) } else { out.kept.push(k.clone()) }
        }
    }
    out
}

/// The parts that a serve.json could say too, as such a file.
pub fn settings(spec: &Value) -> Option<String> {
    let mut out = json!({});
    for k in ["deploy", "healthcheck", "resources", "tasks", "volumes", "files", "http", "monitor"] {
        if let Some(v) = spec.get(k) {
            out[k] = v.clone();
        }
    }
    if let Some(build) = spec.get("build").and_then(Value::as_object) {
        let own: Map<String, Value> = build.iter().filter(|(k, _)| !matches!(k.as_str(), "context" | "rootDir")).map(|(k, v)| (k.clone(), v.clone())).collect();
        if !own.is_empty() {
            out["build"] = own.into();
        }
    }
    out.as_object().is_some_and(|o| !o.is_empty()).then(|| out.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str, values: &[(&str, &str)], folder: &str) -> Result<Stack, String> {
        let values = values.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        read(text).and_then(|doc| parse(doc, &values, folder)).map_err(|e| e.join("\n"))
    }

    const SHOP: &str = "
name: shop
services:
  db:
    database: postgres:17
  cache:
    database: redis
  api:
    git: github.com/me/api@main
    build: { rootDir: apps/api, builder: dockerfile }
    port: 3000
    env_file: [./.env.api]
    env:
      DATABASE_URL: ${{ db.DATABASE_URL }}
      SECRET: ${API_SECRET}
      WORKERS: 4
    depends_on: [cache]
    domains: [API.example.com]
  web:
    build: ./web
    env:
      API: http://${{ api.SERVE_PRIVATE_DOMAIN }}
  tools:
    compose: tools/docker-compose.yml
";

    #[test]
    fn a_whole_file() {
        let s = all(SHOP, &[("API_SECRET", "s3cret")], "x").unwrap();
        let kinds: Vec<Kind> = s.services.values().map(Kind::of).collect();
        assert_eq!((s.name.as_str(), kinds), ("shop", vec![Kind::Database, Kind::Database, Kind::Git, Kind::Upload, Kind::Compose]));
        assert_eq!(s.services["api"]["env"], json!({ "DATABASE_URL": "${{ db.DATABASE_URL }}", "SECRET": "s3cret", "WORKERS": "4" }));
        assert_eq!((domains(&s.services["api"])[0].host.as_str(), upload_folder(&s.services["web"]), upload_folder(&s.services["api"])), ("api.example.com", Some("./web"), None));
        assert_eq!(files(&s), [".env.api", "tools/docker-compose.yml"]);
        assert_eq!(settings(&s.services["api"]).unwrap(), r#"{"build":{"builder":"dockerfile"}}"#);
        let g = s.graph();
        assert_eq!(g.of("api").iter().map(|n| n.on.as_str()).collect::<Vec<_>>(), ["cache", "db"]);
        assert_eq!(g.waves(), [vec!["db", "cache", "tools"], vec!["api"], vec!["web"]]);
        let doc = read("# ${NOT}\nservices:\n  a: { image: 'x:${TAG:-1}${A-b}', env: { C: '${{ b.X }}' } }\n").unwrap();
        assert_eq!(variables(&doc), ["TAG", "A"]);
    }

    #[test]
    fn what_is_wrong() {
        let cases: [(&str, &str); 31] = [
            ("services:\n  a: { image: x, domains: [\"not a host\"] }", "services.a.domains[0]: Use a hostname like api.example.com"),
            ("services:\n  a: { image: x, depends_on: [b] }\n  b: { image: x, env: { A: '${{ a.PORT }}' } }", "in a loop: a -> b -> a."),
            ("services:\n  a: { image: x, depends_on: [a] }", "cannot depend on itself"),
            ("services:\n  a: { image: x, depends_on: [nope] }", "\"nope\" is not a service"),
            ("services:\n  a: { image: '${constructor}' }", "services.a.image: constructor is not set. Set it in your shell"),
            ("services:\n  a: { image: '${IMG:?pick an image}' }", "services.a.image: pick an image"),
            ("services:\n  a: { image: '${NO?}' }", "services.a.image: NO is not set."),
            ("services:\n  a: { database: postgres, deploy: { replicas: 2 } }", "services.a.deploy: Change a database's settings in the dashboard"),
            ("services:\n  a: { port: 80 }", "services.a: Give a source"),
            ("services:\n  a: { image: x, git: github.com/a/b }", "Pick one source, not git and image."),
            ("services:\n  a: { build: { builder: dockerfile } }", "services.a.build: Build settings need git"),
            ("services:\n  a: { database: postgres, port: 5432 }", "takes no build, port or domains"),
            ("services:\n  bad_name: { image: x }", "services.bad_name: Use letters"),
            ("services:\n  shared: { image: x }", "means shared variables in ${{ }} links"),
            ("services:\n  a: { image: x, colour: red }", "services.a: unknown setting \"colour\""),
            ("services:\n  a: { build: ../outside }", "services.a.build: Use a path inside the stack's folder, like ./api"),
            ("services:\n  a: { image: x, env_file: /etc/passwd }", "services.a.env_file: Use a path inside the stack's folder"),
            ("services:\n  a: { image: x, env_file: [~/.ssh/id] }", "services.a.env_file[0]: Use a path inside the stack's folder"),
            ("services:\n  Api: { image: x }\n  api: { image: y }", "differ only in case"),
            ("services: {}", "at least one service"),
            ("- a", "must hold a map"),
            ("services: [", "is not valid YAML"),
            (
                "services:\n  a: { image: x, tasks: [{ name: t, schedule: '0 3 * * *', command: x }, { name: t, schedule: '0 4 * * *', command: y }] }",
                "services.a.tasks[1].name: Two tasks are named \"t\"",
            ),
            ("services:\n  a: { image: x, domains: [{ host: a.test, port: 0 }] }", "services.a.domains[0].port: 0 is less than"),
            ("services:\n  a: { git: { branch: x } }", "services.a.git: \"repo\" is a required property"),
            ("services:\n  a: { database: { engine: oracle } }", "services.a.database.engine: \"oracle\" is not one of"),
            ("services:\n  a: { database: { engine: mysql, password: short } }", "services.a.database.password: Use at least 8 characters"),
            ("services:\n  a: { image: x, env: { '1A': b } }", "Use letters, numbers and underscores"),
            ("services:\n  a: { image: x, env: { A: [b] } }", "services.a.env.A: [\"b\"] is not of types"),
            ("name: a_b\nservices:\n  a: { image: x }", "name: Use letters, numbers and dashes"),
            ("services:\n  a: { image: x }", ""),
        ];
        for (text, why) in cases {
            let said = all(text, &[("IMG", "")], "shop").err().unwrap_or_default();
            assert!(said.contains(why) && said.is_empty() == why.is_empty(), "{text}\n{said}");
        }
        assert!(all("services:\n  a: { image: x }", &[], "...").unwrap_err().contains("give the stack a name"));
        assert_eq!(all("\u{feff}services:\r\n  a:\r\n    image: x\r\n", &[], "My  Shop").unwrap().name, "My-Shop");
        let bomb = "a: &a [x, x, x, x, x, x, x, x, x, x]\nb: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a, *a]\nc: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b, *b]\nd: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c, *c]\ne: &e [*d, *d, *d, *d, *d, *d, *d, *d, *d, *d]\nf: [*e, *e, *e, *e, *e, *e, *e, *e, *e, *e]\nservices: {}\n";
        assert!(all(bomb, &[], "x").is_err());
    }

    #[test]
    fn values_and_order() {
        let s = all(
            "services:\n  a:\n    image: x:${TAG:-latest}\n    env: { A: '${A-unset}', B: '$${HOME}', C: '${{ b.X }}', D: 'p$$w', E: 1.5, F: true }\n  b: { image: y }\n",
            &[("A", "")],
            "x",
        )
        .unwrap();
        assert_eq!(s.services["a"]["image"], "x:latest");
        assert_eq!(s.services["a"]["env"], json!({ "A": "", "B": "${HOME}", "C": "${{ b.X }}", "D": "p$w", "E": "1.5", "F": "true" }));
        let s = all("services:\n  db: { database: mysql }\n  a: { image: x, depends_on: { db: { condition: started } }, env: { U: '${{ other.URL }}', S: '${{ shared.X }}', O: '${{ a.PORT }}' } }\n", &[], "x").unwrap();
        assert_eq!(s.graph().of("a"), [Need { on: "db".into(), condition: "started".into() }]);
        let mut long = "services:\n".to_owned();
        for i in 0..4000 {
            long += &if (1..600).contains(&i) { format!("  s{i}: {{ image: x, depends_on: [s{}] }}\n", i - 1) } else { format!("  s{i}: {{ image: x }}\n") };
        }
        assert_eq!(all(&long, &[], "x").unwrap().graph().waves().len(), 600);
    }

    #[test]
    fn short_forms() {
        let g = |v: Value| {
            let g = git(&v);
            (g.repository, g.branch.unwrap_or_default(), g.account.unwrap_or_default())
        };
        let own = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
        assert_eq!(g(json!("github.com/me/api@main")), own("https://github.com/me/api", "main", ""));
        assert_eq!(g(json!("https://gitlab.com/me/api.git#dev")), own("https://gitlab.com/me/api.git", "dev", ""));
        assert_eq!(g(json!("git@github.com:me/api.git")), own("git@github.com:me/api.git", "", ""));
        assert_eq!(g(json!("git@github.com:me/api.git@v2")), own("git@github.com:me/api.git", "v2", ""));
        assert_eq!(g(json!({ "repo": "github.com/me/api", "account": "work" })), own("https://github.com/me/api", "", "work"));
        assert_eq!(database(&json!("postgres:17")).unwrap().version.as_deref(), Some("17"));
        assert!(database(&json!("oracle:23")).unwrap_err().contains("Unknown database \"oracle\""));
    }

    #[test]
    fn env_files_are_read() {
        let r = env_file("# c\nA=1\nexport B = two words # note\nC=\"x\\ny\"\nD='$raw'\nE=\"multi\nline\"\nF=\n").unwrap();
        assert_eq!(json!(r), json!({ "A": "1", "B": "two words", "C": "x\ny", "D": "$raw", "E": "multi\nline", "F": "" }));
        assert!(env_file("not a line").unwrap_err().contains("line 1") && env_file("A=\"open").unwrap_err().contains("not closed"));
    }

    #[test]
    fn applied_again() {
        let map = |v: Value| v.as_object().unwrap().clone();
        let texts = |v: Value| map(v).into_iter().map(|(k, v)| (k, v.as_str().unwrap().to_owned())).collect::<Vec<_>>();
        let current: HashMap<String, String> = texts(json!({ "A": "1", "B": "edited", "C": "3", "D": "mine", "E": "edited too" })).into_iter().collect();
        let (last, file): (_, IndexMap<String, String>) =
            (map(json!({ "A": "1", "B": "2", "C": "3", "E": "5" })), texts(json!({ "A": "1", "B": "two", "F": "6" })).into_iter().collect());
        let names = |c: Changed| (c.set.join(""), c.kept.join(""), c.remove.join(""));
        let own = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
        assert_eq!(names(changes(&current, &file, &last, false)), own("F", "BE", "C"));
        assert_eq!(names(changes(&current, &file, &last, true)), own("BF", "", "CE"));
        let renamed = with_names(&texts(json!({ "A": "x ${{ DB.URL }} ${{ api.Y }} ${{KEY}}" })).into_iter().collect(), &[("db".to_owned(), "db-2".to_owned())].into());
        assert_eq!(renamed["A"], "x ${{ db-2.URL }} ${{ api.Y }} ${{KEY}}");
    }
}
