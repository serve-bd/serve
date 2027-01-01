//! serve-compose.yml from the dashboard and the CLI.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Result, services, told};
use crate::{
    access::{permissions::Permission, session::Member},
    common::activity::Entry,
    services::turn,
    stacks::{
        FILE,
        apply::{Place, apply},
        export::{self, How},
        plan::{Context, Input, Options, Plan, Row, plan},
        run::{self, Part, Run},
    },
};

/// An environment of a project that the person may see, with its project.
async fn environment(call: &Call, me: &Member, id: &str) -> Result<(String, String)> {
    let row: Option<(String, String, String)> =
        sqlx::query_as("select e.id, e.project_id, p.organization_id from environment e join project p on p.id = e.project_id where e.id = $1")
            .bind(id)
            .fetch_optional(call.db())
            .await?;
    let (id, project, organization) = row.ok_or_else(|| told("Environment not found."))?;
    if organization == me.org.id && me.can_access_project(&project) { Ok((id, project)) } else { Err(told("Project not found.")) }
}

fn input(call: &Call, i: usize) -> Result<Input> {
    let input: Input = call.arg(i)?;
    if input.text.is_empty() {
        return Err(told(format!("text: Paste {FILE}")));
    }
    if input.folder.as_ref().is_some_and(|f| f.len() > 200) { Err(told("folder: Use at most 200 characters")) } else { Ok(input) }
}

fn options(call: &Call, i: usize) -> Result<Options> {
    let o = call.arg::<Option<Options>>(i)?.unwrap_or_default();
    if o.trigger.as_deref().is_some_and(|t| !matches!(t, "manual" | "api" | "cli")) { Err(told("trigger: Unknown trigger")) } else { Ok(o) }
}

fn context<'a>(call: &'a Call, me: &'a Member, environment_id: &'a str) -> Context<'a> {
    Context {
        app: &call.app,
        organization_id: &me.org.id,
        environment_id,
        sees_secrets: me.can(Permission::VariablesViewSecrets),
        may_http: me.is_admin && me.can(Permission::DomainsManage),
    }
}

/// What applying would do, changing nothing.
pub async fn show_plan(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let (id, _) = environment(call, &me, &call.text(0)?).await?;
    let (p, _) = Box::pin(plan(&context(call, &me, &id), &input(call, 1)?, &options(call, 2)?)).await?;
    Ok(json!(p))
}

fn problem(p: &Plan) -> Option<String> {
    if !p.needs.files.is_empty() {
        return Some(format!("{FILE} names files that were not sent: {}.", p.needs.files.join(", ")));
    }
    let what = if p.errors.len() == 1 { "a problem" } else { "problems" };
    (!p.errors.is_empty()).then(|| format!("{FILE} has {what}:\n{}", p.errors.iter().map(|e| format!("  {e}")).collect::<Vec<_>>().join("\n")))
}

/// Makes and changes the services, then deploys them wave by wave.
pub async fn up(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let o = options(call, 2)?;
    if !o.no_deploy && !me.can(Permission::ServicesDeploy) {
        return Err(told("Deploying the stack needs the right to deploy services. Use noDeploy to only make the changes."));
    }
    let (id, project) = environment(call, &me, &call.text(0)?).await?;
    let input = input(call, 1)?;
    // One at a time: two would both make the same new services.
    let _turn = turn(&format!("stack:{id}")).await;
    let (p, resolved) = Box::pin(plan(&context(call, &me, &id), &input, &o)).await?;
    if let Some(why) = problem(&p) {
        return Err(told(why));
    }
    // Before anything changes: a refusal in the middle leaves half a stack. What the file set before counts too, since
    // leaving it out removes it.
    let last = |r: &crate::stacks::plan::Resolved, key: &str| r.existing.as_ref().map(|s| s.last()[key].clone()).unwrap_or_default();
    if resolved.iter().any(|r| !r.env.is_empty() || last(r, "variables").as_object().is_some_and(|v| !v.is_empty())) && !me.can(Permission::VariablesEdit) {
        return Err(told("The stack sets variables, which needs the right to edit variables."));
    }
    if resolved.iter().any(|r| !r.domains.is_empty() || last(r, "domains").as_array().is_some_and(|v| !v.is_empty())) && !me.can(Permission::DomainsManage) {
        return Err(told("The stack sets domains, which needs the right to manage domains."));
    }
    let done = Box::pin(apply(call, &Place { project_id: &project, environment_id: &id }, &p, &resolved, &o)).await?;
    let stack = p.stack.clone().unwrap_or_default();
    let count = |action: &str| done.iter().filter(|a| a.action == action).count();
    let message = format!("Applied stack {stack}: {} created, {} changed", count("create"), count("update"));
    call.log(&me, Entry { project_id: Some(&project), target: Some(("environment", &id)), action: "stack.applied", message, ..Entry::default() }).await;
    if o.no_deploy {
        return Ok(json!({ "plan": p, "services": done, "runId": null }));
    }
    let rows = Row::of_stack(call.db(), &id, &stack).await?;
    let parts = done.iter().map(|a| {
        let item = p.services.iter().find(|i| i.key == a.key);
        let is_down = rows.iter().find(|r| r.id == a.service_id).is_none_or(|r| matches!(r.status.as_str(), "idle" | "failed" | "crashed" | "stopped"));
        Part {
            key: a.key.clone(),
            service_id: a.service_id.clone(),
            wave: item.map_or(0, |i| i.wave),
            needs: item.map(|i| i.needs.clone()).unwrap_or_default(),
            // A folder is sent each time, and its files may have changed.
            deploy: o.redeploy || a.action != "unchanged" || is_down || a.upload.is_some(),
            upload: a.upload.is_some(),
        }
    });
    let run = run::start(&call.app, &id, &stack, parts.collect(), &me.user.id, o.trigger.as_deref().unwrap_or("manual")).await?;
    Ok(json!({ "plan": p, "services": done, "runId": run }))
}

/// The stacks of an environment, with their services and their last run.
pub async fn status(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let (id, _) = environment(call, &me, &call.text(0)?).await?;
    let wanted: Option<String> = call.arg::<Option<String>>(1)?.filter(|n| !n.is_empty());
    let rows = Row::of_environment(call.db(), &id).await?;
    let mut names: Vec<&String> = rows.iter().filter_map(|r| r.stack_name.as_ref()).filter(|n| wanted.as_ref().is_none_or(|w| w == *n)).collect();
    names.sort();
    names.dedup();
    if let Some(name) = wanted.as_ref().filter(|_| names.is_empty()) {
        return Err(told(format!("No stack named {name} in this environment.")));
    }
    let mut out = Vec::new();
    for name in names {
        let own = rows.iter().filter(|r| r.stack_name.as_ref() == Some(name));
        let services: Vec<Value> = own.map(|r| json!({ "id": r.id, "name": r.name, "type": r.r#type, "status": r.status, "stackKey": r.stack_key })).collect();
        out.push(json!({ "name": name, "services": services, "lastRun": Run::last(&call.app, &id, name).await?.map(|r| r.view()) }));
    }
    Ok(out.into())
}

pub async fn show_run(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let run = Run::find(&call.app, &call.text(0)?).await?.ok_or_else(|| told("Run not found."))?;
    environment(call, &me, &run.environment_id).await?;
    Ok(run.view())
}

/// Removes a stack's services. Without `volumes` their data stays: a database made again with the same name can start
/// on it.
pub async fn down(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let (id, project) = environment(call, &me, &call.text(0)?).await?;
    let (name, volumes) = (call.text(1)?, call.arg::<Option<bool>>(2)?.unwrap_or(false));
    let mut rows = Row::of_stack(call.db(), &id, &name).await?;
    if rows.is_empty() {
        return Err(told(format!("No stack named {name} in this environment.")));
    }
    run::cancel_all(&call.app, &id, &name, "The run was cancelled.").await?;
    // Databases last: what uses one stops before it goes.
    rows.sort_by_key(|s| s.r#type == "database");
    let mut removed: Vec<String> = Vec::new();
    for s in rows {
        let c = call.with(vec![json!(s.id), json!(volumes), call.arg::<Value>(3)?]);
        match Box::pin(services::whole::delete(&c)).await {
            Err(super::Failure::Told(why)) => {
                let before = if removed.is_empty() { String::new() } else { format!(" (removed before it: {})", removed.join(", ")) };
                return Err(told(format!("{}: {why}{before}", s.name)));
            }
            done => drop(done?),
        }
        removed.push(s.name);
    }
    let message = format!("Removed stack {name}: {}{}", removed.join(", "), if volumes { " with their volumes" } else { "" });
    call.log(&me, Entry { project_id: Some(&project), target: Some(("environment", &id)), action: "stack.removed", message, ..Entry::default() }).await;
    Ok(json!({ "removed": removed }))
}

/// The services of an environment, or some of them, as a file.
pub async fn export(call: &Call) -> Done {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Input {
        stack: Option<String>,
        services: Vec<String>,
        values: bool,
    }
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let i = call.arg::<Option<Input>>(1)?.unwrap_or_default();
    if i.values && !me.can(Permission::VariablesViewSecrets) {
        return Err(told("Exporting variable values needs the right to view secrets. Export without values."));
    }
    let (id, project) = environment(call, &me, &call.text(0)?).await?;
    let project: String = sqlx::query_scalar("select name from project where id = $1").bind(project).fetch_one(call.db()).await?;
    let stack = i.stack.as_deref().filter(|s| !s.is_empty());
    let how = How { stack, services: i.services, values: i.values, name: stack.unwrap_or(&project), compose_files: me.can(Permission::ServicesManage) };
    Ok(export::export(&call.app, &id, how).await?)
}
