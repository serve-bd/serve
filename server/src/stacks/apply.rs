//! Makes an environment what the file says.

use std::{
    collections::{HashMap, HashSet},
    pin::Pin,
};

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    FILE,
    file::{Kind, changes, with_names},
    plan::{Options, Plan, Resolved, Row, marks, saved_marks},
};
use crate::{
    actions::{Call, Done, Failure, domains, services, told, variables},
    dashboard::Service,
    deploy::{
        Run,
        config_file::{self, File, How},
    },
    instance::now_iso,
};

type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub key: String,
    pub service_id: String,
    pub name: String,
    pub action: &'static str,
    pub upload: Option<String>,
}

/// The same as a person does it in the dashboard, with all of its checks. `what` goes before a refusal.
async fn must(what: &str, done: Pin<Box<dyn Future<Output = Done> + Send + '_>>) -> Result<Value> {
    match done.await {
        Err(Failure::Told(why)) => Err(told(format!("{what}: {why}"))),
        done => done,
    }
}

async fn row(call: &Call, id: &str) -> Result<Row> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!("{} where id = $1", Row::SELECT))).bind(id).fetch_one(&call.app.db).await?)
}

pub struct Place<'a> {
    pub project_id: &'a str,
    pub environment_id: &'a str,
}

/// First what is missing is made, without a deploy; then each gets its source, port, settings and domains. Variables
/// come last: a link to another service's variable needs that one to be there. The plan has to be ready.
pub async fn apply(call: &Call, place: &Place<'_>, plan: &Plan, resolved: &[Resolved], o: &Options) -> Result<Vec<Applied>> {
    let stack = plan.stack.as_deref().ok_or_else(|| told("The file has no stack."))?;
    let mut rows: HashMap<&str, Row> = HashMap::new();
    for key in plan.waves.iter().flatten() {
        let Some(r) = resolved.iter().find(|r| r.key == *key) else { continue };
        let row = match &r.existing {
            Some(s) => s.clone(),
            None => Box::pin(create(call, place, stack, r)).await?,
        };
        rows.insert(&r.key, row);
    }
    let names: HashMap<String, String> = rows.iter().map(|(k, s)| (k.to_lowercase(), s.name.clone())).collect();
    let mut out = Vec::new();
    for r in resolved {
        let s = &rows[r.key.as_str()];
        if r.existing.is_some() {
            Box::pin(update(call, r, s, o)).await?;
        }
        if let Some(text) = &r.settings {
            Box::pin(settings(call, &r.key, &s.id, text, o.force)).await?;
        }
        Box::pin(set_domains(call, r, s)).await?;
        let item = plan.services.iter().find(|i| i.key == r.key);
        out.push(Applied {
            key: r.key.clone(),
            service_id: s.id.clone(),
            name: s.name.clone(),
            action: if r.existing.is_some() { item.map_or("unchanged", |i| i.action) } else { "create" },
            upload: item.and_then(|i| i.upload.clone()),
        });
    }
    for key in plan.waves.iter().flatten() {
        let Some(r) = resolved.iter().find(|r| r.key == *key) else { continue };
        let s = &rows[key.as_str()];
        let values = with_names(&r.env, &names);
        let own = marks(&call.app, &values);
        Box::pin(set_variables(call, r, s, &values, &own, o.force)).await?;
        // Of values only their marks are kept here.
        let record = json!({ "appliedAt": now_iso(), "variables": own, "domains": r.domains.iter().map(|d| &d.host).collect::<Vec<_>>(), "settings": r.settings, "port": r.spec["port"].as_i64() });
        sqlx::query("update service set stack_name = $2, stack_key = $3, stack_file = $4, updated_at = now() where id = $1")
            .bind(&s.id)
            .bind(stack)
            .bind(key)
            .bind(record)
            .execute(&call.app.db)
            .await?;
    }
    for gone in plan.orphans.iter().filter(|x| x.remove) {
        let c = call.with(vec![json!(gone.service_id), json!(false)]);
        must(&format!("{}: remove", gone.key), Box::pin(services::whole::delete(&c))).await?;
    }
    Ok(out)
}

async fn create(call: &Call, place: &Place<'_>, stack: &str, r: &Resolved) -> Result<Row> {
    let mut wish = json!({ "projectId": place.project_id, "environmentId": place.environment_id, "name": r.key, "serverId": r.server_id, "deploy": false });
    let made = match r.kind {
        Kind::Database => {
            let d = r.database.clone().unwrap_or_default();
            for (k, v) in [("engine", Some(d.engine)), ("version", d.version), ("username", d.username), ("database", d.database), ("password", d.password)] {
                if let Some(v) = v {
                    wish[k] = v.into();
                }
            }
            must(&r.key, Box::pin(services::create_database(&call.with(vec![wish])))).await?
        }
        Kind::Compose => {
            wish["mode"] = "inline".into();
            wish["content"] = json!(r.compose.as_deref().unwrap_or_default());
            must(&r.key, Box::pin(services::create_stack(&call.with(vec![wish])))).await?
        }
        kind => {
            wish["source"] = match (kind, &r.git) {
                (Kind::Git, Some((g, login))) => json!({ "type": "git", "repository": g.repository, "branch": g.branch.as_deref().unwrap_or("main"), "credentialId": login }),
                (Kind::Image, _) => json!({ "type": "image", "image": r.spec["image"] }),
                _ => json!({ "type": "upload" }),
            };
            if let Some(root) = r.spec["build"]["rootDir"].as_str() {
                wish["build"] = json!({ "rootDir": format!("/{}", root.trim_start_matches('.').trim_start_matches('/')) });
            }
            wish["port"] = json!(r.spec["port"].as_i64());
            must(&r.key, Box::pin(services::create_app(&call.with(vec![wish])))).await?
        }
    };
    let id = made["id"].as_str().unwrap_or_default();
    sqlx::query("update service set stack_name = $2, stack_key = $3 where id = $1").bind(id).bind(stack).bind(&r.key).execute(&call.app.db).await?;
    row(call, id).await
}

/// Its source, port and compose file.
async fn update(call: &Call, r: &Resolved, s: &Row, o: &Options) -> Result<()> {
    let mut patch = json!({});
    let source = s.source.as_ref().unwrap_or(&Value::Null);
    if let Some((g, login)) =
        r.git.as_ref().filter(|(g, _)| source["type"] == "git" && (source["repository"] != g.repository || g.branch.as_ref().is_some_and(|b| source["branch"] != *b)))
    {
        let branch = g.branch.clone().map_or_else(|| source["branch"].clone(), Value::from);
        patch["source"] = json!({ "type": "git", "repository": g.repository, "branch": branch, "credentialId": login });
    }
    if let Some(image) = r.spec["image"].as_str().filter(|i| source["type"] == "image" && source["image"] != *i) {
        // Without the saved password, which then stays as it is.
        patch["source"] = json!({ "type": "image", "image": image, "registryId": source["registryId"], "registryUsername": source["registryUsername"] });
    }
    if let Some(port) = r.spec["port"].as_i64().filter(|p| s.port() != Some(*p) && !s.keeps_port(o.force)) {
        patch["runtime"] = json!({ "port": port });
    }
    if let Some(text) = r.compose.as_ref().filter(|t| s.compose.as_ref().and_then(|c| c["content"].as_str()) != Some(t)) {
        patch["compose"] = json!({ "content": text });
    }
    if patch.as_object().is_some_and(|p| !p.is_empty()) {
        must(&r.key, Box::pin(services::update(&call.with(vec![json!(s.id), patch])))).await?;
    }
    Ok(())
}

/// As a serve.json, so that changes made in the dashboard stay the same way.
async fn settings(call: &Call, key: &str, id: &str, text: &str, force: bool) -> Result<()> {
    let Some(mut s) = Service::load(&call.app.db, id).await? else { return Err(told(format!("{key}: the service is gone."))) };
    let deployment = s.config_file.as_ref().and_then(|f| f["deploymentId"].as_str()).unwrap_or_default().to_owned();
    let file = File { path: format!("{FILE}#{key}"), text: text.into() };
    let how = How { deployment_id: Some(&deployment), now: true, force, ..How::default() };
    config_file::apply(&Run::quiet(&call.app), &mut s, &file, how).await.map(drop).map_err(|e| told(format!("{key}: {e:#}")))
}

/// Those of the file are added; those that it named before and has no more go.
async fn set_domains(call: &Call, r: &Resolved, s: &Row) -> Result<()> {
    let have: Vec<(String, String)> = sqlx::query_as("select id, hostname from domain where service_id = $1 order by created_at, id").bind(&s.id).fetch_all(&call.app.db).await?;
    for d in r.domains.iter().filter(|d| !have.iter().any(|(_, h)| *h == d.host)) {
        let wish = json!({ "hostname": d.host, "port": d.port, "composeService": d.service });
        must(&format!("{}: {}", r.key, d.host), Box::pin(domains::add(&call.with(vec![json!(s.id), wish])))).await?;
    }
    let last: Vec<&str> = s.last()["domains"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    for (id, host) in have.iter().filter(|(_, h)| last.contains(&h.as_str()) && !r.domains.iter().any(|d| d.host == *h)) {
        must(&format!("{}: {host}", r.key), Box::pin(domains::remove(&call.with(vec![json!(id), json!(false)])))).await?;
    }
    Ok(())
}

async fn set_variables(call: &Call, r: &Resolved, s: &Row, values: &IndexMap<String, String>, own: &IndexMap<String, String>, force: bool) -> Result<()> {
    #[derive(FromRow)]
    struct Saved {
        key: String,
        build_time: bool,
        runtime: bool,
        literal: bool,
        multiline: bool,
    }
    let change = changes(&saved_marks(&call.app, &s.id).await?, own, &s.last_variables(), force);
    if change.set.is_empty() && change.remove.is_empty() {
        return Ok(());
    }
    let rows: Vec<Saved> = sqlx::query_as("select key, build_time, runtime, literal, multiline from env_var where service_id = $1 order by created_at, id")
        .bind(&s.id)
        .fetch_all(&call.app.db)
        .await?;
    let touched: HashSet<&String> = change.set.iter().chain(&change.remove).collect();
    let kept = rows
        .iter()
        .filter(|v| !touched.contains(&v.key))
        .map(|v| json!({ "key": v.key, "value": "", "keep": v.key, "buildTime": v.build_time, "runtime": v.runtime, "literal": v.literal, "multiline": v.multiline }));
    let set = change.set.iter().map(|k| {
        let (old, value) = (rows.iter().find(|v| v.key == *k), values.get(k).map_or("", String::as_str));
        json!({
            "key": k, "value": value, "buildTime": old.is_none_or(|v| v.build_time), "runtime": old.is_none_or(|v| v.runtime), "literal": false, "multiline": value.contains('\n'),
        })
    });
    let list: Vec<Value> = kept.chain(set).collect();
    must(&format!("{}: variables", r.key), Box::pin(variables::save(&call.with(vec![json!(s.id), json!(list), json!(false)])))).await.map(drop)
}
