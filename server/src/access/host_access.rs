//! Services that reach the host, which only admins of the Root organization may change.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::Value;
use sqlx::FromRow;

use crate::{App, compose, dashboard::Service, variables::refs};

/// Host mounts, ports, devices or extra rights in an app's settings.
pub fn in_runtime(runtime: &Value) -> bool {
    let any = |key: &str| runtime[key].as_array().is_some_and(|a| !a.is_empty());
    let outside = |v: &Value| v["kind"] == "bind" || v["external"].as_str().is_some_and(|e| !e.is_empty()) || v["external"] == true;
    let filled = |v: &Value| !(v.is_null() || *v == false || *v == "" || *v == 0);
    runtime["volumes"].as_array().is_some_and(|v| v.iter().any(outside))
        || ["networks", "ports", "capAdd", "securityOpt", "devices"].iter().any(|k| any(k))
        || filled(&runtime["privileged"])
        || filled(&runtime["gpus"])
}

/// A shell in such a service is close to one on the host.
pub fn of_service(runtime: &Value, stack: Option<&Value>) -> bool {
    if in_runtime(runtime) {
        return true;
    }
    let Some(stack) = stack.filter(|c| c["hostAccess"] == true) else { return false };
    // A file from git is checked at deploy, which records what it uses.
    let recorded = stack["hostAccessIssues"].as_array().is_some_and(|a| !a.is_empty());
    recorded || (stack["mode"] == "inline" && !compose::security::issues(stack["content"].as_str().unwrap_or_default()).is_empty())
}

impl Service {
    pub fn has_host_access(&self) -> bool {
        of_service(&self.runtime, self.compose.as_ref())
    }
}

pub type Values = BTreeMap<String, String>;

/// Shared variables by where they are set.
#[derive(Default)]
pub struct SharedValues {
    pub environment: Values,
    pub project: Values,
    pub organization: Values,
    pub server: Values,
}

/// The variables a stack passes into its options, through references at any depth: `own:KEY`,
/// `environment:KEY`, `project:KEY`, `org:KEY` and `server:KEY`.
pub fn reach(content: &str, own: &Values, shared: &SharedValues) -> HashSet<String> {
    let mut reached = HashSet::new();
    let mut todo: Vec<(String, Option<&String>)> = compose::variables(content).into_iter().map(|v| (format!("own:{}", v.name), own.get(&v.name))).collect();
    while let Some((id, value)) = todo.pop() {
        let Some(text) = value.filter(|_| !reached.contains(&id)) else {
            reached.insert(id);
            continue;
        };
        reached.insert(id);
        for name in refs::names(text) {
            let (scope, key, values) = match name.split_once('.') {
                None if own.contains_key(name) => ("own", name, own),
                None => ("environment", name, &shared.environment),
                Some((scope, key)) => match scope.to_lowercase().as_str() {
                    "shared" | "environment" => ("environment", key, &shared.environment),
                    "project" => ("project", key, &shared.project),
                    "org" | "team" => ("org", key, &shared.organization),
                    "server" => ("server", key, &shared.server),
                    _ => continue,
                },
            };
            todo.push((format!("{scope}:{key}"), values.get(key)));
        }
    }
    reached
}

/// Where shared variables are changed.
pub enum Scope<'a> {
    Environment(&'a str),
    Project(&'a str),
    Organization(&'a str),
    /// A server's, of one organization.
    Server(&'a str, &'a str),
}

impl Scope<'_> {
    fn name(&self) -> &'static str {
        match self {
            Self::Environment(_) => "environment",
            Self::Project(_) => "project",
            Self::Organization(_) => "org",
            Self::Server(..) => "server",
        }
    }

    async fn saved(&self, app: &App) -> sqlx::Result<Values> {
        let rows: Vec<(String, String)> = match self {
            Self::Environment(id) => sqlx::query_as("select key, value from shared_var where environment_id = $1").bind(id).fetch_all(&app.db).await?,
            Self::Project(id) => sqlx::query_as("select key, value from shared_var where project_id = $1").bind(id).fetch_all(&app.db).await?,
            Self::Organization(id) => sqlx::query_as("select key, value from shared_var where organization_id = $1").bind(id).fetch_all(&app.db).await?,
            Self::Server(id, org) => {
                sqlx::query_as("select key, value from server_var where server_id = $1 and organization_id = $2").bind(id).bind(org).fetch_all(&app.db).await?
            }
        };
        Ok(rows.into_iter().map(|(k, v)| (k, app.cipher.decrypt(&v).unwrap_or_default())).collect())
    }
}

#[derive(FromRow)]
pub struct Stack {
    pub id: String,
    pub environment_id: String,
    pub project_id: String,
    pub organization_id: String,
    pub server_id: String,
    pub compose: Option<Value>,
}

impl Stack {
    fn content(&self) -> &str {
        self.compose.as_ref().and_then(|c| c["content"].as_str()).unwrap_or_default()
    }

    /// A stack with options that reach the machine. None: it is none, or has none of them.
    pub async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        let row: Option<Self> = sqlx::query_as(
            "select s.id, s.environment_id, s.project_id, p.organization_id, s.server_id, s.compose from service s join project p on p.id = s.project_id where s.id = $1 and s.type = 'compose'",
        )
        .bind(id)
        .fetch_optional(&app.db)
        .await?;
        let runtime: Option<Value> = sqlx::query_scalar("select runtime from service where id = $1").bind(id).fetch_optional(&app.db).await?;
        Ok(row.filter(|s| of_service(&runtime.unwrap_or_default(), s.compose.as_ref())))
    }

    /// What its saved variables pass into its options.
    pub async fn reach(&self, app: &App) -> sqlx::Result<HashSet<String>> {
        let own: Vec<(String, String)> = sqlx::query_as("select key, value from env_var where service_id = $1").bind(&self.id).fetch_all(&app.db).await?;
        let shared: Vec<(String, String, Option<String>, Option<String>)> =
            sqlx::query_as("select key, value, environment_id, project_id from shared_var where environment_id = $1 or project_id = $2 or organization_id = $3")
                .bind(&self.environment_id)
                .bind(&self.project_id)
                .bind(&self.organization_id)
                .fetch_all(&app.db)
                .await?;
        let open = |v: &str| app.cipher.decrypt(v).unwrap_or_default();
        let mut all = SharedValues { server: Scope::Server(&self.server_id, &self.organization_id).saved(app).await?, ..SharedValues::default() };
        for (key, value, environment, project) in shared {
            let of = if environment.is_some() {
                &mut all.environment
            } else if project.is_some() {
                &mut all.project
            } else {
                &mut all.organization
            };
            of.insert(key, open(&value));
        }
        Ok(reach(self.content(), &own.into_iter().map(|(k, v)| (k, open(&v))).collect(), &all))
    }
}

/// The changed shared variables that a stack with host options in the scope passes into them.
pub async fn shared_use(app: &App, scope: &Scope<'_>, after: &Values) -> sqlx::Result<Vec<String>> {
    let before = scope.saved(app).await?;
    let changed: BTreeSet<&String> = before.keys().chain(after.keys()).filter(|k| before.get(*k) != after.get(*k)).collect();
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    let (own, organization) = match scope {
        Scope::Environment(id) => ([Some(*id), None, None, None], None),
        Scope::Project(id) => ([None, Some(*id), None, None], None),
        Scope::Organization(id) => ([None, None, Some(*id), None], None),
        Scope::Server(id, org) => ([None, None, None, Some(*id)], Some(*org)),
    };
    let stacks: Vec<Stack> = sqlx::query_as(
        "select s.id, s.environment_id, s.project_id, p.organization_id, s.server_id, s.compose from service s join project p on p.id = s.project_id
         where s.type = 'compose' and s.compose->'hostAccess' = 'true' and (s.environment_id = $1 or s.project_id = $2 or p.organization_id = $3 or s.server_id = $4)
           and ($5::text is null or p.organization_id = $5)",
    )
    .bind(own[0])
    .bind(own[1])
    .bind(own[2])
    .bind(own[3])
    .bind(organization)
    .fetch_all(&app.db)
    .await?;
    let mut used: BTreeSet<&String> = BTreeSet::new();
    for stack in stacks.iter().filter(|s| !compose::security::issues(s.content()).is_empty()) {
        let reached = stack.reach(app).await?;
        used.extend(changed.iter().copied().filter(|k| reached.contains(&format!("{}:{k}", scope.name()))));
    }
    Ok(used.into_iter().cloned().collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn host_access() {
        assert!(!in_runtime(&json!({ "volumes": [{ "kind": "volume" }], "ports": [], "privileged": false })));
        for r in [
            json!({ "volumes": [{ "kind": "bind" }] }),
            json!({ "ports": [{}] }),
            json!({ "privileged": true }),
            json!({ "gpus": "all" }),
            json!({ "volumes": [{ "external": "x" }] }),
        ] {
            assert!(in_runtime(&r), "{r}");
        }
        let stack = |content: &str, on: bool| json!({ "mode": "inline", "hostAccess": on, "content": content });
        let host = "services: { a: { image: x, privileged: true } }";
        assert!(of_service(&json!({}), Some(&stack(host, true))) && !of_service(&json!({}), Some(&stack(host, false))));
        assert!(!of_service(&json!({}), Some(&stack("services: { a: { image: x } }", true))));
    }

    #[test]
    fn references_are_followed_to_the_end() {
        let values = |list: &[(&str, &str)]| list.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect::<Values>();
        let shared = SharedValues { environment: values(&[("B", "${{ org.C }}")]), organization: values(&[("C", "${{A}}")]), ..SharedValues::default() };
        let got = reach("services: { a: { image: x, volumes: ['${A}:/x'] } }", &values(&[("A", "${{B}}"), ("Z", "1")]), &shared);
        assert_eq!(got, ["own:A", "environment:B", "org:C"].map(str::to_owned).into());
    }
}
