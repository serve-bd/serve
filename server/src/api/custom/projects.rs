use serde_json::{Value, json};

use super::{or_ok, over};
use crate::{
    access::permissions::Permission,
    api::router::{Done, Req},
    common::error::{Error, Result},
    dashboard,
};

async fn view(c: &Req, id: &str) -> Result<Value> {
    c.row(
        "select id, name, description, color, created_at as \"createdAt\", updated_at as \"updatedAt\" from project where id = $1 and organization_id = $2",
        &[id, &c.auth.organization_id],
        "Project",
    )
    .await
}

pub async fn create(c: &Req) -> Done {
    let made = c.act("projects/createProject", vec![c.body.clone()]).await?;
    let id = made["id"].as_str().unwrap_or_default();
    let environments = c.rows("select id, project_id as \"projectId\", name, created_at as \"createdAt\" from environment where project_id = $1", &[id]).await?;
    Ok(json!({ "project": view(c, id).await?, "environments": environments }).into())
}

pub async fn update(c: &Req) -> Done {
    c.project().await?;
    let id = c.param("projectId");
    let now = view(c, id).await?;
    let next = over(json!({ "name": now["name"], "description": now["description"], "color": now["color"] }), &c.body);
    c.act("projects/updateProject", vec![id.into(), next]).await?;
    Ok(json!({ "project": view(c, id).await? }).into())
}

/* Shared variables */

/// Deploys what uses them, when that was asked for.
async fn redeployed(c: &Req, scope: Value) -> Done {
    let count = if c.body["redeploy"] == true { c.act("shared-vars/redeployReferencing", vec![scope]).await?["count"].clone() } else { json!(0) };
    Ok(json!({ "ok": true, "redeployed": count }).into())
}

pub async fn save_variables(c: &Req) -> Done {
    c.need_deploy()?;
    c.project().await?;
    let id = c.param("projectId");
    c.act("shared-vars/saveProjectSharedVars", vec![id.into(), c.body["variables"].clone()]).await?;
    redeployed(c, json!({ "projectId": id })).await
}

pub async fn save_organization_variables(c: &Req) -> Done {
    c.need_deploy()?;
    c.act("shared-vars/saveOrgSharedVars", vec![c.body["variables"].clone()]).await?;
    redeployed(c, json!("org")).await
}

pub async fn save_server_variables(c: &Req) -> Done {
    c.need_deploy()?;
    c.server().await?;
    let id = c.param("serverId");
    c.act("shared-vars/saveServerVars", vec![id.into(), c.body["variables"].clone()]).await?;
    redeployed(c, json!({ "serverId": id })).await
}

pub async fn save_environment_variables(c: &Req) -> Done {
    let id = c.param("environmentId");
    c.environment_of(id).await?;
    c.need_deploy()?;
    c.act("projects/saveSharedVars", vec![id.into(), c.body["variables"].clone()]).await?;
    let count = if c.body["redeploy"] == true { c.act("projects/redeployEnvironment", vec![id.into()]).await?["count"].as_i64() } else { None };
    Ok(json!({ "ok": true, "redeployed": count.unwrap_or(0) }).into())
}

/* Deploy rules */

/// The rules with every field filled in.
async fn rules_of(c: &Req) -> Result<Value> {
    c.project().await?;
    let saved: Option<Value> = sqlx::query_scalar("select deploy_rules from project where id = $1").bind(c.param("projectId")).fetch_one(&c.app.db).await?;
    let r = saved.unwrap_or_default();
    let list = |v: &Value| if v.is_array() { v.clone() } else { json!([]) };
    let now = &r["freeze"]["now"];
    Ok(json!({
        "approval": { "enabled": r["approval"]["enabled"] == true, "environmentIds": list(&r["approval"]["environmentIds"]) },
        "freeze": {
            "now": now.is_object().then(|| json!({ "since": now["since"], "until": now["until"], "reason": now["reason"] })),
            "windows": list(&r["freeze"]["windows"]),
            "timezone": r["freeze"]["timezone"].as_str().filter(|t| !t.is_empty()).unwrap_or("UTC"),
            "environmentIds": list(&r["freeze"]["environmentIds"]),
        },
    }))
}

pub async fn rules(c: &Req) -> Done {
    Ok(json!({ "rules": rules_of(c).await? }).into())
}

pub async fn save_rules(c: &Req) -> Done {
    let was = rules_of(c).await?;
    let mut next = json!({ "approval": over(was["approval"].clone(), &c.body["approval"]), "freeze": over(was["freeze"].clone(), &c.body["freeze"]) });
    let now = next["freeze"]["now"].take();
    if now.is_object() {
        next["freeze"]["now"] = json!({ "until": now["until"], "reason": now["reason"] });
    }
    c.act("deploy-rules/saveDeployRules", vec![c.param("projectId").into(), next]).await?;
    rules(c).await
}

/// One that waits no longer, or a freeze, is a conflict, and no wrong request.
fn conflict(e: Error) -> Error {
    match e {
        Error::Status(s, why) if s == 400 && ["not waiting for approval", "frozen"].iter().any(|w| why.to_lowercase().contains(w)) => {
            Error::Status(axum::http::StatusCode::CONFLICT, why)
        }
        e => e,
    }
}

async fn decided(c: &Req) -> Done {
    let mut v = c.read(&format!("/deployments/{}", c.param("deploymentId"))).await?;
    if let Some(d) = v["deployment"].as_object_mut() {
        d.shift_remove("logTail");
    }
    Ok(v.into())
}

pub async fn approve(c: &Req) -> Done {
    c.deployment().await?;
    c.act("deploy-rules/approveDeployment", vec![c.param("deploymentId").into()]).await.map_err(conflict)?;
    decided(c).await
}

pub async fn reject(c: &Req) -> Done {
    c.deployment().await?;
    c.act("deploy-rules/rejectDeployment", vec![c.param("deploymentId").into(), c.body["reason"].clone()]).await.map_err(conflict)?;
    decided(c).await
}

/* Environments */

pub async fn create_environment(c: &Req) -> Done {
    c.project().await?;
    let made = c.act("projects/createEnvironment", vec![c.param("projectId").into(), c.body["name"].clone()]).await?;
    let sql = "select id, project_id as \"projectId\", name, created_at as \"createdAt\" from environment where id = $1";
    Ok(json!({ "environment": c.row(sql, &[made["id"].as_str().unwrap_or_default()], "Environment").await? }).into())
}

pub async fn kept_data(c: &Req) -> Done {
    let id = c.param("environmentId");
    c.environment_of(id).await?;
    Ok(json!({ "keptData": dashboard::kept_data(&c.app.db, id, &c.auth.organization_id).await? }).into())
}

pub async fn delete_kept(c: &Req) -> Done {
    let (kind, id) = (c.param("kind"), c.param("keptId"));
    let sql = match kind {
        "database" => "select project_id from kept_database where id = $1 and organization_id = $2",
        "volume" => "select project_id from kept_volume where id = $1 and organization_id = $2",
        _ => return Err(Error::not_found("Kept data")),
    };
    let row: Option<Option<String>> = sqlx::query_scalar(sql).bind(id).bind(&c.auth.organization_id).fetch_optional(&c.app.db).await?;
    // What was kept before it had a project is the organization's: nothing for a token of some projects.
    let may = row.is_some_and(|p| p.map_or(c.auth.project_ids.is_none(), |p| c.auth.can_access_project(&p)));
    if !may {
        return Err(Error::not_found("Kept data"));
    }
    Ok(over(json!({ "ok": true }), &c.act("kept-data/deleteKeptData", vec![kind.into(), id.into()]).await?).into())
}

pub async fn move_services(c: &Req) -> Done {
    let b = &c.body;
    c.environment_of(b["environmentId"].as_str().unwrap_or_default()).await?;
    let args = vec![b["serviceIds"].clone(), b["environmentId"].clone()];
    if b["dryRun"] == true {
        return Ok(json!({ "plan": c.act("move/planServiceMove", args).await? }).into());
    }
    Ok(or_ok(c.act("move/moveServicesTo", args).await?).into())
}

/* Stacks */

fn stack(c: &Req) -> Value {
    let b = &c.body;
    let mut out = json!({ "text": b["file"] });
    for k in ["values", "files", "folder"] {
        if let Some(v) = b.get(k) {
            out[k] = v.clone();
        }
    }
    out
}

pub async fn plan_stack(c: &Req) -> Done {
    let id = c.param("environmentId");
    c.environment_of(id).await?;
    Ok(json!({ "plan": c.act("stacks/planStackAction", vec![id.into(), stack(c), c.body.clone()]).await? }).into())
}

pub async fn stack_up(c: &Req) -> Done {
    let id = c.param("environmentId");
    c.environment_of(id).await?;
    if c.body["noDeploy"] != true {
        c.need(Permission::ServicesDeploy)?;
    }
    let how = over(c.body.clone(), &json!({ "trigger": c.body["client"] }));
    Ok(c.act("stacks/upStack", vec![id.into(), stack(c), how]).await?.into())
}

pub async fn export_stack(c: &Req) -> Done {
    let id = c.param("environmentId");
    c.environment_of(id).await?;
    let values = c.asks("values");
    if values {
        c.need(Permission::VariablesViewSecrets)?;
    }
    let mut how = json!({ "values": values });
    if let Some(s) = c.query.get("stack") {
        how["stack"] = s.clone();
    }
    if let Some(s) = c.query["services"].as_str() {
        how["services"] = s.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    }
    Ok(c.act("stacks/exportStackAction", vec![id.into(), how]).await?.into())
}
