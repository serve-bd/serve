//! The variables a service starts and builds with, every reference filled in.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Context;
use indexmap::IndexSet;
use serde_json::Value;
use sqlx::FromRow;

use crate::{
    App,
    access::host_access,
    dashboard::service_servers,
    databases::branches::{self, Branch},
    mesh::Mesh,
    variables::{
        refs::{self, reference_name},
        secrets,
        vars::{Domain, Source, Vars},
    },
};

/// The most text one service's variables may grow to, so references cannot fill the memory.
const MOST: usize = 1024 * 1024;

#[derive(Debug, Default, Clone)]
pub struct Env {
    pub runtime: Vars,
    pub build: Vars,
    /// Values that must not show in logs.
    pub secrets: Vec<String>,
    /// References that name nothing.
    pub missing: Vec<String>,
    /// Secrets of a secret manager that could not be read: a deploy stops on these.
    pub failed: Vec<String>,
    /// Variables of single replicas, by number from 1; they win over `runtime`.
    pub replicas: BTreeMap<usize, Vars>,
    /// Keys whose values stay as written, replica references too.
    pub literal: HashSet<String>,
}

impl Env {
    /// Starting with an empty password is worse than keeping the old version.
    pub fn stop_on_failed(&self) -> anyhow::Result<()> {
        let what = match self.failed.len() {
            0 => return Ok(()),
            1 => "a secret".to_owned(),
            n => format!("{n} secrets"),
        };
        anyhow::bail!("Could not read {what} from a secret manager:\n{}", self.failed.iter().map(|f| format!("  {f}")).collect::<Vec<_>>().join("\n"))
    }

    /// A variable that has a value, when it runs or when it is built.
    pub fn has(&self, key: &str) -> bool {
        self.runtime.get(key).or_else(|| self.build.get(key)).is_some_and(|v| !v.is_empty())
    }
}

#[derive(FromRow)]
struct Service {
    id: String,
    name: String,
    slug: String,
    hostname: Option<String>,
    r#type: String,
    server_id: String,
    parent_service_id: Option<String>,
    distribution: Option<Value>,
    runtime: Value,
    database: Option<Value>,
    compose: Option<Value>,
    replica_vars: Option<Value>,
}

impl Service {
    fn servers(&self) -> Vec<String> {
        service_servers(&self.server_id, self.distribution.as_ref().filter(|_| self.r#type == "app"))
    }

    fn values(&self) -> Source<'_> {
        Source {
            name: &self.name,
            slug: &self.slug,
            hostname: self.hostname.as_deref(),
            kind: &self.r#type,
            runtime: &self.runtime,
            database: self.database.as_ref(),
            compose: self.compose.as_ref(),
        }
    }
}

#[derive(FromRow)]
struct Row {
    id: String,
    service_id: String,
    key: String,
    value: String,
    build_time: bool,
    runtime: bool,
    literal: bool,
    borrows: Vec<String>,
}

/// What `${{name.KEY}}` reads for one name.
#[derive(Default, Clone)]
struct Scope {
    values: HashMap<String, String>,
    /// The rows of a service's own variables: a reference reads one only when its holder was bound to it.
    rows: HashMap<String, String>,
    /// Why some keys have no value here.
    refused: HashMap<String, &'static str>,
}

struct Own {
    value: String,
    build: bool,
    runtime: bool,
    literal: bool,
    allowed: HashSet<String>,
}

const NOT_BOUND: &str = "another service's own variable is filled in only for the variable it was saved for, by someone allowed to view secrets: save this value again";
const MADE_OF_REFERENCES: &str = "its value is made of references: reference what it refers to instead";
const ELSEWHERE: &str = "runs on another server: put both servers in the same private network, or use its public domain or port";

struct Expander<'a> {
    own: &'a HashMap<String, Own>,
    given: &'a Vars,
    shared: &'a HashMap<String, String>,
    scopes: &'a HashMap<String, Scope>,
    missing: IndexSet<String>,
    done: HashMap<(String, String), String>,
    left: usize,
}

impl Expander<'_> {
    fn expand(&mut self, value: &str, depth: u8, allowed: &HashSet<String>) -> String {
        let (mut out, mut last) = (String::new(), 0);
        for found in refs::REPLICA.captures_iter(value) {
            let whole = found.get(0).expect("a match has a whole");
            out += &self.fill(&value[last..whole.start()], depth, allowed);
            match found.get(2) {
                Some(list) => {
                    let items: Vec<String> = refs::pick_list(list.as_str()).iter().map(|v| self.fill(v, depth, allowed)).collect();
                    out += &refs::pick(&items);
                }
                None => out += whole.as_str(),
            }
            last = whole.end();
        }
        out + &self.fill(&value[last..], depth, allowed)
    }

    fn fill(&mut self, value: &str, depth: u8, allowed: &HashSet<String>) -> String {
        let (mut out, mut last) = (String::new(), 0);
        for found in refs::REF.captures_iter(value) {
            let whole = found.get(0).expect("a match has a whole");
            out += &value[last..whole.start()];
            last = whole.end();
            let name = &found[1];
            match name.to_lowercase().as_str() {
                // Filled in for each replica.
                "replica.index" | "replica.number" | "replica.count" => out += whole.as_str(),
                _ => out += &self.value(name, depth, allowed),
            }
        }
        out + &value[last..]
    }

    fn value(&mut self, name: &str, depth: u8, allowed: &HashSet<String>) -> String {
        let none = HashSet::new();
        let (own, scopes) = (self.own, self.scopes);
        let (result, inner) = match name.split_once('.') {
            None => {
                // Names Serve gives win over a variable that takes one.
                let given = self.given.get(name).filter(|_| name.starts_with("SERVE_"));
                match (given, own.get(name)) {
                    (Some(v), _) => (Some(v.as_str()), &none),
                    (None, Some(v)) if v.literal => return v.value.clone(),
                    (None, Some(v)) => (Some(v.value.as_str()), &v.allowed),
                    (None, None) => (self.shared.get(name).or_else(|| self.given.get(name)).map(String::as_str), &none),
                }
            }
            Some((scope, key)) => {
                let scope = scopes.get(&scope.to_lowercase());
                let value = scope.and_then(|s| s.values.get(key));
                let refused = match (scope, value) {
                    (Some(s), Some(_)) => s.rows.get(key).filter(|row| !allowed.contains(*row)).map(|_| NOT_BOUND),
                    (Some(s), None) => s.refused.get(key).copied(),
                    _ => None,
                };
                if let Some(why) = refused {
                    self.missing.insert(format!("{name} ({why})"));
                    return String::new();
                }
                (value.map(String::as_str), &none)
            }
        };
        let Some(result) = result else {
            self.missing.insert(name.into());
            return String::new();
        };
        let mut rights: Vec<&str> = inner.iter().map(String::as_str).collect();
        rights.sort_unstable();
        let key = (rights.join(","), name.to_owned());
        if let Some(known) = self.done.get(&key) {
            return known.clone();
        }
        let value = if depth < 5 { self.expand(result, depth + 1, inner) } else { result.to_owned() };
        let Some(left) = self.left.checked_sub(value.len()) else {
            self.missing.insert(format!("{name} (the variables expand to more than 1 MB)"));
            return String::new();
        };
        self.left = left;
        self.done.insert(key, value.clone());
        value
    }
}

/// Whether a variable with this name holds a secret.
fn is_secret_name(key: &str) -> bool {
    let key = key.to_uppercase();
    ["SECRET", "TOKEN", "PASS", "KEY", "URL", "DSN", "AUTH", "PRIVATE", "CREDENTIAL"].iter().any(|w| key.contains(w))
}

pub async fn resolve(app: &App, service_id: &str) -> anyhow::Result<Env> {
    let db = &app.db;
    let open = |v: &str| app.cipher.decrypt(v).unwrap_or_default();
    let place: Option<(String, String, String, String)> =
        sqlx::query_as("select s.environment_id, s.project_id, p.organization_id, s.server_id from service s join project p on p.id = s.project_id where s.id = $1")
            .bind(service_id)
            .fetch_optional(db)
            .await?;
    let (environment, project, organization, server) = place.context("The service was deleted.")?;
    let domains = format!("select {} from domain d join service s on s.id = d.service_id where s.environment_id = $1", Domain::COLUMNS);
    let (services, rows, shared, server_vars, domains, branches) = tokio::try_join!(
        sqlx::query_as::<_, Service>(
            "select id, name, slug, hostname, type, server_id, parent_service_id, distribution, runtime, database, compose, replica_vars from service where environment_id = $1"
        )
        .bind(&environment)
        .fetch_all(db),
        sqlx::query_as::<_, Row>(
            "select v.id, v.service_id, v.key, v.value, v.build_time, v.runtime, v.literal, v.borrows from env_var v join service s on s.id = v.service_id where s.environment_id = $1"
        )
        .bind(&environment)
        .fetch_all(db),
        sqlx::query_as::<_, (String, String, String)>(
            "select case when environment_id is not null then 'environment' when project_id is not null then 'project' else 'org' end, key, value from shared_var
             where environment_id = $1 or project_id = $2 or organization_id = $3"
        )
        .bind(&environment)
        .bind(&project)
        .bind(&organization)
        .fetch_all(db),
        sqlx::query_as::<_, (String, String)>("select key, value from server_var where server_id = $1 and organization_id = $2").bind(&server).bind(&organization).fetch_all(db),
        sqlx::query_as::<_, Domain>(sqlx::AssertSqlSafe(domains)).bind(&environment).fetch_all(db),
        sqlx::query_as::<_, Branch>(sqlx::AssertSqlSafe(format!("{} where s.environment_id = $1", Branch::SELECT))).bind(&environment).fetch_all(db),
    )?;
    let me = services.iter().find(|s| s.id == service_id).context("The service was deleted.")?;
    let mesh = Mesh::load(db).await.map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let given = |s: &Service| {
        let own: Vec<&Domain> = domains.iter().filter(|d| d.service_id == s.id).collect();
        let mut out = s.values().provided(&own, &app.cipher);
        if let Some(cfg) = &s.database {
            let of: Vec<&Branch> = branches.iter().filter(|b| b.service_id == s.id).collect();
            out.extend(branches::vars(cfg, s.values().private_host(), &of, &app.cipher));
        }
        out
    };
    let mut by_scope: HashMap<&str, HashMap<String, String>> = HashMap::new();
    for (scope, key, value) in &shared {
        by_scope.entry(scope).or_default().insert(key.clone(), open(value));
    }
    let of_server: HashMap<String, String> = server_vars.iter().map(|(k, v)| (k.clone(), open(v))).collect();
    let environment_vars = by_scope.remove("environment").unwrap_or_default();
    let project_vars = by_scope.remove("project").unwrap_or_default();
    let org_vars = by_scope.remove("org").unwrap_or_default();

    // What reaches the machine itself gets no other service's own variables: people who may not see them
    // could read them there.
    let reaches_host = (me.r#type == "app" && host_access::in_runtime(&me.runtime)) || me.compose.as_ref().is_some_and(|c| c["hostAccess"] == true);
    let mut scopes: HashMap<String, Scope> = HashMap::new();
    let mut of_others: HashSet<String> = HashSet::new();
    let mut count: HashMap<String, usize> = HashMap::new();
    for s in &services {
        *count.entry(reference_name(&s.name)).or_default() += 1;
    }
    let slugs: HashSet<String> = services.iter().map(|s| s.slug.to_lowercase()).collect();
    let mine = me.servers();
    for s in &services {
        let mut scope = Scope::default();
        for r in rows.iter().filter(|r| r.service_id == s.id && r.service_id != me.id && !reaches_host) {
            let value = open(&r.value);
            if !r.literal && value.contains("${{") {
                scope.refused.insert(r.key.clone(), MADE_OF_REFERENCES);
                continue;
            }
            if is_secret_name(&r.key) {
                of_others.insert(value.clone());
            }
            scope.rows.insert(r.key.clone(), r.id.clone());
            scope.values.insert(r.key.clone(), value);
        }
        for (key, value) in given(s) {
            scope.rows.remove(&key);
            scope.refused.remove(&key);
            scope.values.insert(key, value);
        }
        if s.id != me.id && !mesh.reaches(&mine, &s.server_id, &s.servers()) {
            let hidden: Vec<String> = scope.values.keys().filter(|k| refs::is_private(k.rsplit('.').next().unwrap_or(k))).cloned().collect();
            for key in hidden {
                scope.values.remove(&key);
                scope.refused.insert(key, ELSEWHERE);
            }
        }
        let name = reference_name(&s.name);
        // Names two services share mean neither of them.
        if count[&name] == 1 {
            let plain = s.name.to_lowercase();
            if !slugs.contains(&plain) {
                scopes.insert(plain, scope.clone());
            }
            if !slugs.contains(&name) && !scopes.contains_key(&name) {
                scopes.insert(name, scope.clone());
            }
        }
        scopes.insert(s.slug.to_lowercase(), scope);
    }

    let mut own: HashMap<String, Own> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for r in rows.iter().filter(|r| r.service_id == me.id) {
        let value = app.cipher.decrypt(&r.value).with_context(|| format!("The variable {} cannot be read: it was saved with another encryption key. Save it again.", r.key))?;
        // A preview runs code of others: it borrows nothing.
        let allowed = if me.parent_service_id.is_some() { HashSet::new() } else { r.borrows.iter().cloned().collect() };
        own.insert(r.key.clone(), Own { value, build: r.build_time, runtime: r.runtime, literal: r.literal, allowed });
        order.push(r.key.clone());
    }
    let of_replicas: BTreeMap<usize, Vec<(String, String)>> = me
        .replica_vars
        .as_ref()
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(n, v)| Some((n.parse().ok()?, v.as_object()?.iter().map(|(k, v)| (k.clone(), open(v.as_str().unwrap_or_default()))).collect())))
        .collect();

    let mut texts: Vec<&str> = own.values().filter(|v| !v.literal).map(|v| v.value.as_str()).collect();
    texts.extend([&environment_vars, &project_vars, &org_vars, &of_server].iter().flat_map(|m| m.values()).map(String::as_str));
    texts.extend(of_replicas.values().flatten().map(|(_, v)| v.as_str()));
    let secrets = secrets::lookup(app, &organization, &project, &environment, &texts).await?;

    let plain = |values: &HashMap<String, String>| Scope { values: values.clone(), ..Scope::default() };
    for (names, values) in [(["shared", "environment"], &environment_vars), (["project", "project"], &project_vars), (["org", "team"], &org_vars)] {
        for name in names {
            scopes.insert(name.into(), plain(values));
        }
    }
    scopes.insert(secrets::SCOPE.into(), plain(&secrets.found));
    // A service may be called "server": its own names stay beside the server's variables.
    let of_named = scopes.entry("server".into()).or_default();
    for (key, value) in &of_server {
        of_named.rows.remove(key);
        of_named.refused.remove(key);
        of_named.values.insert(key.clone(), value.clone());
    }

    let given_me = given(me);
    let mut x = Expander { own: &own, given: &given_me, shared: &environment_vars, scopes: &scopes, missing: IndexSet::new(), done: HashMap::new(), left: MOST };
    let mut out = Env::default();
    if me.r#type == "app"
        && let Some(port) = me.runtime["port"].as_i64().filter(|p| *p != 0)
    {
        out.runtime.insert("PORT".into(), port.to_string());
    }
    for key in &order {
        let v = &own[key];
        let value = if v.literal { v.value.clone() } else { x.expand(&v.value, 0, &v.allowed) };
        if v.literal {
            out.literal.insert(key.clone());
        }
        if v.runtime {
            out.runtime.insert(key.clone(), value.clone());
        }
        if v.build {
            out.build.insert(key.clone(), value);
        }
    }
    // A build is for every replica: it gets the first one's values.
    let copies = if me.r#type == "app" { refs::replica_count(&me.runtime, me.distribution.as_ref()) } else { 1 };
    out.build = refs::replica_env(&out.build, 0, copies, &out.literal);
    out.build.shift_remove("SERVE_REPLICA_INDEX");
    out.build.shift_remove("SERVE_REPLICA_COUNT");
    for (n, values) in &of_replicas {
        let filled: Vars = values.iter().map(|(k, v)| (k.clone(), x.expand(v, 0, &HashSet::new()))).collect();
        if !filled.is_empty() {
            out.replicas.insert(*n, filled);
        }
    }

    // What logs must not show.
    let mut values: Vec<(&str, String)> = Vec::new();
    for (k, v) in out.runtime.iter().chain(&out.build).chain(out.replicas.values().flatten()) {
        values.push((k, v.clone()));
        values.extend(refs::picks(v).into_iter().map(|item| (k.as_str(), item)));
    }
    let mut hide: IndexSet<String> = IndexSet::new();
    hide.extend(values.iter().filter(|(k, v)| v.len() >= 6 && (is_secret_name(k) || v.len() >= 20)).map(|(_, v)| v.clone()));
    let used = |v: &str| v.len() >= 6 && values.iter().any(|(_, x)| x.contains(v));
    let of_scopes = [&environment_vars, &project_vars, &org_vars, &of_server].into_iter().flatten().filter(|(k, _)| is_secret_name(k)).map(|(_, v)| v);
    hide.extend(of_scopes.chain(&of_others).filter(|v| used(v)).cloned());
    hide.extend(secrets.found.values().filter(|v| v.len() >= 4).cloned());
    out.secrets = hide.into_iter().collect();
    out.missing = x.missing.into_iter().filter(|m| !secrets.failed.iter().any(|(r, _)| r == m)).collect();
    out.failed = secrets.failed.into_iter().map(|(name, why)| format!("${{{{{name}}}}}: {why}")).collect();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references() {
        let own = |value: &str, literal: bool, allowed: &[&str]| Own {
            value: value.into(),
            build: false,
            runtime: true,
            literal,
            allowed: allowed.iter().map(|s| (*s).into()).collect(),
        };
        let own: HashMap<String, Own> = HashMap::from([
            ("A".into(), own("a-${{B}}", false, &[])),
            ("B".into(), own("${{raw}}", true, &[])),
            ("LOOP".into(), own("x${{LOOP}}", false, &[])),
            ("BORROWED".into(), own("${{db.OWN}}", false, &["row"])),
            ("SERVE_SERVICE_NAME".into(), own("mine", false, &[])),
        ]);
        let given = Vars::from_iter([("SERVE_SERVICE_NAME".to_owned(), "web".to_owned())]);
        let shared = HashMap::from([("S".to_owned(), "s".to_owned())]);
        let db = Scope {
            values: HashMap::from([("OWN".into(), "secret".into()), ("HOST".into(), "db".into())]),
            rows: HashMap::from([("OWN".into(), "row".into())]),
            refused: HashMap::from([("GONE".into(), ELSEWHERE)]),
        };
        let scopes = HashMap::from([("db".to_owned(), db)]);
        let mut x = Expander { own: &own, given: &given, shared: &shared, scopes: &scopes, missing: IndexSet::new(), done: HashMap::new(), left: MOST };
        let none = HashSet::new();
        let mut get = |v: &str| x.expand(v, 0, &none);
        assert_eq!(get("${{A}} ${{ S }} ${{DB.HOST}} ${{SERVE_SERVICE_NAME}}"), "a-${{raw}} s db web");
        assert_eq!(get("${{LOOP}}"), "xxxxx${{LOOP}}".replace("${{LOOP}}", "x${{LOOP}}"));
        // Another service's own variable, through a value that was bound to it and without.
        assert_eq!((get("${{BORROWED}}"), get("${{db.OWN}}")), ("secret".into(), String::new()));
        assert_eq!(get("${{replica.index}} ${{replica.pick(${{S}}, b\\,)}}"), "${{replica.index}} ${{replica.pick(s,b\\,)}}");
        assert_eq!(get("${{db.GONE}}${{nope}}"), "");
        assert_eq!(x.missing.iter().map(|m| m.split(' ').next().unwrap()).collect::<Vec<_>>(), ["db.OWN", "db.GONE", "nope"]);
        x.left = 3;
        assert_eq!(x.expand("${{S}}${{db.HOST}}", 0, &none), "sdb");
    }
}
