//! The variables of services.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::FromRow;

use super::{Call, Done, Result, told};
use crate::{
    App,
    access::{host_access::Stack, permissions::Permission, session::Member},
    common::ids::new_id,
    compose,
    dashboard::Service,
    deploy::queue::{self as deploys, New},
    variables::{
        refs::{self, Named},
        vars,
    },
};

fn on() -> bool {
    true
}

/// A variable as the forms send it. `keep`: the value saved under that name, which the browser never got.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub key: String,
    pub value: String,
    #[serde(default = "on")]
    pub build_time: bool,
    #[serde(default = "on")]
    pub runtime: bool,
    #[serde(default)]
    pub literal: bool,
    #[serde(default)]
    pub multiline: bool,
    pub keep: Option<String>,
}

/// The list in an argument, within limits, without lines that have no name.
fn read(call: &Call, i: usize) -> Result<Vec<Input>> {
    let mut all: Vec<Input> = call.arg(i)?;
    let long = |v: &Input| v.key.len() > 200 || v.value.len() > 256 * 1024 || v.keep.as_ref().is_some_and(|k| k.len() > 200);
    if all.len() > 500 || all.iter().any(long) {
        return Err(told("Use at most 500 variables of at most 256 KB each."));
    }
    for v in &mut all {
        v.key = v.key.trim().to_owned();
    }
    all.retain(|v| !v.key.is_empty());
    Ok(all)
}

fn is_name(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn check_names<'a>(keys: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut seen = HashSet::new();
    for key in keys {
        if !is_name(key) {
            return Err(told(format!("\"{key}\" is not a valid variable name.")));
        }
        if !seen.insert(key) {
            return Err(told(format!("{key} is defined twice.")));
        }
    }
    Ok(())
}

/// One to write. `id` keeps the row, and with it what other services' references to it were bound to.
pub struct Row {
    pub id: Option<String>,
    pub key: String,
    pub value: String,
    pub build_time: bool,
    pub runtime: bool,
    pub literal: bool,
    pub multiline: bool,
    /// Rows of other services this value may read.
    pub borrows: Vec<String>,
}

impl Row {
    pub fn plain(key: &str, value: &str, build_time: bool) -> Self {
        Self { id: None, key: key.into(), value: value.into(), build_time, runtime: true, literal: false, multiline: false, borrows: Vec::new() }
    }
}

/// Writes all variables of a service.
pub async fn write(call: &Call, service_id: &str, rows: &[Row]) -> Result<()> {
    check_names(rows.iter().map(|r| r.key.as_str()))?;
    let mut tx = call.db().begin().await?;
    sqlx::query("delete from env_var where service_id = $1").bind(service_id).execute(&mut *tx).await?;
    for r in rows {
        sqlx::query("insert into env_var (id, service_id, key, value, build_time, runtime, literal, multiline, borrows) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)")
            .bind(r.id.clone().unwrap_or_else(new_id))
            .bind(service_id)
            .bind(&r.key)
            .bind(call.app.cipher.encrypt(&r.value))
            .bind(r.build_time)
            .bind(r.runtime)
            .bind(r.literal)
            .bind(r.multiline)
            .bind(&r.borrows)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/* References to other services' own variables */

#[derive(FromRow)]
struct Sibling {
    id: String,
    name: String,
    slug: String,
    hostname: Option<String>,
    #[sqlx(rename = "type")]
    kind: String,
    runtime: Value,
    database: Option<Value>,
    compose: Option<Value>,
    parent_service_id: Option<String>,
}

impl Named for Sibling {
    fn name(&self) -> &str {
        &self.name
    }

    fn slug(&self) -> &str {
        &self.slug
    }
}

impl Sibling {
    /// Whether Serve gives this value itself: that is no secret of the service.
    fn gives(&self, app: &App, key: &str) -> bool {
        let source = vars::Source {
            name: &self.name,
            slug: &self.slug,
            hostname: self.hostname.as_deref(),
            kind: &self.kind,
            runtime: &self.runtime,
            database: self.database.as_ref(),
            compose: self.compose.as_ref(),
        };
        source.provided(&[], &app.cipher).contains_key(key)
    }
}

/// The services of an environment, and their own variables by (service, name).
async fn around(app: &App, environment_id: &str) -> sqlx::Result<(Vec<Sibling>, HashMap<(String, String), String>)> {
    let siblings = sqlx::query_as("select id, name, slug, hostname, type, runtime, database, compose, parent_service_id from service where environment_id = $1")
        .bind(environment_id)
        .fetch_all(&app.db);
    let rows =
        sqlx::query_as("select v.service_id, v.key, v.id from env_var v join service s on s.id = v.service_id where s.environment_id = $1").bind(environment_id).fetch_all(&app.db);
    let (siblings, rows): (Vec<Sibling>, Vec<(String, String, String)>) = tokio::try_join!(siblings, rows)?;
    Ok((siblings, rows.into_iter().map(|(s, k, id)| ((s, k), id)).collect()))
}

/// The references with a dot in values, also inside `replica.pick(…)`.
fn references(value: &str) -> Vec<(String, String)> {
    let split = |r: &str| r.split_once('.').map(|(a, b)| (a.to_owned(), b.to_owned()));
    let mut out: Vec<_> = refs::names(value).filter_map(split).collect();
    for item in refs::picks(value) {
        out.extend(refs::names(&item).filter_map(split));
    }
    out
}

/// The references in values to other services' own variables.
async fn borrowed(app: &App, service: &Service, values: &[String]) -> sqlx::Result<Vec<String>> {
    let wanted: Vec<(String, String)> = values.iter().flat_map(|v| references(v)).collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let (siblings, rows) = around(app, &service.environment_id).await?;
    let mut out: Vec<String> = Vec::new();
    for (name, key) in wanted {
        let lower = name.to_lowercase();
        let called = |s: &&Sibling| s.id != service.id && [s.slug.to_lowercase(), s.name.to_lowercase(), refs::reference_name(&s.name)].contains(&lower);
        let text = format!("{name}.{key}");
        // By any name it answers to, also one two services share: this only asks for more, never for less.
        let theirs = siblings.iter().filter(called).any(|s| rows.contains_key(&(s.id.clone(), key.clone())) && !s.gives(app, &key));
        if theirs && !out.contains(&text) {
            out.push(text);
        }
    }
    Ok(out)
}

/// A new reference to another service's own variable hands its value to this one, where whoever runs it can
/// read it: that needs the right to see secrets. References that were there stay.
async fn may_reference(call: &Call, me: &Member, service: &Service, values: &[String], before: &[String]) -> Result<()> {
    if me.can(Permission::VariablesViewSecrets) {
        return Ok(());
    }
    let had = borrowed(&call.app, service, before).await?;
    let new: Vec<String> = borrowed(&call.app, service, values).await?.into_iter().filter(|r| !had.contains(r)).take(3).map(|r| format!("${{{{{r}}}}}")).collect();
    if new.is_empty() { Ok(()) } else { Err(told(format!("Referencing another service's variables ({}) needs the right to view secrets.", new.join(", ")))) }
}

/// For each value, the rows of other services' own variables it reaches now. Only those are filled in later:
/// a rename or a new variable that reaches others gives nothing.
async fn bindings(app: &App, service: &Service, values: &[&str]) -> sqlx::Result<Vec<Vec<String>>> {
    let (siblings, rows) = around(app, &service.environment_id).await?;
    let of = |value: &&str| {
        let mut ids: Vec<String> = Vec::new();
        for (name, key) in references(value) {
            let target = refs::referenced(&siblings, &name).filter(|s| s.id != service.id && s.parent_service_id.is_none());
            if let Some(id) = target.and_then(|s| rows.get(&(s.id.clone(), key)))
                && !ids.contains(id)
            {
                ids.push(id.clone());
            }
        }
        ids
    };
    Ok(values.iter().map(of).collect())
}

/* Actions */

async fn editor(call: &Call, redeploy: bool) -> Result<Member> {
    let me = call.member_who_can(Permission::VariablesEdit).await?;
    if redeploy {
        me.need(Permission::ServicesDeploy)?;
    }
    Ok(me)
}

async fn deploy_again(call: &Call, me: &Member, service: &Service, wanted: bool) -> Done {
    let id = if wanted && service.status != "idle" {
        Some(deploys::queue(&call.app, &service.id, "redeploy", New { user_id: Some(me.user.id.clone()), ..New::default() }).await?)
    } else {
        None
    };
    Ok(json!({ "deploymentId": id }))
}

fn gone(key: &str) -> super::Failure {
    told(format!("{key} no longer exists. Reload the page."))
}

pub async fn save(call: &Call) -> Done {
    #[derive(FromRow)]
    struct Saved {
        id: String,
        key: String,
        value: String,
        borrows: Vec<String>,
        literal: bool,
    }
    let redeploy = call.arg::<Option<bool>>(2)?.unwrap_or(false);
    let me = editor(call, redeploy).await?;
    let input = read(call, 1)?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let root = me.is_instance_admin && me.is_root;
    // A container with access to the host runs with what these say.
    if crate::access::host_access::in_runtime(&service.runtime) && !root {
        return Err(told("Changing the variables of a service that has host-level access is only available to admins of the Root organization, for its own services."));
    }
    let mut saved: Vec<Saved> = sqlx::query_as("select id, key, value, borrows, literal from env_var where service_id = $1").bind(&service.id).fetch_all(call.db()).await?;
    for s in &mut saved {
        s.value = call.app.cipher.decrypt(&s.value).unwrap_or_default();
    }
    let mut values: Vec<String> = Vec::new();
    for v in &input {
        values.push(match &v.keep {
            Some(key) => saved.iter().find(|s| s.key == *key).ok_or_else(|| gone(key))?.value.clone(),
            None => v.value.clone(),
        });
    }
    let content = service.compose.as_ref().and_then(|c| c["content"].as_str()).unwrap_or_default();
    if service.compose.as_ref().is_some_and(|c| c["hostAccess"] == true) && !root && !compose::security::issues(content).is_empty() {
        let stack = Stack {
            id: service.id.clone(),
            environment_id: service.environment_id.clone(),
            project_id: service.project_id.clone(),
            organization_id: me.org.id.clone(),
            server_id: service.server_id.clone(),
            compose: service.compose.clone(),
        };
        let used = stack.reach(&call.app).await?;
        let mut names: Vec<&str> = used.iter().filter_map(|k| k.strip_prefix("own:")).collect();
        names.sort_unstable();
        let before = |k: &str| saved.iter().find(|s| s.key == k).map(|s| &s.value);
        let after = |k: &str| input.iter().position(|v| v.key == k).map(|i| &values[i]);
        let changed: Vec<&str> = names.into_iter().filter(|k| before(k) != after(k)).take(3).collect();
        if !changed.is_empty() {
            return Err(told(format!("This compose file uses host options, so only admins of the Root organization can change {}.", changed.join(", "))));
        }
    }
    let had: Vec<String> = saved.iter().map(|s| s.value.clone()).collect();
    may_reference(call, &me, &service, &values, &had).await?;
    let sees = me.can(Permission::VariablesViewSecrets);
    let bound = if sees { bindings(&call.app, &service, &values.iter().map(String::as_str).collect::<Vec<_>>()).await? } else { Vec::new() };
    let rows: Vec<Row> = input
        .into_iter()
        .zip(values)
        .enumerate()
        .map(|(i, (v, value))| {
            // The same variable saved again is the same row; a value moved in from another name is not.
            let was = saved.iter().find(|s| s.key == v.key).filter(|_| v.keep.as_ref().is_none_or(|k| *k == v.key));
            // One that did not change keeps what it was bound to, whoever saves it.
            let borrows = match was {
                Some(s) if s.value == value && s.literal == v.literal => s.borrows.clone(),
                _ if sees && !v.literal => bound.get(i).cloned().unwrap_or_default(),
                _ => Vec::new(),
            };
            Row { id: was.map(|s| s.id.clone()), key: v.key, value, build_time: v.build_time, runtime: v.runtime, literal: v.literal, multiline: v.multiline, borrows }
        })
        .collect();
    write(call, &service.id, &rows).await?;
    deploy_again(call, &me, &service, redeploy).await
}

/// New values sealed, kept ones as they were saved.
fn sealed(call: &Call, input: &[Input], saved: &Map<String, Value>) -> Result<Map<String, Value>> {
    check_names(input.iter().map(|v| v.key.as_str()))?;
    let mut next = Map::new();
    for v in input {
        let value = match &v.keep {
            Some(key) => saved.get(key).cloned().ok_or_else(|| gone(key))?,
            None => json!(call.app.cipher.encrypt(&v.value)),
        };
        next.insert(v.key.clone(), value);
    }
    Ok(next)
}

fn opened(app: &App, saved: &Value) -> Vec<String> {
    saved.as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str()).map(|v| app.cipher.decrypt(v).unwrap_or_default()).collect()
}

fn typed(input: &[Input]) -> Vec<String> {
    input.iter().filter(|v| v.keep.is_none()).map(|v| v.value.clone()).collect()
}

/// Variables of one replica, counted from 1, over those of the service. None: it has no others.
pub async fn save_replica(call: &Call) -> Done {
    let redeploy = call.arg::<Option<bool>>(3)?.unwrap_or(false);
    let me = editor(call, redeploy).await?;
    let input = read(call, 2)?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    if service.r#type != "app" {
        return Err(told("Only apps have replicas."));
    }
    let number: f64 = call.arg(1)?;
    if number < 1.0 || number.fract() != 0.0 {
        return Err(told("Unknown replica."));
    }
    let key = format!("{number:.0}");
    let now = service.replica_vars.as_ref().map(|v| v[&key].clone()).unwrap_or_default();
    may_reference(call, &me, &service, &typed(&input), &opened(&call.app, &now)).await?;
    let mut tx = call.db().begin().await?;
    let all: Option<Value> = sqlx::query_scalar("select replica_vars from service where id = $1 for update").bind(&service.id).fetch_one(&mut *tx).await?;
    let mut all = all.and_then(|a| a.as_object().cloned()).unwrap_or_default();
    let next = sealed(call, &input, &all.get(&key).and_then(Value::as_object).cloned().unwrap_or_default())?;
    if next.is_empty() {
        all.shift_remove(&key);
    } else {
        all.insert(key, Value::Object(next));
    }
    sqlx::query("update service set replica_vars = $2 where id = $1").bind(&service.id).bind((!all.is_empty()).then_some(Value::Object(all))).execute(&mut *tx).await?;
    tx.commit().await?;
    deploy_again(call, &me, &service, redeploy).await
}

/// Variables only the previews of pull requests get. Open previews get a change at once.
pub async fn save_preview(call: &Call) -> Done {
    let me = editor(call, false).await?;
    let input = read(call, 1)?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    if service.r#type != "app" || service.parent_service_id.is_some() {
        return Err(told("Only apps with pull request previews have preview variables."));
    }
    may_reference(call, &me, &service, &typed(&input), &opened(&call.app, service.preview_vars.as_ref().unwrap_or(&Value::Null))).await?;
    let mut tx = call.db().begin().await?;
    let before: Option<Value> = sqlx::query_scalar("select preview_vars from service where id = $1 for update").bind(&service.id).fetch_one(&mut *tx).await?;
    let before = before.and_then(|b| b.as_object().cloned()).unwrap_or_default();
    let after = sealed(call, &input, &before)?;
    let value = (!after.is_empty()).then(|| Value::Object(after.clone()));
    sqlx::query("update service set preview_vars = $2 where id = $1").bind(&service.id).bind(value).execute(&mut *tx).await?;
    tx.commit().await?;
    give_previews(&call.app, &service, &before, &after).await?;
    call.log_on(&me, &service, "service.preview-vars", format!("Saved preview variables of {}", service.name)).await;
    Ok(json!({ "deploymentId": null }))
}

/// Puts changed variables into the open previews. One that is gone goes back to the service's own value. The
/// one the preview's database fills stays.
async fn give_previews(app: &App, parent: &Service, before: &Map<String, Value>, after: &Map<String, Value>) -> sqlx::Result<()> {
    let skip = parent.preview_database.as_ref().and_then(|d| d["variable"].as_str());
    let changed: IndexMap<&String, &Value> = after.iter().filter(|(k, v)| Some(k.as_str()) != skip && before.get(*k) != Some(v)).collect();
    let gone: Vec<&String> = before.keys().filter(|k| Some(k.as_str()) != skip && !after.contains_key(*k)).collect();
    for (key, value) in changed {
        let previews: Vec<String> = sqlx::query_scalar("select id from service where parent_service_id = $1").bind(&parent.id).fetch_all(&app.db).await?;
        for preview in previews {
            sqlx::query(
                "insert into env_var (id, service_id, key, value, build_time, runtime) values ($1, $2, $3, $4, true, true)
                 on conflict (service_id, key) do update set value = excluded.value, literal = false, updated_at = now()",
            )
            .bind(new_id())
            .bind(preview)
            .bind(key)
            .bind(value.as_str())
            .execute(&app.db)
            .await?;
        }
    }
    sqlx::query(
        "update env_var p set value = o.value, build_time = o.build_time, runtime = o.runtime, literal = o.literal, multiline = o.multiline, updated_at = now()
         from env_var o, service s where s.id = p.service_id and s.parent_service_id = $1 and o.service_id = $1 and o.key = p.key and p.key = any($2)",
    )
    .bind(&parent.id)
    .bind(&gone)
    .execute(&app.db)
    .await?;
    sqlx::query(
        "delete from env_var p using service s where s.id = p.service_id and s.parent_service_id = $1 and p.key = any($2)
           and not exists (select 1 from env_var o where o.service_id = $1 and o.key = p.key)",
    )
    .bind(&parent.id)
    .bind(&gone)
    .execute(&app.db)
    .await?;
    Ok(())
}
