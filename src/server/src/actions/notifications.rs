use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Result, sized, told, whole};
use crate::{
    access::{permissions::Permission, session::Member},
    common::{activity::Entry, ids::new_id, settings},
    notify::{self, Channel, Config, Named, catalog, checked_config, email, is_timezone, provider},
};

/// Channels cover every project.
async fn manager(call: &Call) -> Result<Member> {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    if me.project_ids.is_some() {
        return Err(told("Notification channels cover every project: only members with access to all projects manage them."));
    }
    Ok(me)
}

async fn channel(call: &Call, me: &Member, id: &str) -> Result<Channel> {
    Channel::find(call.db(), &me.org.id, id).await?.ok_or_else(|| told("Channel not found."))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    name: String,
    kind: String,
    config: Config,
    events: Vec<String>,
    scope: Option<Scope>,
    quiet_hours: Option<Quiet>,
    throttle_minutes: i64,
    template: Option<Template>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    project_ids: Vec<String>,
    environment_ids: Vec<String>,
    service_ids: Vec<String>,
    include_global: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Quiet {
    enabled: bool,
    start: String,
    end: String,
    timezone: String,
    allow_critical: bool,
    digest: bool,
}

#[derive(Deserialize)]
struct Template {
    title: String,
    body: String,
}

impl Template {
    fn json(&self) -> Option<Value> {
        let empty = self.title.trim().is_empty() && self.body.trim().is_empty();
        (!empty).then(|| json!({ "title": self.title, "body": self.body }))
    }
}

/// Only what belongs to the organization.
async fn own_scope(call: &Call, me: &Member, scope: Scope) -> Result<Value> {
    let known = async |query: &'static str, ids: Vec<String>| -> Result<Vec<String>> {
        if ids.is_empty() {
            return Ok(ids);
        }
        Ok(sqlx::query_scalar(query).bind(&me.org.id).bind(ids).fetch_all(call.db()).await?)
    };
    Ok(json!({
        "projectIds": known("select id from project where organization_id = $1 and id = any($2)", scope.project_ids).await?,
        "environmentIds": known("select e.id from environment e join project p on p.id = e.project_id where p.organization_id = $1 and e.id = any($2)", scope.environment_ids).await?,
        "serviceIds": known("select s.id from service s join project p on p.id = s.project_id where p.organization_id = $1 and s.id = any($2)", scope.service_ids).await?,
        "includeGlobal": scope.include_global,
    }))
}

pub async fn save(call: &Call) -> Done {
    let me = manager(call).await?;
    let (id, input): (Option<String>, Input) = (call.arg(0)?, call.arg(1)?);
    let name = sized(&input.name, "name", 1, 60, "Name the channel")?;
    let mut events: Vec<&String> = Vec::new();
    for e in &input.events {
        if catalog().events.iter().any(|k| k.id == *e) && !events.contains(&e) {
            events.push(e);
        }
    }
    if events.is_empty() {
        return Err(told("Pick at least one event."));
    }
    let throttle = whole(input.throttle_minutes, "throttleMinutes", 0, 1440)?;
    let is_time = |t: &str| t.len() == 5 && notify::minutes(t).is_some();
    let quiet = input.quiet_hours.map(|q| {
        if !is_time(&q.start) || !is_time(&q.end) {
            return Err(told("quietHours: Use the 24-hour form, like 22:00"));
        }
        if !is_timezone(&q.timezone) {
            return Err(told("quietHours.timezone: Unknown time zone"));
        }
        Ok(json!({ "enabled": q.enabled, "start": q.start, "end": q.end, "timezone": q.timezone, "allowCritical": q.allow_critical, "digest": q.digest }))
    });
    let quiet = quiet.transpose()?;
    if input.template.as_ref().is_some_and(|t| t.title.chars().count() > 300 || t.body.chars().count() > 2000) {
        return Err(told("template: Use a title of up to 300 and a text of up to 2000 characters"));
    }
    let existing = if let Some(id) = &id { Some(channel(call, &me, id).await?) } else { None };
    let kind = existing.as_ref().map_or(&input.kind, |c| &c.kind);
    let label = &provider(kind).ok_or_else(|| told("Unknown channel type."))?.label;
    let stored = existing.as_ref().map(|c| c.settings(&call.app)).transpose()?.unwrap_or_default();
    let config = checked_config(kind, &input.config, &stored).map_err(told)?;
    if kind == "email" && !settings::email_configured(call.db()).await? {
        return Err(told("Email is not set up on this instance. A Root admin can configure it in Settings → Email."));
    }
    let scope = if let Some(scope) = input.scope { Some(own_scope(call, &me, scope).await?) } else { None };
    let is_new = existing.is_none();
    let id = existing.as_ref().map_or_else(new_id, |c| c.id.clone());
    sqlx::query(
        "insert into notification_channel (id, organization_id, name, kind, config, events, scope, min_severity, quiet_hours, throttle_minutes, template)
         values ($1, $2, $3, $4, $5, $6, $7, 'info', $8, $9, $10)
         on conflict (id) do update set name = excluded.name, config = excluded.config, events = excluded.events, scope = excluded.scope, min_severity = excluded.min_severity,
           quiet_hours = excluded.quiet_hours, throttle_minutes = excluded.throttle_minutes, template = excluded.template",
    )
    .bind(&id)
    .bind(&me.org.id)
    .bind(&name)
    .bind(kind)
    .bind(call.app.cipher.encrypt(&json!(config).to_string()))
    .bind(events)
    .bind(scope)
    .bind(quiet)
    .bind(i32::try_from(throttle).unwrap_or_default())
    .bind(input.template.and_then(|t| t.json()))
    .execute(call.db())
    .await?;
    if is_new {
        let message = format!("Added the {label} channel {name}");
        call.log(&me, Entry { target: Some(("notification", &id)), action: "notification.create", message, ..Entry::default() }).await;
    }
    Ok(json!({ "id": id }))
}

pub async fn toggle(call: &Call) -> Done {
    let me = manager(call).await?;
    let channel = channel(call, &me, &call.text(0)?).await?;
    sqlx::query("update notification_channel set enabled = $2 where id = $1").bind(channel.id).bind(call.arg::<bool>(1)?).execute(call.db()).await?;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = manager(call).await?;
    let channel = channel(call, &me, &call.text(0)?).await?;
    sqlx::query("delete from notification_channel where id = $1").bind(&channel.id).execute(call.db()).await?;
    let message = format!("Removed the channel {}", channel.name);
    call.log(&me, Entry { target: Some(("notification", &channel.id)), action: "notification.delete", message, ..Entry::default() }).await;
    Ok(Value::Null)
}

#[derive(Deserialize)]
struct Form {
    kind: String,
    config: Config,
    template: Option<Template>,
}

/// Sends a test through a saved channel, or with what is in the form.
pub async fn test(call: &Call) -> Done {
    let me = manager(call).await?;
    let (id, form): (Option<String>, Option<Form>) = (call.arg(0)?, call.arg(1)?);
    let existing = if let Some(id) = &id { Some(channel(call, &me, id).await?) } else { None };
    let kind = existing.as_ref().map(|c| c.kind.clone()).or_else(|| form.as_ref().map(|f| f.kind.clone())).unwrap_or_default();
    let stored = existing.as_ref().map(|c| c.settings(&call.app)).transpose()?;
    let (config, template) = match form {
        Some(f) => (checked_config(&kind, &f.config, &stored.unwrap_or_default()).map_err(told)?, f.template.and_then(|t| t.json())),
        None => (stored.ok_or_else(|| told("Channel not found."))?, existing.as_ref().and_then(|c| c.template.clone())),
    };
    let page = notify::link(call.db(), "/integrations/notifications").await;
    let organization = Named { id: me.org.id.clone(), name: me.org.name.clone(), kind: None };
    let m = notify::with_template(&kind, template.as_ref(), notify::sample(organization, &kind, email::brand(&call.app).await, page));
    let error: Option<String> = notify::send_test(&call.app, &kind, &config, &m).await.err().map(|e| e.chars().take(1000).collect());
    if let Some(c) = &existing {
        let status = if error.is_some() { "failed" } else { "sent" };
        sqlx::query(
            "insert into notification_delivery (id, organization_id, channel_id, event, severity, title, status, error, attempts, group_key, message, test, sent_at)
             values ($1, $2, $3, 'test', 'info', $4, $5, $6, 1, 'test', $7, true, case when $5 = 'sent' then now() end)",
        )
        .bind(&m.id)
        .bind(&me.org.id)
        .bind(&c.id)
        .bind(&m.title)
        .bind(status)
        .bind(&error)
        .bind(json!(m))
        .execute(call.db())
        .await?;
        notify::note_last(call.db(), &c.id, status, error.as_deref()).await?;
    }
    error.map_or(Ok(Value::Null), |e| Err(told(format!("The test failed: {e}"))))
}

pub async fn retry(call: &Call) -> Done {
    let me = manager(call).await?;
    let id = call.text(0)?;
    let status: Option<String> =
        sqlx::query_scalar("select status from notification_delivery where id = $1 and organization_id = $2").bind(&id).bind(&me.org.id).fetch_optional(call.db()).await?;
    match status.as_deref() {
        None => return Err(told("Delivery not found.")),
        Some("failed") => {}
        Some(_) => return Err(told("Only failed deliveries can be sent again.")),
    }
    match notify::attempt(&call.app, &id, true).await? {
        Some(d) if d.status == "failed" => Err(told(format!("It failed again: {}", d.error.as_deref().unwrap_or("unknown error")))),
        _ => Ok(Value::Null),
    }
}
