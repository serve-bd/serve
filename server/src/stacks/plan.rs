//! What applying a file would do to an environment, changing nothing.

use std::collections::HashMap;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{FromRow, PgPool};

use super::{
    FILE,
    file::{self, Database, Domain, Git, Kind, Need, Stack, changes, clean, with_names},
};
use crate::{
    App, compose,
    databases::engines::engine,
    git::access::{self, Listed},
    variables::refs::{self, Named},
};

/// What comes with a file: values for `${VAR}`, the files that it names, and its folder's name.
#[derive(Debug, Default, Deserialize)]
pub struct Input {
    pub text: String,
    #[serde(default)]
    pub values: Option<HashMap<String, String>>,
    #[serde(default)]
    pub files: Option<HashMap<String, String>>,
    #[serde(default)]
    pub folder: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    /// The file's values win over changes made in the dashboard.
    pub force: bool,
    /// Services that are no more in the file go.
    pub remove_orphans: bool,
    /// Services that did not change are deployed too.
    pub redeploy: bool,
    /// From the dashboard: it cannot send folders.
    pub dashboard: bool,
    pub no_deploy: bool,
    pub trigger: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub key: String,
    pub kind: Kind,
    /// "create", "update" or "unchanged".
    pub action: &'static str,
    pub service_id: Option<String>,
    pub name: String,
    /// "image: nginx:1 → nginx:2", "variables: +API_KEY".
    pub changes: Vec<String>,
    /// Changed in the dashboard since the last time, so left as it is.
    pub kept: Vec<String>,
    pub wave: usize,
    pub needs: Vec<Need>,
    /// The folder that the CLI sends.
    pub upload: Option<String>,
    pub git_login: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Orphan {
    pub key: String,
    pub service_id: String,
    pub name: String,
    pub remove: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Needs {
    pub variables: Vec<String>,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    pub stack: Option<String>,
    /// Nothing is missing or wrong.
    pub ready: bool,
    pub needs: Needs,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub services: Vec<Item>,
    pub orphans: Vec<Orphan>,
    pub waves: Vec<Vec<String>>,
}

/// A service of the environment as the plan looks at it.
#[derive(Debug, Clone, FromRow)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub r#type: String,
    pub status: String,
    pub server_id: String,
    pub parent_service_id: Option<String>,
    pub stack_name: Option<String>,
    pub stack_key: Option<String>,
    pub stack_file: Option<Value>,
    pub source: Option<Value>,
    pub runtime: Value,
    pub database: Option<Value>,
    pub compose: Option<Value>,
    pub config_file: Option<Value>,
}

impl Named for Row {
    fn name(&self) -> &str {
        &self.name
    }

    fn slug(&self) -> &str {
        &self.slug
    }
}

impl Row {
    pub const SELECT: &str =
        "select id, name, slug, type, status, server_id, parent_service_id, stack_name, stack_key, stack_file, source, runtime, database, compose, config_file from service";

    pub async fn of_environment(db: &PgPool, id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{} where environment_id = $1 order by created_at, id", Self::SELECT))).bind(id).fetch_all(db).await
    }

    pub async fn of_stack(db: &PgPool, environment_id: &str, name: &str) -> sqlx::Result<Vec<Self>> {
        Ok(Self::of_environment(db, environment_id).await?.into_iter().filter(|s| s.stack_name.as_deref() == Some(name)).collect())
    }

    /// What the file set the last time.
    pub fn last(&self) -> &Value {
        self.stack_file.as_ref().unwrap_or(&Value::Null)
    }

    pub fn last_variables(&self) -> Map<String, Value> {
        self.last()["variables"].as_object().cloned().unwrap_or_default()
    }

    pub fn port(&self) -> Option<i64> {
        self.runtime["port"].as_i64()
    }

    /// Someone changed the port in the dashboard since.
    pub fn keeps_port(&self, force: bool) -> bool {
        !force && self.last()["port"].as_i64().is_some_and(|p| self.port() != Some(p))
    }
}

/// What applying needs of one service.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub key: String,
    pub spec: Value,
    pub kind: Kind,
    pub existing: Option<Row>,
    /// Those of its env files, then its own.
    pub env: IndexMap<String, String>,
    pub git: Option<(Git, Option<String>)>,
    pub database: Option<Database>,
    pub compose: Option<String>,
    pub server_id: Option<String>,
    pub domains: Vec<Domain>,
    /// What a serve.json could say too, as such a file.
    pub settings: Option<String>,
}

pub struct Context<'a> {
    pub app: &'a App,
    pub organization_id: &'a str,
    pub environment_id: &'a str,
    /// The plan says which values differ from the saved ones.
    pub sees_secrets: bool,
    /// An admin who manages domains.
    pub may_http: bool,
}

/// What is kept of values, and compared.
pub fn marks(app: &App, env: &IndexMap<String, String>) -> IndexMap<String, String> {
    env.iter().map(|(k, v)| (k.clone(), app.cipher.sign(v))).collect()
}

/// The same of a service's saved variables.
pub async fn saved_marks(app: &App, service_id: &str) -> sqlx::Result<HashMap<String, String>> {
    let rows: Vec<(String, String)> = sqlx::query_as("select key, value from env_var where service_id = $1").bind(service_id).fetch_all(&app.db).await?;
    Ok(rows.into_iter().map(|(k, v)| (k, app.cipher.sign(&app.cipher.decrypt(&v).unwrap_or_default()))).collect())
}

/// "17" is "17-alpine": the file says a version as people do, and Serve has its own tags.
fn version(kind: &str, wanted: &str) -> Result<String, String> {
    let all = engine(kind).map_or(&[][..], |e| &e.versions);
    let starts = |v: &&String| v.strip_prefix(wanted).is_some_and(|rest| rest.starts_with(['-', '.']));
    let found = all.iter().find(|v| *v == wanted).or_else(|| all.iter().find(starts));
    found.cloned().ok_or_else(|| format!("database: {kind} {wanted} is not offered. Use one of {}.", all.join(", ")))
}

/// The CLI asks first without values: the answer names those, and the files, that it needs.
pub async fn plan(c: &Context<'_>, input: &Input, o: &Options) -> anyhow::Result<(Plan, Vec<Resolved>)> {
    let mut plan = Plan::default();
    let none = HashMap::new();
    let values = input.values.as_ref().unwrap_or(&none);
    let doc = match file::read(&input.text) {
        Ok(doc) => doc,
        Err(errors) => return Ok((Plan { errors, ..plan }, Vec::new())),
    };
    plan.needs.variables = file::variables(&doc).into_iter().filter(|v| !values.contains_key(v)).collect();
    let mut stack = match file::parse(doc, values, input.folder.as_deref().unwrap_or_default()) {
        Ok(stack) => stack,
        Err(errors) => return Ok((Plan { errors, ..plan }, Vec::new())),
    };
    plan.stack = Some(stack.name.clone());
    let files: HashMap<String, &String> = input.files.iter().flatten().map(|(path, text)| (clean(path), text)).collect();
    plan.needs.files = file::files(&stack).into_iter().filter(|f| !files.contains_key(f)).collect();
    if !plan.needs.files.is_empty() {
        return Ok((plan, Vec::new()));
    }
    let text_of = |path: &str| files.get(&clean(path)).map(|t| t.as_str()).unwrap_or_default();

    // Links in env files make services wait too.
    let mut envs: HashMap<String, IndexMap<String, String>> = HashMap::new();
    for (key, spec) in &mut stack.services {
        let mut env = IndexMap::new();
        for path in file::env_files(spec) {
            match file::env_file(text_of(path)) {
                Ok(values) => env.extend(values),
                Err(why) => plan.errors.push(format!("services.{key}: env_file {path}: {why}")),
            }
        }
        let own = spec.get("env").and_then(Value::as_object).into_iter().flatten();
        env.extend(own.map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned())));
        spec["env"] = env.iter().map(|(k, v)| (k.clone(), Value::from(v.as_str()))).collect::<Map<_, _>>().into();
        envs.insert(key.clone(), env);
    }
    let graph = stack.graph();
    let wrong = graph.problems();
    if !wrong.is_empty() {
        plan.errors.extend(wrong);
        return Ok((plan, Vec::new()));
    }
    plan.waves = graph.waves();

    let services = Row::of_environment(&c.app.db, c.environment_id).await?;
    let live: Vec<Row> = services.iter().filter(|s| s.parent_service_id.is_none()).cloned().collect();
    let mine: IndexMap<&str, &Row> =
        live.iter().filter(|s| s.stack_name.as_ref() == Some(&stack.name)).filter_map(|s| Some((s.stack_key.as_deref().filter(|k| !k.is_empty())?, s))).collect();
    let look = Look {
        c,
        o,
        stack: &stack,
        live: &live,
        services: &services,
        servers: crate::dashboard::servers::for_organization(&c.app.db, c.organization_id).await?.into_iter().map(|s| (s.id, s.name)).collect(),
        // Links name keys of the file; a service with another name is linked by that one.
        names: mine.iter().map(|(k, s)| (k.to_lowercase(), s.name.clone())).collect(),
    };
    let mut listed = Listed::default();
    let mut out = Vec::new();
    for (key, spec) in &stack.services {
        let env = envs.remove(key).unwrap_or_default();
        let wave = plan.waves.iter().position(|w| w.contains(key)).unwrap_or(0);
        let compose = spec.get("compose").map(|v| match v.as_str() {
            Some(path) => Ok(text_of(path).to_owned()),
            None => super::export::yaml(v),
        });
        let given = Given { key, spec, env, wave, needs: graph.of(key), compose: compose.transpose()?, existing: mine.get(key.as_str()).copied() };
        out.push(look.at(given, &mut plan, &mut listed).await?);
    }
    for (key, s) in mine.into_iter().filter(|(key, _)| !stack.services.contains_key(*key)) {
        plan.orphans.push(Orphan { key: key.into(), service_id: s.id.clone(), name: s.name.clone(), remove: o.remove_orphans });
        if !o.remove_orphans {
            plan.warnings.push(format!("{key} ({}) is no longer in {FILE}: it stays. Use --remove-orphans to remove it.", s.name));
        }
    }
    plan.ready = plan.errors.is_empty();
    Ok((plan, out))
}

struct Look<'a> {
    c: &'a Context<'a>,
    o: &'a Options,
    stack: &'a Stack,
    /// Without previews.
    live: &'a [Row],
    services: &'a [Row],
    servers: Vec<(String, String)>,
    names: HashMap<String, String>,
}

struct Given<'a> {
    key: &'a str,
    spec: &'a Value,
    env: IndexMap<String, String>,
    wave: usize,
    needs: &'a [Need],
    compose: Option<String>,
    existing: Option<&'a Row>,
}

fn a(kind: &str) -> String {
    format!("{} {kind}", if kind == "app" { "an" } else { "a" })
}

impl Look<'_> {
    async fn at(&self, g: Given<'_>, plan: &mut Plan, listed: &mut Listed) -> anyhow::Result<Resolved> {
        let (key, spec, existing) = (g.key, g.spec, g.existing);
        let kind = Kind::of(spec);
        let mut item = Item {
            key: key.into(),
            kind,
            action: if existing.is_some() { "unchanged" } else { "create" },
            service_id: existing.map(|s| s.id.clone()),
            name: existing.map_or_else(|| key.to_owned(), |s| s.name.clone()),
            changes: Vec::new(),
            kept: Vec::new(),
            wave: g.wave,
            needs: g.needs.to_vec(),
            upload: file::upload_folder(spec).map(str::to_owned),
            git_login: None,
        };
        let mut errors: Vec<String> = Vec::new();
        if item.upload.is_some() && self.o.dashboard {
            errors.push("local folders are uploaded by the CLI. Use serve compose up, or give git or image.".into());
        }
        self.check_links(&g.env, &mut errors);
        if let Some(s) = existing.filter(|s| s.r#type != kind.service()) {
            errors.push(format!(
                "it is {} in Serve and {} in the file. Remove it first (serve compose down), or give it another name.",
                a(if matches!(s.r#type.as_str(), "database" | "compose") { &s.r#type } else { "app" }),
                a(kind.service())
            ));
        }
        let database = self.database(spec, existing, &mut errors);
        let settings = file::settings(spec);
        self.check_http(spec, existing, settings.is_some(), &mut errors);
        if let Some(text) = &g.compose {
            if let Err(why) = compose::yaml::parse(text) {
                errors.push(format!("compose: the compose file is not valid: {}", compose::yaml::problem(text).unwrap_or_else(|| why.to_string())));
            }
            if existing.is_some_and(|s| s.compose.as_ref().and_then(|c| c["content"].as_str()) != Some(text)) {
                item.changes.push("compose file".into());
            }
        }
        let server_id = self.server(spec, existing, &mut errors);
        let git = self.git(spec, existing, &mut item, &mut errors, &mut plan.warnings, listed).await?;
        if let (Some(now), Some(s)) = (spec["image"].as_str(), existing)
            && let Some(was) = s.source.as_ref().filter(|x| x["type"] == "image").and_then(|x| x["image"].as_str()).filter(|was| *was != now)
        {
            item.changes.push(format!("image: {was} → {now}"));
        }
        let domains = file::domains(spec);
        if let Some(s) = existing {
            self.changed(s, spec, settings.as_deref(), &g.env, &mut item).await?;
        }
        self.domains(&domains, kind, existing, &mut item, &mut errors).await?;
        if existing.is_none() {
            if let Some(other) = self.live.iter().find(|s| s.name.to_lowercase() == key.to_lowercase()) {
                plan.warnings.push(format!(
                    "{key}: a service named {} is already in this environment, so the new one gets another name. Links in the file still reach the new one.",
                    other.name
                ));
            }
        } else if !item.changes.is_empty() {
            item.action = "update";
        }
        plan.errors.extend(errors.into_iter().map(|e| format!("services.{key}: {e}")));
        plan.services.push(item);
        Ok(Resolved { key: key.into(), spec: spec.clone(), kind, existing: existing.cloned(), env: g.env, git, database, compose: g.compose, server_id, domains, settings })
    }

    fn check_links(&self, env: &IndexMap<String, String>, errors: &mut Vec<String>) {
        for (k, v) in env {
            for name in refs::names(v).filter_map(|r| r.split_once('.')).map(|(name, _)| name).filter(|n| !n.is_empty()) {
                let own = self.stack.services.keys().any(|k| k.to_lowercase() == name.to_lowercase());
                if !refs::is_scope(name) && !own && refs::referenced(self.live, name).is_none() {
                    errors.push(format!("env.{k} links to \"{name}\", which is not in this file or this environment."));
                }
            }
        }
    }

    fn database(&self, spec: &Value, existing: Option<&Row>, errors: &mut Vec<String>) -> Option<Database> {
        let mut d = match file::database(spec.get("database")?) {
            Ok(d) => d,
            Err(why) => {
                errors.push(why);
                return None;
            }
        };
        if let Some(wanted) = d.version.clone() {
            match version(&d.engine, &wanted) {
                Ok(v) => d.version = Some(v),
                Err(why) => errors.push(why),
            }
        }
        if d.password.as_deref().is_some_and(|p| !p.is_empty() && !crate::actions::services::create::is_password(p)) {
            errors.push("database.password: use 12 to 128 letters, numbers, dots, dashes, underscores or tildes.".into());
        }
        if let Some(cfg) = existing.and_then(|s| s.database.as_ref()).filter(|c| c.is_object()) {
            let (kind, now) = (cfg["engine"].as_str().unwrap_or_default(), cfg["version"].as_str().unwrap_or_default());
            if kind != d.engine {
                errors.push(format!("the database is {kind} in Serve and {} in the file. Serve does not change a database's engine.", d.engine));
            } else if let Some(v) = d.version.as_ref().filter(|v| *v != now) {
                errors.push(format!("the database runs version {now} and the file asks for {v}. Change the version in the dashboard (it may need a dump and restore)."));
            }
        }
        Some(d)
    }

    /// HTTP options are set, changed or taken away only by those who may.
    fn check_http(&self, spec: &Value, existing: Option<&Row>, has_settings: bool, errors: &mut Vec<String>) {
        if self.c.may_http {
            return;
        }
        let last = existing.and_then(|s| s.last()["settings"].as_str()).and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or_default();
        let now = spec.get("http").unwrap_or(&Value::Null);
        if *now != last["http"] {
            errors.push("http: only organization admins who manage domains can change HTTP options. Keep the file's http: block as it was, or ask one of them.".into());
        } else if self.o.force && !now.is_null() {
            errors.push("http: --force would put back HTTP options an admin may have changed. Run up without --force, or ask an admin.".into());
        }
        // Settings of the stack take the place of a repository's serve.json, with its HTTP options.
        let file = existing.and_then(|s| s.config_file.as_ref()).filter(|f| f["httpKeys"].as_array().is_some_and(|k| !k.is_empty()));
        if let Some(path) = file.and_then(|f| f["path"].as_str()).filter(|p| has_settings && !p.starts_with(FILE)) {
            errors.push(format!("its {path} sets HTTP options, which these settings would replace. Only admins who manage domains can do that."));
        }
    }

    fn server(&self, spec: &Value, existing: Option<&Row>, errors: &mut Vec<String>) -> Option<String> {
        let own = existing.map(|s| s.server_id.clone());
        let Some(name) = spec["server"].as_str() else { return own };
        let Some((id, _)) = self.servers.iter().find(|(_, n)| n.to_lowercase() == name.to_lowercase()) else {
            errors.push(format!("server: no server is named \"{name}\"."));
            return own;
        };
        if own.as_ref().is_some_and(|o| o != id) {
            errors.push("server: it runs on another server. Move it in the dashboard.".into());
            return own;
        }
        Some(id.clone())
    }

    async fn git(
        &self,
        spec: &Value,
        existing: Option<&Row>,
        item: &mut Item,
        errors: &mut Vec<String>,
        warnings: &mut Vec<String>,
        listed: &mut Listed,
    ) -> anyhow::Result<Option<(Git, Option<String>)>> {
        let Some(v) = spec.get("git") else { return Ok(None) };
        let g = file::git(v);
        let host = url::Url::parse(&g.repository).ok().and_then(|u| u.host_str().map(str::to_owned));
        if host.is_some_and(|h| !h.contains('.') && h != "localhost") {
            errors.push(format!("git: name the host too, like github.com/{}.", g.repository.trim_start_matches("https://")));
        }
        let current = existing.and_then(|s| s.source.as_ref()).filter(|s| s["type"] == "git");
        let (repository, branch) = current.map_or(("", ""), |s| (s["repository"].as_str().unwrap_or_default(), s["branch"].as_str().unwrap_or_default()));
        if current.is_some() && (repository != g.repository || g.branch.as_ref().is_some_and(|b| b != branch)) {
            item.changes.push(format!("git: {repository}@{branch} → {}@{}", g.repository, g.branch.as_deref().unwrap_or(branch)));
        }
        // A repository that it has already keeps its login; for a new one, a login with access is looked for.
        if let Some(s) = current.filter(|_| repository == g.repository && g.account.is_none()) {
            let login = s["credentialId"].as_str().map(str::to_owned);
            return Ok(Some((g, login)));
        }
        match access::find(self.c.app, self.c.organization_id, &g.repository, g.account.as_deref(), listed).await? {
            Err(why) => {
                errors.push(format!("git: {why}"));
                Ok(None)
            }
            Ok(found) => {
                warnings.extend(found.note.map(|n| format!("{}: {n}", item.key)));
                let (id, name) = found.login.unzip();
                item.git_login = name;
                Ok(Some((g, id)))
            }
        }
    }

    /// What differs from what is there: the port, settings and variables.
    async fn changed(&self, s: &Row, spec: &Value, settings: Option<&str>, env: &IndexMap<String, String>, item: &mut Item) -> anyhow::Result<()> {
        if let Some(port) = spec["port"].as_i64().filter(|p| s.port() != Some(*p)) {
            if s.keeps_port(self.o.force) {
                item.kept.push("port".into());
            } else {
                item.changes.push(format!("port: {} → {port}", s.port().map_or("none".into(), |p| p.to_string())));
            }
        }
        // Those that the file has no more stay as they are.
        if settings.is_some() && s.last()["settings"].as_str() != settings {
            item.changes.push("settings".into());
        }
        let last = s.last_variables();
        if !self.c.sees_secrets {
            // Which of them differ would tell whether a guess at a secret is right. So they are all set again.
            if !env.is_empty() || !last.is_empty() {
                item.changes.push("variables: set again (values are compared only for members who may see secrets)".into());
            }
            return Ok(());
        }
        let current = saved_marks(self.c.app, &s.id).await?;
        let v = changes(&current, &marks(self.c.app, &with_names(env, &self.names)), &last, self.o.force);
        if !v.set.is_empty() {
            let each: Vec<String> = v.set.iter().map(|k| format!("{}{k}", if current.contains_key(k) { '~' } else { '+' })).collect();
            item.changes.push(format!("variables: {}", each.join(" ")));
        }
        if !v.remove.is_empty() {
            item.changes.push(format!("variables: {}", v.remove.iter().map(|k| format!("-{k}")).collect::<Vec<_>>().join(" ")));
        }
        item.kept.extend(v.kept.iter().map(|k| format!("variable {k}")));
        Ok(())
    }

    /// A name that another service has is an error before anything changes.
    async fn domains(&self, domains: &[Domain], kind: Kind, existing: Option<&Row>, item: &mut Item, errors: &mut Vec<String>) -> anyhow::Result<()> {
        let hosts: Vec<&String> = domains.iter().map(|d| &d.host).collect();
        let taken: Vec<(String, String)> =
            sqlx::query_as("select hostname, service_id from domain where hostname = any($1) order by created_at, id").bind(&hosts).fetch_all(&self.c.app.db).await?;
        for (host, owner) in taken.iter().filter(|(_, owner)| existing.is_none_or(|s| s.id != *owner)) {
            let owner = self.services.iter().find(|s| s.id == *owner).map_or("a service in another project", |s| &s.name);
            errors.push(format!("domains: {host} is used by {owner}."));
        }
        if kind == Kind::Compose {
            errors.extend(
                domains
                    .iter()
                    .filter(|d| d.service.is_none())
                    .map(|d| format!("domains: say which compose service receives {0}: {{ host: {0}, service: web, port: 80 }}.", d.host)),
            );
        }
        let Some(s) = existing else { return Ok(()) };
        let have: Vec<String> = sqlx::query_scalar("select hostname from domain where service_id = $1").bind(&s.id).fetch_all(&self.c.app.db).await?;
        let added = hosts.iter().filter(|h| !have.contains(h)).map(|h| format!("+{h}"));
        let last = s.last()["domains"].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(str::to_owned));
        let removed = last.filter(|h| have.contains(h) && !hosts.contains(&h)).map(|h| format!("-{h}"));
        let all: Vec<String> = added.chain(removed).collect();
        if !all.is_empty() {
            item.changes.push(format!("domains: {}", all.join(" ")));
        }
        Ok(())
    }
}
