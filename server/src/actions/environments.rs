//! Environments and what is in them.

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    Call, Done, Result,
    account::prove,
    projects::{environment_name, project_of},
    services::whole::{by, places},
    shared_vars::{self, checked, guard_host_stacks},
    told,
};
use crate::{
    access::{
        host_access::{self, Scope},
        limits,
        permissions::Permission,
        session::Member,
    },
    common::activity::Entry,
    dashboard::{Project, Service},
    databases::{commands::Creds, copy::cleaner},
    deploy::queue::{self as deploys, New},
    docker,
    services::{
        copies, moves,
        teardown::{How, teardown},
    },
    worker::queue::{Job, enqueue},
};

async fn services_of(call: &Call, column: &'static str, id: &str) -> Result<Vec<Service>> {
    let ids: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select id from service where {column} = $1 order by created_at"))).bind(id).fetch_all(call.db()).await?;
    let mut out = Vec::new();
    for id in ids {
        out.extend(Service::load(call.db(), &id).await?);
    }
    Ok(out)
}

/// Removes services with what they hold, after proof that it is this person. Nothing to lose needs none.
async fn remove_all(call: &Call, me: &Member, services: &[Service]) -> Result<Value> {
    if !services.is_empty() {
        prove(call, &me.user.id, call.arg::<Option<String>>(1)?.as_deref()).await?;
    }
    let left = teardown(&call.app, services, How { volumes: true, user_id: Some(&me.user.id), ..How::default() }).await?;
    Ok(left.map_or(Value::Null, |w| json!({ "warning": w })))
}

pub async fn delete_project(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsManage).await?;
    let project = Project::open(call.db(), &me, &call.text(0)?).await?;
    let done = remove_all(call, &me, &services_of(call, "project_id", &project.id).await?).await?;
    sqlx::query("delete from project where id = $1").bind(&project.id).execute(call.db()).await?;
    call.log(&me, Entry { action: "project.deleted", message: format!("Deleted project {}", project.name), ..Entry::default() }).await;
    Ok(done)
}

pub async fn delete_environment(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsManage).await?;
    let id = call.text(0)?;
    let project = project_of(call, &me, &id).await?;
    let count: i64 = sqlx::query_scalar("select count(*) from environment where project_id = $1").bind(&project.id).fetch_one(call.db()).await?;
    if count <= 1 {
        return Err(told("A project needs at least one environment."));
    }
    let done = remove_all(call, &me, &services_of(call, "environment_id", &id).await?).await?;
    sqlx::query("delete from environment where id = $1").bind(&id).execute(call.db()).await?;
    Ok(done)
}

/// Copies an environment with all its services. Nothing is deployed.
pub async fn clone(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        name: String,
        generated_domains: Option<bool>,
        #[serde(default)]
        copy_data: bool,
    }
    let me = call.member_who_can(Permission::ProjectsManage).await?;
    let (id, i): (String, Input) = (call.text(0)?, call.arg(1)?);
    // Copying the data is reading all of it.
    if i.copy_data {
        me.need(Permission::DatabasesBackups)?;
    }
    let project = project_of(call, &me, &id).await?;
    let name = environment_name(&i.name)?;
    let taken: bool =
        sqlx::query_scalar("select exists (select 1 from environment where project_id = $1 and name = $2)").bind(&project.id).bind(&name).fetch_one(call.db()).await?;
    if taken {
        return Err(told("An environment with that name already exists."));
    }
    let copied: Vec<limits::Copied> =
        sqlx::query_as("select type, runtime, null::jsonb from service where environment_id = $1 and parent_service_id is null").bind(&id).fetch_all(call.db()).await?;
    limits::require_copies(&call.app, &me.org.id, &copied).await?;
    Ok(copies::environment(&call.app, &id, &name, i.generated_domains != Some(false), i.copy_data, by(&me)).await?)
}

async fn deploy_where(call: &Call, trigger: &str, which: &'static str) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let id = call.text(0)?;
    project_of(call, &me, &id).await?;
    let ids: Vec<String> = sqlx::query_scalar(which).bind(&id).fetch_all(call.db()).await?;
    for id in &ids {
        deploys::queue(&call.app, id, trigger, New { user_id: Some(me.user.id.clone()), ..New::default() }).await?;
    }
    Ok(json!({ "count": ids.len() }))
}

/// Every service of an environment; previews are left alone.
pub async fn deploy(call: &Call) -> Done {
    deploy_where(call, "manual", "select id from service where environment_id = $1 and parent_service_id is null order by created_at").await
}

/// What runs or fell over, after shared variables changed.
pub async fn redeploy(call: &Call) -> Done {
    deploy_where(call, "redeploy", "select id from service where environment_id = $1 and status in ('running', 'failed', 'crashed') order by created_at").await
}

/// Stops or starts all of an environment. Databases start first and stop last, so apps never run without them.
pub async fn control(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let (id, command) = (call.text(0)?, call.text(1)?);
    if !matches!(command.as_str(), "stop" | "start") {
        return Err(told("Invalid input"));
    }
    let project = project_of(call, &me, &id).await?;
    let stop = command == "stop";
    let skip: &[&str] = if stop { &["stopped", "idle"] } else { &["running", "building", "deploying", "restarting"] };
    let rows: Vec<(String, bool, bool)> =
        sqlx::query_as("select id, type = 'database', current_deployment_id is not null from service where environment_id = $1 and status <> all($2) order by created_at")
            .bind(&id)
            .bind(skip)
            .fetch_all(call.db())
            .await?;
    if rows.is_empty() {
        return Ok(json!({ "count": 0 }));
    }
    let of = |databases: bool| rows.iter().filter(|r| r.1 == databases).map(|r| r.0.as_str()).collect::<Vec<_>>();
    let groups: Vec<Vec<&str>> = if stop { [of(false), of(true)] } else { [of(true), of(false)] }.into_iter().filter(|g| !g.is_empty()).collect();
    // Shown at once. One that was never deployed shows it once its deployment starts.
    let shown: Vec<&str> = rows.iter().filter(|r| stop || r.1 || r.2).map(|r| r.0.as_str()).collect();
    sqlx::query("update service set status = $2 where id = any($1)").bind(shown).bind(if stop { "stopped" } else { "deploying" }).execute(call.db()).await?;
    let payload = json!({ "environmentId": id, "command": command, "groups": groups, "userId": me.user.id });
    enqueue(call.db(), Job { kind: "environment.control", payload, key: Some(&format!("environment-control:{id}")), ..Job::default() }).await?;
    let name: String = sqlx::query_scalar("select name from environment where id = $1").bind(&id).fetch_one(call.db()).await?;
    let n = rows.len();
    let entry = Entry {
        project_id: Some(&project.id),
        target: Some(("environment", &id)),
        action: &format!("environment.{command}"),
        message: format!("{} {n} service{} in {name}", if stop { "Stopped" } else { "Started" }, if n == 1 { "" } else { "s" }),
        ..Entry::default()
    };
    call.log(&me, entry).await;
    Ok(json!({ "count": n }))
}

pub async fn save_vars(call: &Call) -> Done {
    let me = call.member_who_can(Permission::VariablesEdit).await?;
    // All values are replaced, so only roles that see them write them.
    me.need(Permission::VariablesViewSecrets)?;
    let id = call.text(0)?;
    project_of(call, &me, &id).await?;
    let vars = checked(call.arg(1)?)?;
    guard_host_stacks(call, &me, &Scope::Environment(&id), &vars).await?;
    shared_vars::replace_environment(call, &id, &vars).await?;
    Ok(Value::Null)
}

/// A copy of a database for each preview of an app, or none.
pub async fn save_preview_database(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        source_service_id: String,
        variable: String,
        scrub_sql: Option<String>,
        mode: Option<String>,
    }
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = Service::find(call.db(), &me, &call.text(0)?).await?;
    let input: Option<Input> = call.arg(1)?;
    if s.parent_service_id.is_some() {
        return Err(told("Preview deployments follow their parent service."));
    }
    if s.r#type != "app" || !matches!(s.source()["type"].as_str(), Some("git" | "image")) {
        return Err(told("Only apps deployed from Git or an image have previews."));
    }
    let saved = match input {
        None => None,
        Some(i) => {
            let variable = i.variable.trim();
            let good = variable.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && variable.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !good {
                return Err(told("variable: Use letters, numbers and underscores"));
            }
            let clean = i.scrub_sql.as_deref().map(str::trim).filter(|c| !c.is_empty());
            if clean.is_some_and(|c| c.encode_utf16().count() > 100_000) {
                return Err(told("scrubSql: Use at most 100000 characters"));
            }
            if i.mode.as_deref().is_some_and(|m| !matches!(m, "service" | "branch")) {
                return Err(told("mode: Choose a copy or a branch"));
            }
            let from = Service::load(call.db(), &i.source_service_id).await?.filter(|d| d.environment_id == s.environment_id && d.is_database());
            let from = from.ok_or_else(|| told("Choose a database of this environment."))?;
            let engine = from.database()["engine"].as_str().unwrap_or_default();
            // A preview gets an address only, and InfluxDB needs a token too.
            if engine == "influxdb" {
                return Err(told("Previews cannot copy an InfluxDB database."));
            }
            if clean.is_some() && cleaner(&Creds { engine: engine.into(), ..Creds::default() }).is_none() {
                return Err(told("Clean-up SQL works with PostgreSQL, MySQL, MariaDB and ClickHouse."));
            }
            Some(json!({ "sourceServiceId": from.id, "variable": variable, "scrubSql": clean, "mode": if i.mode.as_deref() == Some("branch") { "branch" } else { "service" } }))
        }
    };
    sqlx::query("update service set preview_database = $2 where id = $1").bind(&s.id).bind(saved).execute(call.db()).await?;
    Ok(Value::Null)
}

/* Moves */

/// What a move would do, for a member who reaches the services and the place they go to.
async fn planned(call: &Call) -> Result<(Member, Vec<String>, moves::Preview)> {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let (ids, target): (Vec<String>, String) = (call.arg(0)?, call.text(1)?);
    if ids.is_empty() {
        return Err(told("Choose at least one service."));
    }
    for id in &ids {
        Service::find(call.db(), &me, id).await?;
    }
    let preview = moves::preview(&call.app, &ids, &target, &me.org.id).await?;
    Project::open(call.db(), &me, &preview.project_id).await?;
    Ok((me, ids, preview))
}

pub async fn plan_move(call: &Call) -> Done {
    Ok(planned(call).await?.2.shown())
}

pub async fn move_services(call: &Call) -> Done {
    let (me, ids, preview) = planned(call).await?;
    // A stack with host options reads the shared variables of its new place, and a move rewrites its references.
    if !(me.is_instance_admin && me.is_root) {
        for s in &preview.plan.services {
            let Some(stack) = host_access::Stack::find(&call.app, &s.id).await? else { continue };
            let rewritten = preview.plan.rewrites.get(&s.id).map_or(&[][..], Vec::as_slice);
            let reads = |k: &String| k.starts_with("environment:") || k.starts_with("project:") || k.strip_prefix("own:").is_some_and(|k| rewritten.iter().any(|v| v.key == k));
            if stack.reach(&call.app).await?.iter().any(reads) {
                return Err(told(format!("{} uses host options with shared variables or references, so only admins of the Root organization can move it.", s.name)));
            }
        }
    }
    let warnings = moves::carry_out(&call.app, &preview).await?;
    let names: Vec<&str> = preview.plan.services.iter().filter(|s| ids.contains(&s.id)).map(|s| s.new_name.as_str()).collect();
    let entry = Entry {
        project_id: Some(&preview.project_id),
        target: Some(("service", &ids[0])),
        action: "service.move",
        message: format!("Moved {} to {} · {}", names.join(", "), preview.project_name, preview.environment_name),
        ..Entry::default()
    };
    call.log(&me, entry).await;
    Ok(json!({ "projectId": preview.project_id, "environmentName": preview.environment_name, "moved": preview.plan.services.len(), "warnings": warnings }))
}

pub async fn move_targets(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    Ok(places(call, &me).await?.into())
}

/* Data that stayed */

#[derive(FromRow)]
struct Kept {
    server_id: String,
    project_id: Option<String>,
    volume: String,
    owned: bool,
}

/// Deletes data a deleted service left. Its row goes first, in one step: a database that starts on it at the same
/// moment cannot get half of it. It comes back when the volume cannot be removed. Folders, and volumes made outside
/// Serve, are only forgotten.
pub async fn delete_kept(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let (kind, id) = (call.text(0)?, call.text(1)?);
    let table = match kind.as_str() {
        "database" => "kept_database",
        "volume" => "kept_volume",
        _ => return Err(told("Invalid input")),
    };
    let sql = |text: String| sqlx::AssertSqlSafe(text);
    let row: Option<Kept> = sqlx::query_as(sql(format!("select server_id, project_id, volume, owned from {table} where id = $1 and organization_id = $2")))
        .bind(&id)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    let seen = |k: &Kept| k.project_id.as_ref().map_or(me.project_ids.is_none(), |p| me.can_access_project(p));
    let gone = || told("Kept data not found.");
    let k = row.filter(seen).ok_or_else(gone)?;
    prove(call, &me.user.id, call.arg::<Option<String>>(2)?.as_deref()).await?;
    let is_folder = k.volume.starts_with('/');
    let good = |c: char| c.is_ascii_alphanumeric() || "_.-".contains(c);
    if !is_folder && (k.volume.len() > 255 || !k.volume.starts_with(|c: char| c.is_ascii_alphanumeric()) || !k.volume.chars().all(good)) {
        return Err(told(format!("\"{}\" is not a Docker volume name. Nothing was deleted.", k.volume)));
    }
    let claimed: Option<Value> = sqlx::query_scalar(sql(format!("delete from {table} where id = $1 and organization_id = $2 returning to_jsonb({table}.*)")))
        .bind(&id)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    let claimed = claimed.ok_or_else(gone)?;
    let note = if is_folder {
        Some(format!("Serve forgot this data. The folder stays at {} on the server.", k.volume))
    } else if !k.owned {
        Some(format!("Serve forgot this data. The volume {} was made outside Serve and stays on the server.", k.volume))
    } else {
        let removed = async {
            let m = call.app.machine(&k.server_id).await?;
            match tokio::time::timeout(std::time::Duration::from_secs(60), m.docker.remove_volume(&k.volume, None::<bollard::query_parameters::RemoveVolumeOptions>)).await {
                Err(_) => anyhow::bail!("the server did not answer in time"),
                Ok(Err(e)) if docker::status(&e) == Some(404) => Ok(()),
                Ok(Err(e)) if docker::status(&e) == Some(409) => anyhow::bail!("{} is already in use by a container. Remove that container first.", k.volume),
                Ok(done) => Ok(done?),
            }
        };
        if let Err(e) = removed.await {
            sqlx::query(sql(format!("insert into {table} select * from jsonb_populate_record(null::{table}, $1)"))).bind(claimed).execute(call.db()).await?;
            let why = format!("{e:#}");
            let why = if why.contains("already in use") { why } else { format!("Could not delete {}: {why}.", k.volume) };
            return Err(told(format!("{why} Nothing was deleted.")));
        }
        None
    };
    let message = format!("{} kept data {}", if note.is_some() { "Forgot" } else { "Deleted" }, k.volume);
    call.log(&me, Entry { project_id: k.project_id.as_deref(), action: "kept-data.deleted", message, ..Entry::default() }).await;
    Ok(note.map_or(Value::Null, |n| json!({ "note": n })))
}
