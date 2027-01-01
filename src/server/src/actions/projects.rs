use std::collections::{HashMap, HashSet};

use chrono::{DateTime, SecondsFormat, Utc};
use rand::seq::IndexedRandom;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{limits::require_room, permissions::Permission, session::Member},
    common::{activity::Entry, ids::new_id},
    dashboard::{Project, Service},
    deploy::queue as deploys,
};

const COLORS: [&str; 8] = ["amber", "blue", "green", "violet", "pink", "teal", "red", "slate"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    name: String,
    description: Option<String>,
    color: Option<String>,
    group_services: Option<bool>,
}

impl Input {
    fn checked(call: &Call, i: usize) -> Result<Self> {
        let mut input: Self = call.arg(i)?;
        input.name = sized(&input.name, "name", 1, 60, "Enter a project name")?;
        input.description = Some(sized(input.description.as_deref().unwrap_or_default(), "description", 0, 300, "")?).filter(|d| !d.is_empty());
        if input.color.as_deref().is_some_and(|c| !COLORS.contains(&c)) {
            return Err(told("color: Choose one of the colors"));
        }
        Ok(input)
    }
}

pub async fn create(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsManage).await?;
    let input = Input::checked(call, 0)?;
    require_room(&call.app, &me.org.id, &json!({ "projects": 1 })).await?;
    let id = new_id();
    let color = input.color.unwrap_or_else(|| (*COLORS.choose(&mut rand::rng()).unwrap_or(&"blue")).to_owned());
    let mut tx = call.db().begin().await?;
    sqlx::query("insert into project (id, organization_id, name, description, color) values ($1, $2, $3, $4, $5)")
        .bind(&id)
        .bind(&me.org.id)
        .bind(&input.name)
        .bind(&input.description)
        .bind(color)
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into environment (id, project_id, name) values ($1, $2, 'production')").bind(new_id()).bind(&id).execute(&mut *tx).await?;
    tx.commit().await?;
    call.log(&me, Entry { project_id: Some(&id), action: "project.created", message: format!("Created project {}", input.name), ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

pub async fn update(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsManage).await?;
    let project = Project::open(call.db(), &me, &call.text(0)?).await?;
    let input = Input::checked(call, 1)?;
    sqlx::query("update project set name = $2, description = $3, color = coalesce($4, color), group_services = coalesce($5, group_services), updated_at = now() where id = $1")
        .bind(&project.id)
        .bind(input.name)
        .bind(input.description)
        .bind(input.color)
        .bind(input.group_services)
        .execute(call.db())
        .await?;
    Ok(Value::Null)
}

/// An environment's name: lower case, for addresses.
pub fn environment_name(name: &str) -> Result<String> {
    let name = name.trim().to_lowercase();
    let good = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let valid = (1..=31).contains(&name.len()) && name.bytes().next().is_some_and(good) && name.bytes().all(|b| good(b) || b == b'-');
    if valid { Ok(name) } else { Err(told("Use lowercase letters, numbers and dashes")) }
}

pub async fn create_environment(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsManage).await?;
    let project = Project::open(call.db(), &me, &call.text(0)?).await?;
    let name = environment_name(&call.text(1)?)?;
    let id = new_id();
    let made =
        sqlx::query("insert into environment (id, project_id, name) values ($1, $2, $3) on conflict do nothing").bind(&id).bind(&project.id).bind(name).execute(call.db()).await?;
    if made.rows_affected() == 0 {
        return Err(told("An environment with that name already exists."));
    }
    Ok(json!({ "id": id }))
}

/// The project of an environment, for a member who reaches it.
pub async fn project_of(call: &Call, me: &Member, environment_id: &str) -> Result<Project> {
    let project: Option<String> = sqlx::query_scalar("select project_id from environment where id = $1").bind(environment_id).fetch_optional(call.db()).await?;
    let project = project.ok_or_else(|| told("Environment not found."))?;
    Project::open(call.db(), me, &project).await.map_err(|_| told("Environment not found."))
}

#[derive(Deserialize)]
struct Place {
    x: f64,
    y: f64,
}

/// Remembers where services sit on the canvas (merged: only those that moved are sent).
pub async fn save_canvas(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let (environment_id, places): (String, HashMap<String, Place>) = (call.text(0)?, call.arg(1)?);
    let far = |n: f64| !n.is_finite() || n.abs() > 1e5;
    if places.values().any(|p| far(p.x) || far(p.y)) {
        return Err(told("That place is too far away"));
    }
    project_of(call, &me, &environment_id).await?;
    // Services, apps' copies on their other servers, and data that deleted ones left here.
    let known: Vec<String> = sqlx::query_scalar(
        "select id from service where environment_id = $1
         union all select 'copy:' || s.id || ':' || x from service s, jsonb_array_elements_text(coalesce(s.distribution->'extraServerIds', '[]')) x where s.environment_id = $1 and s.type = 'app'
         union all select 'kept:database:' || id from kept_database where environment_id = $1 and organization_id = $2
         union all select 'kept:volume:' || id from kept_volume where environment_id = $1 and organization_id = $2",
    )
    .bind(&environment_id)
    .bind(&me.org.id)
    .fetch_all(call.db())
    .await?;
    let known: HashSet<String> = known.into_iter().collect();
    let moved: Map<String, Value> =
        places.into_iter().filter(|(id, _)| known.contains(id)).map(|(id, p)| (id, json!({ "x": p.x.round() as i64, "y": p.y.round() as i64 }))).collect();
    if !moved.is_empty() {
        // Merged in one statement, so two people moving different services never undo each other.
        sqlx::query("update environment set canvas = jsonb_build_object('positions', coalesce(canvas->'positions', '{}'::jsonb) || $2) where id = $1")
            .bind(&environment_id)
            .bind(Value::Object(moved))
            .execute(call.db())
            .await?;
    }
    Ok(Value::Null)
}

/// Services go back to automatic places.
pub async fn reset_canvas(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let id = call.text(0)?;
    project_of(call, &me, &id).await?;
    sqlx::query("update environment set canvas = null where id = $1").bind(id).execute(call.db()).await?;
    Ok(Value::Null)
}

/* Deploy rules */

#[derive(Deserialize)]
struct Rules {
    approval: Approval,
    freeze: Freeze,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    enabled: bool,
    environment_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Freeze {
    now: Option<Now>,
    windows: Vec<Window>,
    timezone: String,
    environment_ids: Vec<String>,
}

#[derive(Deserialize)]
struct Now {
    until: Option<DateTime<Utc>>,
    reason: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Window {
    days: Vec<u8>,
    start: String,
    end: String,
}

fn is_time(t: &str) -> bool {
    t.len() == 5 && t.is_char_boundary(2) && t.as_bytes()[2] == b':' && t[..2].parse::<u8>().is_ok_and(|h| h < 24) && t[3..].parse::<u8>().is_ok_and(|m| m < 60) && !t.contains('+')
}

/// Which environments of a project wait for approval, and when its deploys are frozen.
pub async fn save_deploy_rules(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsManage).await?;
    let project = Project::open(call.db(), &me, &call.text(0)?).await?;
    let rules: Rules = call.arg(1)?;
    if !rules.freeze.windows.iter().all(|w| is_time(&w.start) && is_time(&w.end)) {
        return Err(told("Use a time like 22:00."));
    }
    if rules.freeze.windows.iter().any(|w| w.days.is_empty() || w.days.iter().any(|d| *d > 6)) {
        return Err(told("Choose at least one day for each window."));
    }
    if rules.freeze.timezone.parse::<chrono_tz::Tz>().is_err() {
        return Err(told("Pick a time zone from the list."));
    }
    let known: HashSet<String> = sqlx::query_scalar("select id from environment where project_id = $1").bind(&project.id).fetch_all(call.db()).await?.into_iter().collect();
    let saved = project.deploy_rules.as_ref().unwrap_or(&Value::Null);
    let only_known = |ids: Vec<String>| ids.into_iter().filter(|id| known.contains(id)).collect::<Vec<_>>();
    let sorted = |ids: &[String]| ids.iter().cloned().collect::<std::collections::BTreeSet<_>>();
    // Who may approve decides which deploys wait, as for a service's own approval.
    let before: Vec<String> = saved["approval"]["environmentIds"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    let environments = only_known(rules.approval.environment_ids);
    let same = (saved["approval"]["enabled"] == true) == rules.approval.enabled && sorted(&only_known(before)) == sorted(&environments);
    if !same {
        me.need(Permission::DeploysApprove)?;
    }
    let was = &saved["freeze"]["now"];
    let time = |t: DateTime<Utc>| t.to_rfc3339_opts(SecondsFormat::Millis, true);
    let now = match rules.freeze.now {
        // On since now, or still since it was turned on.
        Some(n) => json!({
            "since": was["since"].as_str().map_or_else(|| time(Utc::now()), str::to_owned),
            "until": n.until.map(time),
            "reason": Some(sized(n.reason.as_deref().unwrap_or_default(), "reason", 0, 200, "")?).filter(|r| !r.is_empty()),
        }),
        None => Value::Null,
    };
    let (is_frozen, was_frozen) = (!now.is_null(), !was.is_null());
    let next = json!({
        "approval": { "enabled": rules.approval.enabled, "environmentIds": environments },
        "freeze": { "now": now, "windows": rules.freeze.windows, "timezone": rules.freeze.timezone, "environmentIds": only_known(rules.freeze.environment_ids) },
    });
    sqlx::query("update project set deploy_rules = $2, updated_at = now() where id = $1").bind(&project.id).bind(next).execute(call.db()).await?;
    if is_frozen != was_frozen {
        let (action, message) =
            if is_frozen { ("deploys.frozen", format!("Froze deploys of {}", project.name)) } else { ("deploys.unfrozen", format!("Ended the deploy freeze of {}", project.name)) };
        call.log(&me, Entry { project_id: Some(&project.id), action, message, ..Entry::default() }).await;
    }
    Ok(Value::Null)
}

/// A deployment that waits for someone to approve it.
async fn waiting(call: &Call, me: &Member) -> Result<(String, Service)> {
    let row: Option<(String, String)> = sqlx::query_as("select service_id, status from deployment where id = $1").bind(call.text(0)?).fetch_optional(call.db()).await?;
    let (service, status) = row.ok_or_else(|| told("Deployment not found."))?;
    let service = Service::find(call.db(), me, &service).await?;
    if status == "waiting" { Ok((call.text(0)?, service)) } else { Err(told(OVER)) }
}

const OVER: &str = "This deployment is not waiting for approval anymore.";

/// Lets a deployment that waits go ahead. A freeze still holds it back.
pub async fn approve(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DeploysApprove).await?;
    let (id, service) = waiting(call, &me).await?;
    let rules: Option<Value> = sqlx::query_scalar("select deploy_rules from project where id = $1").bind(&service.project_id).fetch_one(call.db()).await?;
    if let Some((_, until)) = deploys::freeze(&rules.unwrap_or_default(), &service.environment_id, Utc::now()) {
        return Err(told(format!("Deploys are frozen {until}. Approve it once the freeze ends.")));
    }
    let done = sqlx::query("update deployment set status = 'queued', approved_by = $2, approved_at = now() where id = $1 and status = 'waiting'")
        .bind(&id)
        .bind(&me.user.id)
        .execute(call.db())
        .await?;
    if done.rows_affected() == 0 {
        return Err(told(OVER));
    }
    deploys::report_commit(call.db(), &id).await;
    deploys::start(call.db(), &service.id, &id, false).await?;
    call.log_on(&me, &service, "deploy.approved", format!("Approved a deployment of {}", service.name)).await;
    Ok(Value::Null)
}

/// Turns one down, with a reason or without.
pub async fn reject(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DeploysApprove).await?;
    let (id, service) = waiting(call, &me).await?;
    let why = call.arg::<Option<String>>(1)?.unwrap_or_default();
    let why = why.trim();
    if why.encode_utf16().count() > 500 {
        return Err(told("Keep the reason under 500 characters."));
    }
    let who = if me.user.name.is_empty() { &me.user.email } else { &me.user.name };
    let text = if why.is_empty() { format!("Rejected by {who}.") } else { format!("Rejected by {who}: {}.", why.trim_end_matches(|c: char| c == '.' || c.is_whitespace())) };
    sqlx::query("update deployment set status = 'cancelled', finished_at = now(), error = $2, logs = $2 || E'\n' where id = $1 and status = 'waiting'")
        .bind(&id)
        .bind(text)
        .execute(call.db())
        .await?;
    deploys::report_commit(call.db(), &id).await;
    call.log_on(&me, &service, "deploy.rejected", format!("Rejected a deployment of {}", service.name)).await;
    Ok(Value::Null)
}

/// A service's own rule: always wait, never wait, or follow the project (null). Only for those who approve
/// deploys, or a developer could take their service out of the rule.
pub async fn set_service_approval(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DeploysApprove).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    if service.is_database() {
        return Err(told("Database deploys never wait for approval."));
    }
    let mode: Option<String> = call.arg(1)?;
    let mode = mode.filter(|m| m == "always" || m == "never");
    sqlx::query("update service set deploy_approval = $2, updated_at = now() where id = $1").bind(&service.id).bind(&mode).execute(call.db()).await?;
    let name = &service.name;
    let message = match mode.as_deref() {
        Some("always") => format!("Made deploys of {name} wait for approval"),
        Some(_) => format!("Let deploys of {name} skip approval"),
        None => format!("Made deploys of {name} follow the project's approval rule"),
    };
    call.log(&me, Entry { project_id: Some(&service.project_id), target: Some(("service", &service.id)), action: "deploy.approval", message, ..Entry::default() }).await;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_times() {
        assert_eq!(environment_name(" Staging-2 ").unwrap(), "staging-2");
        assert!(["", "-a", "a_b", "ü", &"a".repeat(32)].iter().all(|n| environment_name(n).is_err()));
        assert!(is_time("22:00") && is_time("00:59"));
        assert!(["24:00", "2:00", "22:60", "22-00", "+1:00", "üü0", ""].iter().all(|t| !is_time(t)));
    }
}
