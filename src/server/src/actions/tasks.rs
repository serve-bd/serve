use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Result, is_cron, sized, told, whole};
use crate::{
    access::{permissions::Permission, session::Member},
    common::ids::new_id,
    dashboard::Service,
    worker::queue::{Job, enqueue},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    name: String,
    schedule: String,
    command: String,
    compose_service: Option<String>,
    timeout_seconds: Option<i64>,
    enabled: Option<bool>,
}

struct Task {
    id: String,
    service_id: String,
    command: String,
}

/// A task of a service the person reaches.
async fn task(call: &Call, me: &Member, id: &str) -> Result<Task> {
    let row: Option<(String, String)> = sqlx::query_as("select service_id, command from scheduled_task where id = $1").bind(id).fetch_optional(call.db()).await?;
    let (service_id, command) = row.ok_or_else(|| told("Task not found."))?;
    Service::find(call.db(), me, &service_id).await?;
    Ok(Task { id: id.into(), service_id, command })
}

pub async fn save(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    if service.has_host_access() && !me.is_instance_admin {
        return Err(told("This service has host-level access: only admins of the Root organization can set its tasks."));
    }
    let (id, input): (Option<String>, Input) = (call.arg(1)?, call.arg(2)?);
    let name = sized(&input.name, "name", 1, 80, "Enter a name")?;
    let schedule = input.schedule.trim();
    if !is_cron(schedule, 5..=6) {
        return Err(told("schedule: Enter a valid cron expression"));
    }
    let command = sized(&input.command, "command", 1, 4000, "Enter a command")?;
    let timeout = whole(input.timeout_seconds.unwrap_or(3600), "timeoutSeconds", 10, 86400)?;
    if let Some(id) = id {
        if task(call, &me, &id).await?.service_id != service.id {
            return Err(told("Task not found."));
        }
        sqlx::query("update scheduled_task set name = $2, schedule = $3, command = $4, compose_service = $5, timeout_seconds = $6, enabled = coalesce($7, enabled) where id = $1")
            .bind(&id)
            .bind(name)
            .bind(schedule)
            .bind(command)
            .bind(input.compose_service)
            .bind(timeout)
            .bind(input.enabled)
            .execute(call.db())
            .await?;
        return Ok(json!({ "id": id }));
    }
    let id = new_id();
    sqlx::query("insert into scheduled_task (id, service_id, name, schedule, command, compose_service, timeout_seconds, enabled) values ($1, $2, $3, $4, $5, $6, $7, $8)")
        .bind(&id)
        .bind(&service.id)
        .bind(&name)
        .bind(schedule)
        .bind(command)
        .bind(input.compose_service)
        .bind(timeout)
        .bind(input.enabled.unwrap_or(true))
        .execute(call.db())
        .await?;
    let message = format!("Scheduled \"{name}\" on {}", service.name);
    call.log_on(&me, &service, "task.created", message).await;
    Ok(json!({ "id": id }))
}

pub async fn toggle(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let task = task(call, &me, &call.text(0)?).await?;
    sqlx::query("update scheduled_task set enabled = $2 where id = $1").bind(task.id).bind(call.arg::<bool>(1)?).execute(call.db()).await?;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let task = task(call, &me, &call.text(0)?).await?;
    sqlx::query("delete from scheduled_task where id = $1").bind(task.id).execute(call.db()).await?;
    Ok(Value::Null)
}

pub async fn run_now(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let task = task(call, &me, &call.text(0)?).await?;
    if sqlx::query("select from task_run where task_id = $1 and status = 'running'").bind(&task.id).fetch_optional(call.db()).await?.is_some() {
        return Err(told("This task is already running."));
    }
    let id = new_id();
    sqlx::query("insert into task_run (id, service_id, task_id, command, trigger, user_id) values ($1, $2, $3, $4, 'manual', $5)")
        .bind(&id)
        .bind(&task.service_id)
        .bind(&task.id)
        .bind(&task.command)
        .bind(&me.user.id)
        .execute(call.db())
        .await?;
    enqueue(call.db(), Job { kind: "task.run", payload: json!({ "runId": id }), key: Some(&format!("task:{}", task.id)), ..Job::default() }).await?;
    Ok(json!({ "id": id }))
}
