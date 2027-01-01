//! Organizations and what each may use.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;

use super::{Call, Done, Failure, Result, account::context, sized, told};
use crate::{
    access::{auth::is_instance_admin, limits::LIMITS, permissions::Permission},
    common::{
        activity::{self, Entry},
        ids::{new_id, slugify},
        settings,
    },
    dashboard::number,
    sign_in,
};

/// Opens another organization the person is in.
pub async fn switch(call: &Call) -> Done {
    let (session, user) = signed_in(call).await?;
    let id = call.text(0)?;
    let changed = sqlx::query("update session set active_organization_id = $2 where id = $1 and exists (select from member where organization_id = $2 and user_id = $3)")
        .bind(session.id)
        .bind(id)
        .bind(user.id)
        .execute(call.db())
        .await?;
    if changed.rows_affected() == 0 { Err(told("You are not a member of that organization.")) } else { Ok(Value::Null) }
}

/// The signed-in person, with or without an organization.
pub async fn signed_in(call: &Call) -> Result<(sign_in::Session, sign_in::User)> {
    context(call).await?.signed_in().await?.ok_or_else(|| Failure::Go("/login".into()))
}

pub async fn create(call: &Call) -> Done {
    let (session, user) = signed_in(call).await?;
    let name = sized(&call.text(0)?, "", 2, 60, "Use at least 2 characters")?;
    let anyone = settings::is_on(call.db(), "allowOrganizationCreation").await?;
    if !anyone && !is_instance_admin(call.db(), &user.id).await? {
        return Err(told("Only Root organization admins can create organizations on this server."));
    }
    let (id, slug) = (new_id(), free_slug(call, &name).await?);
    let mut tx = call.db().begin().await?;
    sqlx::query("insert into organization (id, name, slug) values ($1, $2, $3)").bind(&id).bind(&name).bind(slug).execute(&mut *tx).await?;
    sqlx::query("insert into member (id, organization_id, user_id, role) values ($1, $2, $3, 'owner')").bind(new_id()).bind(&id).bind(&user.id).execute(&mut *tx).await?;
    sqlx::query("update session set active_organization_id = $2 where id = $1").bind(session.id).bind(&id).execute(&mut *tx).await?;
    tx.commit().await?;
    let entry = Entry { user_id: Some(&user.id), organization_id: Some(&id), action: "org.created", message: format!("Created organization {name}"), ..Entry::default() };
    activity::log(call.db(), entry).await;
    Ok(json!({ "id": id }))
}

/// An address for a new organization that is not taken.
pub async fn free_slug(call: &Call, name: &str) -> Result<String> {
    let base = slugify(name, 32);
    let taken: Vec<String> = sqlx::query_scalar("select slug from organization where slug = $1 or slug like $1 || '-%'").bind(&base).fetch_all(call.db()).await?;
    let free = std::iter::once(base.clone()).chain((2..=50).map(|i| format!("{base}-{i}"))).find(|s| !taken.contains(s));
    Ok(free.unwrap_or_else(|| format!("{base}-{}", &new_id()[..6])))
}

#[derive(Deserialize)]
struct Look {
    name: String,
    logo: Option<String>,
}

pub async fn update(call: &Call) -> Done {
    let me = call.member_who_can(Permission::MembersManage).await?;
    let input: Look = call.arg(0)?;
    let name = sized(&input.name, "name", 2, 60, "Use at least 2 characters")?;
    let logo = input.logo.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty());
    if logo.as_deref().is_some_and(|l| l.len() > 2000 || !Url::parse(l).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))) {
        return Err(told("Use an http(s) address."));
    }
    sqlx::query("update organization set name = $2, logo = $3 where id = $1").bind(&me.org.id).bind(name).bind(logo).execute(call.db()).await?;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = call.member().await?;
    if me.role_id != "owner" {
        return Err(told("Only the owner can delete an organization."));
    }
    if me.is_root {
        return Err(told("The Root organization manages this server and cannot be deleted."));
    }
    let id = &me.org.id;
    let mut tx = call.db().begin().await?;
    // The lock projects, servers and networks take when they are made: nothing is added between the checks and the delete.
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve-org:' || $1))").bind(id).execute(&mut *tx).await?;
    for (left, message) in [
        ("select from project where organization_id = $1", "Delete all projects in this organization first."),
        ("select from server where owner_organization_id = $1", "Remove this organization's servers first."),
        ("select from private_network where organization_id = $1", "Delete this organization's private networks first."),
        ("select from status_page where organization_id = $1 and domain is not null", "Delete this organization's status pages with a domain first."),
    ] {
        if sqlx::query(left).bind(id).fetch_optional(&mut *tx).await?.is_some() {
            return Err(told(message));
        }
    }
    sqlx::query("delete from private_key where organization_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("delete from organization where id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Value::Null)
}

/* Limits */

/// Only known limits, as numbers that make sense.
fn normalized(input: &Value) -> Value {
    let hundredths = |n: f64| number((n * 100.0).round() / 100.0);
    let mut out = Map::new();
    for (key, _, _, parts) in LIMITS {
        if let Some(n) = input[key].as_f64().filter(|n| *n >= 0.0) {
            out.insert(key.into(), if parts { hundredths(n) } else { number(n.round()) });
        }
    }
    if let Some(n) = input["defaultCpu"].as_f64().filter(|n| *n > 0.0) {
        out.insert("defaultCpu".into(), hundredths(n));
    }
    if let Some(n) = input["defaultMemory"].as_f64().filter(|n| *n > 0.0) {
        out.insert("defaultMemory".into(), number(n.round()));
    }
    if let Some(servers) = input["allowedServers"].as_array() {
        let mut ids: Vec<&str> = Vec::new();
        for id in servers.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        out.insert("allowedServers".into(), json!(ids));
    }
    out.into()
}

/// Sets an organization's own limits; null follows the instance's again.
pub async fn save_limits(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let (id, limits): (String, Value) = (call.text(0)?, call.arg(1)?);
    let name: Option<String> = sqlx::query_scalar("select name from organization where id = $1").bind(&id).fetch_optional(call.db()).await?;
    let name = name.ok_or_else(|| told("Organization not found."))?;
    let own = !limits.is_null();
    sqlx::query(
        "insert into organization_limit (organization_id, custom, limits) values ($1, $2, $3)
         on conflict (organization_id) do update set custom = excluded.custom, limits = excluded.limits, notified = '{}', updated_at = now()",
    )
    .bind(id)
    .bind(own)
    .bind(normalized(&limits))
    .execute(call.db())
    .await?;
    let message = if own { format!("Changed the limits of {name}") } else { format!("{name} follows the default limits again") };
    call.log(&me, Entry { action: "org.limits", message, ..Entry::default() }).await;
    Ok(Value::Null)
}

/// For every organization without its own.
pub async fn save_default_limits(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    settings::save(call.db(), "defaultOrgLimits", Some(&normalized(&call.arg(0)?))).await?;
    call.log(&me, Entry { action: "org.limits", message: "Changed the default organization limits".into(), ..Entry::default() }).await;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits() {
        let saved = normalized(&json!({ "projects": 2.4, "cpu": 1.005, "memory": -1, "defaultCpu": 0, "allowedServers": ["a", "a", "", 3], "other": 1 }));
        assert_eq!(saved, json!({ "projects": 2, "cpu": 1, "allowedServers": ["a"] }));
    }
}
