//! Moving services to another environment. What would happen is worked out first: new names, references that stop
//! working, and services worth taking along.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::LazyLock,
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::FromRow;

use crate::{
    App,
    actions::told,
    dashboard::Service,
    deploy::container::aliases,
    docker,
    docker::networks,
    proxy,
    variables::refs::reference_name,
    worker::queue::{Job, enqueue},
};

type Result<T> = std::result::Result<T, crate::actions::Failure>;

#[derive(Debug, Clone, FromRow, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Light {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub hostname: Option<String>,
    pub r#type: String,
    pub environment_id: String,
    pub project_id: String,
    pub parent_service_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Var {
    pub key: String,
    pub value: String,
}

/// All a plan is made from.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    /// The chosen services, then the previews that follow them.
    pub moving: Vec<Light>,
    pub children: Vec<Light>,
    /// Every service of the environments they leave.
    pub source_services: Vec<Light>,
    pub target_services: Vec<Light>,
    pub vars: HashMap<String, Vec<Var>>,
    /// What each service offers its own references.
    pub self_keys: HashMap<String, Vec<String>>,
    /// Shared variables, by environment and by project.
    pub env_keys: HashMap<String, Vec<String>>,
    pub target_env_keys: Vec<String>,
    pub project_keys: HashMap<String, Vec<String>>,
    pub target_project_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Moving {
    pub id: String,
    pub name: String,
    pub new_name: String,
    pub r#type: String,
    pub clear_hostname: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Broken {
    service_id: String,
    service_name: String,
    key: String,
    #[serde(rename = "ref")]
    reference: String,
    reason: String,
    /// Moving this one too keeps it working.
    fix_with: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct Suggestion {
    id: String,
    name: String,
    reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub services: Vec<Moving>,
    broken: Vec<Broken>,
    suggestions: Vec<Suggestion>,
    /// Values to write, for services whose references named one that gets another name.
    #[serde(skip)]
    pub rewrites: BTreeMap<String, Vec<Var>>,
}

static REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{\{\s*([A-Za-z0-9_.-]+)\s*\}\}").expect("the pattern is valid"));

/// The service a reference names: by what it is called on the machine, else by its name when only one has it.
fn named<'a>(scope: &str, services: &[&'a Light]) -> Option<&'a Light> {
    if let Some(s) = services.iter().find(|s| s.slug.to_lowercase() == scope) {
        return Some(s);
    }
    let mut found = services.iter().filter(|s| s.name.to_lowercase() == scope || reference_name(&s.name) == scope);
    found.next().filter(|_| found.next().is_none()).copied()
}

pub fn plan(input: &Input) -> Plan {
    let moving: Vec<&Light> = input.moving.iter().chain(&input.children).collect();
    let ids: HashSet<&str> = moving.iter().map(|s| s.id.as_str()).collect();
    let mut names: HashSet<String> = input.target_services.iter().map(|s| reference_name(&s.name)).collect();
    let hosts: HashSet<&str> = input.target_services.iter().flat_map(|s| [Some(s.slug.as_str()), s.hostname.as_deref()]).flatten().filter(|h| !h.is_empty()).collect();
    let mut new_names: HashMap<&str, String> = HashMap::new();
    let mut services = Vec::new();
    for s in &moving {
        let mut name = s.name.clone();
        let mut i = 2;
        while names.contains(&reference_name(&name)) && i < 100 {
            name = format!("{}-{i}", s.name);
            i += 1;
        }
        names.insert(reference_name(&name));
        let host = s.hostname.as_deref().filter(|h| hosts.contains(h));
        let mut notes = Vec::new();
        if name != s.name {
            notes.push(format!("Renamed to {name}: the target environment already has a service called {}.", s.name));
        }
        if let Some(host) = host {
            notes.push(format!("Its private hostname {host} is taken there, so it goes back to {}.", s.slug));
        }
        if s.parent_service_id.as_deref().is_some_and(|p| ids.contains(p)) {
            notes.push("Moves with its parent service.".into());
        }
        services.push(Moving { id: s.id.clone(), name: s.name.clone(), new_name: name.clone(), r#type: s.r#type.clone(), clear_hostname: host.is_some(), notes });
        new_names.insert(&s.id, name);
    }

    let mut broken: Vec<Broken> = Vec::new();
    let mut rewrites = BTreeMap::new();
    let has = |all: Option<&Vec<String>>, key: &str| all.is_some_and(|a| a.iter().any(|k| k == key));
    for holder in &input.source_services {
        let around: Vec<&Light> = input.source_services.iter().filter(|s| s.environment_id == holder.environment_id).collect();
        let there: Vec<&Light> = input.target_services.iter().collect();
        let moves = ids.contains(holder.id.as_str());
        let own = input.vars.get(&holder.id).map_or(&[][..], Vec::as_slice);
        let mut changed = false;
        let mut next = Vec::new();
        for v in own {
            let mut renames: HashMap<&str, String> = HashMap::new();
            for c in REF.captures_iter(&v.value) {
                let reference = c.get(1).map_or("", |m| m.as_str());
                let mut push = |reason: String, fix_with: Option<&Light>| {
                    broken.push(Broken {
                        service_id: holder.id.clone(),
                        service_name: holder.name.clone(),
                        key: v.key.clone(),
                        reference: reference.to_owned(),
                        reason,
                        fix_with: fix_with.filter(|s| s.parent_service_id.is_none()).map(|s| s.id.clone()),
                    });
                };
                let Some((scope, key)) = reference.split_once('.') else {
                    let provided = own.iter().any(|x| x.key == reference) || has(input.self_keys.get(&holder.id), reference);
                    if moves && !provided && has(input.env_keys.get(&holder.environment_id), reference) && !has(Some(&input.target_env_keys), reference) {
                        push(format!("The target environment has no shared variable {reference}."), None);
                    }
                    continue;
                };
                let scope = scope.to_lowercase();
                if ["shared", "environment", "project", "org", "team"].contains(&scope.as_str()) {
                    if moves && matches!(scope.as_str(), "environment" | "shared") && !has(Some(&input.target_env_keys), key) {
                        push(format!("The target environment has no shared variable {key}."), None);
                    }
                    if moves && scope == "project" && holder.project_id != input.target_project_id && !has(input.project_keys.get(&input.target_project_id), key) {
                        push(format!("The target project has no shared variable {key}."), None);
                    }
                    continue;
                }
                let Some(target) = named(&scope, &around).filter(|t| t.id != holder.id) else { continue };
                match (moves, ids.contains(target.id.as_str())) {
                    (true, true) => {
                        let renamed = &new_names[target.id.as_str()];
                        if *renamed != target.name && scope != target.slug.to_lowercase() {
                            renames.insert(reference, format!("{}.{key}", reference_name(renamed)));
                        }
                    }
                    (true, false) => {
                        let reason = named(&scope, &there).map_or_else(
                            || format!("{} stays in the current environment.", target.name),
                            |clash| format!("{} stays behind, and {} in the target environment has the same name, so the reference would point there.", target.name, clash.name),
                        );
                        push(reason, Some(target));
                    }
                    (false, true) => push(format!("{} moves away from {}.", target.name, holder.name), Some(holder)),
                    (false, false) => {}
                }
            }
            if renames.is_empty() {
                next.push(v.clone());
                continue;
            }
            changed = true;
            let value = REF.replace_all(&v.value, |c: &regex::Captures<'_>| renames.get(&c[1]).map_or_else(|| c[0].to_owned(), |to| format!("${{{{{to}}}}}")));
            next.push(Var { key: v.key.clone(), value: value.into_owned() });
        }
        if changed {
            rewrites.insert(holder.id.clone(), next);
        }
    }
    let mut suggestions: Vec<Suggestion> = Vec::new();
    for b in &broken {
        let Some(s) = b.fix_with.as_ref().and_then(|id| input.source_services.iter().find(|s| s.id == *id)) else { continue };
        let reason = if b.service_id == s.id { format!("uses {}", b.reference) } else { format!("{} uses {}", b.service_name, b.reference) };
        // The last reason counts, at the place of the first.
        match suggestions.iter_mut().find(|x| x.id == s.id) {
            Some(x) => x.reason = reason,
            None => suggestions.push(Suggestion { id: s.id.clone(), name: s.name.clone(), reason }),
        }
    }
    Plan { services, broken, suggestions, rewrites }
}

/* With the database */

pub struct Preview {
    pub plan: Plan,
    pub project_id: String,
    pub project_name: String,
    environment_id: String,
    pub environment_name: String,
    blockers: Vec<String>,
    child_ids: Vec<String>,
}

impl Preview {
    /// What the page shows. The values to write stay here: only which services change is told.
    pub fn shown(&self) -> Value {
        let mut out = serde_json::to_value(&self.plan).unwrap_or_default();
        out["target"] = json!({ "projectId": self.project_id, "projectName": self.project_name, "environmentId": self.environment_id, "environmentName": self.environment_name });
        out["blockers"] = json!(self.blockers);
        out["childIds"] = json!(self.child_ids);
        out["rewritten"] = json!(self.plan.rewrites.keys().collect::<Vec<_>>());
        out
    }
}

const LIGHT: &str = "select id, name, slug, hostname, type, environment_id, project_id, parent_service_id from service";

pub async fn preview(app: &App, service_ids: &[String], environment_id: &str, organization_id: &str) -> Result<Preview> {
    let db = &app.db;
    let target: Option<(String, String, String)> =
        sqlx::query_as("select e.name, p.id, p.name from environment e join project p on p.id = e.project_id where e.id = $1 and p.organization_id = $2")
            .bind(environment_id)
            .bind(organization_id)
            .fetch_optional(db)
            .await?;
    let (environment_name, project_id, project_name) = target.ok_or_else(|| told("That environment was not found."))?;
    let ids: HashSet<&String> = service_ids.iter().collect();
    if ids.is_empty() {
        return Err(told("Choose at least one service."));
    }
    let chosen: Vec<Light> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{LIGHT} where id = any($1) and project_id in (select id from project where organization_id = $2) order by created_at")))
            .bind(service_ids)
            .bind(organization_id)
            .fetch_all(db)
            .await?;
    if chosen.len() != ids.len() {
        return Err(told("Some of these services were not found."));
    }
    let environments: Vec<&str> = chosen.iter().map(|s| s.environment_id.as_str()).collect();
    let of = || sqlx::AssertSqlSafe(format!("{LIGHT} where environment_id = any($1) order by created_at"));
    let around: Vec<Light> = sqlx::query_as(of()).bind(&environments).fetch_all(db).await?;
    let there: Vec<Light> = sqlx::query_as(of()).bind(vec![environment_id]).fetch_all(db).await?;
    // Previews, and databases of previews.
    let mut moving: HashSet<&str> = chosen.iter().map(|s| s.id.as_str()).collect();
    let mut children: Vec<Light> = Vec::new();
    loop {
        let more: Vec<&Light> = around.iter().filter(|s| s.parent_service_id.as_deref().is_some_and(|p| moving.contains(p)) && !moving.contains(s.id.as_str())).collect();
        if more.is_empty() {
            break;
        }
        for s in more {
            moving.insert(&s.id);
            children.push(s.clone());
        }
    }
    let mut blockers = Vec::new();
    for s in &chosen {
        if s.parent_service_id.is_some() {
            blockers.push(format!("{} is a preview; it moves with its parent service.", s.name));
        }
        if s.environment_id == environment_id {
            blockers.push(format!("{} is already in {environment_name}.", s.name));
        }
    }
    let busy: Vec<String> = sqlx::query_scalar(
        "select s.name from service s where s.id = any($1) and exists (select 1 from deployment where service_id = s.id and status in ('queued', 'building', 'deploying')) order by s.created_at",
    )
    .bind(moving.iter().copied().collect::<Vec<_>>())
    .fetch_all(db)
    .await?;
    if !busy.is_empty() {
        blockers.push(format!("Wait for the running deployment of {} to finish.", busy.join(", ")));
    }

    let all: Vec<&str> = around.iter().map(|s| s.id.as_str()).collect();
    let mut vars: HashMap<String, Vec<Var>> = HashMap::new();
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("select service_id, key, value from env_var where service_id = any($1) and not literal order by created_at, id").bind(&all).fetch_all(db).await?;
    for (service, key, value) in rows {
        vars.entry(service).or_default().push(Var { key, value: app.cipher.decrypt(&value).unwrap_or_default() });
    }
    let (mut env_keys, mut project_keys): (HashMap<String, Vec<String>>, HashMap<String, Vec<String>>) = Default::default();
    let mut projects: Vec<&str> = around.iter().map(|s| s.project_id.as_str()).collect();
    projects.push(&project_id);
    let shared: Vec<(String, Option<String>, Option<String>)> =
        sqlx::query_as("select key, environment_id, project_id from shared_var where environment_id = any($1) or environment_id = $2 or project_id = any($3)")
            .bind(&environments)
            .bind(environment_id)
            .bind(&projects)
            .fetch_all(db)
            .await?;
    for (key, environment, project) in shared {
        match (environment, project) {
            (Some(e), _) => env_keys.entry(e).or_default().push(key),
            (_, Some(p)) => project_keys.entry(p).or_default().push(key),
            _ => {}
        }
    }
    let mut self_keys = HashMap::new();
    for s in &around {
        if let Some(full) = Service::load(db, &s.id).await? {
            self_keys.insert(s.id.clone(), full.values().provided(&[], &app.cipher).keys().cloned().collect());
        }
    }
    let input = Input {
        moving: chosen.iter().filter(|s| s.parent_service_id.is_none()).cloned().collect(),
        target_env_keys: env_keys.get(environment_id).cloned().unwrap_or_default(),
        target_project_id: project_id.clone(),
        source_services: around,
        target_services: there,
        children,
        vars,
        self_keys,
        env_keys,
        project_keys,
    };
    let child_ids = input.children.iter().map(|s| s.id.clone()).collect();
    Ok(Preview { plan: plan(&input), project_id, project_name, environment_id: environment_id.into(), environment_name, blockers, child_ids })
}

/// Moves the services in one step, then puts their containers into the private network of the new environment.
/// Returns what did not work yet.
pub async fn carry_out(app: &App, p: &Preview) -> Result<Vec<String>> {
    if let Some(why) = p.blockers.first() {
        return Err(told(why));
    }
    let ids: Vec<&str> = p.plan.services.iter().map(|s| s.id.as_str()).collect();
    let before: Map<String, Value> = sqlx::query_as::<_, (String, String)>("select id, environment_id from service where id = any($1)")
        .bind(&ids)
        .fetch_all(&app.db)
        .await?
        .into_iter()
        .map(|(id, e)| (id, e.into()))
        .collect();
    let mut tx = app.db.begin().await?;
    for s in &p.plan.services {
        sqlx::query("update service set project_id = $2, environment_id = $3, name = $4, hostname = case when $5 then null else hostname end where id = $1")
            .bind(&s.id)
            .bind(&p.project_id)
            .bind(&p.environment_id)
            .bind(&s.new_name)
            .bind(s.clear_hostname)
            .execute(&mut *tx)
            .await?;
    }
    for (id, vars) in &p.plan.rewrites {
        for v in vars {
            sqlx::query("update env_var set value = $3 where service_id = $1 and key = $2").bind(id).bind(&v.key).bind(app.cipher.encrypt(&v.value)).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    let mut warnings = Vec::new();
    for id in ids {
        let Some(s) = Service::load(&app.db, id).await? else { continue };
        let old = before.get(id).and_then(Value::as_str).unwrap_or_default();
        if let Err(e) = switch_network(app, &s, old).await {
            warnings.push(format!("{}: {e:#}. It joins the new environment on its next deploy.", s.name));
        }
        let _ = proxy::sync_service(app, id, None).await;
    }
    // Private names reach other servers by environment.
    enqueue(&app.db, Job { kind: "mesh.sync", payload: json!({}), key: Some("mesh"), ..Job::default() }).await?;
    Ok(warnings)
}

async fn switch_network(app: &App, s: &Service, old_environment: &str) -> anyhow::Result<()> {
    let old = networks::name_of(old_environment);
    for server in s.servers() {
        let m = app.machine(&server).await?;
        let all = docker::of_service(&m.docker, &s.id, false).await?;
        if all.is_empty() {
            continue;
        }
        let new = networks::ensure(&m, &s.environment_id).await?;
        for c in all {
            let id = c.id.unwrap_or_default();
            let info = m.docker.inspect_container(&id, None).await?;
            let joined = info.network_settings.and_then(|n| n.networks).unwrap_or_default();
            let Some(now) = joined.get(&old) else { continue };
            if !joined.contains_key(&new) {
                // A stack's containers answer to names of their own; Docker adds the last two by itself.
                let own = info.config.and_then(|c| c.hostname);
                let names = if s.r#type == "compose" {
                    now.aliases.clone().unwrap_or_default().into_iter().filter(|a| !id.starts_with(a.as_str()) && Some(a) != own.as_ref()).collect()
                } else {
                    aliases(&s.slug, s.hostname.as_deref())
                };
                networks::join_as(&m, &id, &new, names).await?;
            }
            networks::leave(&m, &id, &old).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn the_same_plan_as_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/sql-filter.json")).unwrap();
        let c = cases.iter().find(|c| c["kind"] == "move").unwrap();
        let p = plan(&serde_json::from_value(c["input"].clone()).unwrap());
        let mut shown = serde_json::to_value(&p).unwrap();
        shown["rewrites"] = json!(p.rewrites);
        assert_eq!(shown, c["plan"]);
        assert!(p.broken.len() >= 6 && p.rewrites.len() == 1);
    }
}
