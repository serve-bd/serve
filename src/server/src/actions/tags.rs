use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Failure, Result, told};
use crate::{
    access::{permissions::Permission, session::Member},
    common::ids::new_id,
    dashboard::Service,
};

const COLORS: [&str; 6] = ["gray", "red", "orange", "green", "blue", "purple"];

/// The secret in a tag's deploy hook.
fn secret() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>())
}

/// A tag's name as typed, checked.
fn checked(name: &str) -> Result<String> {
    let name = name.trim();
    let good = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let valid = name.len() <= 40 && name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(good);
    if valid { Ok(name.to_owned()) } else { Err(told(format!("\"{name}\" is not a valid tag: use up to 40 letters, numbers, dots, dashes or underscores."))) }
}

fn color(value: Option<String>) -> Result<Option<String>> {
    match value {
        Some(c) if !COLORS.contains(&c.as_str()) => Err(told("color: Choose one of the colors")),
        color => Ok(color),
    }
}

/// Tags and their deploy hooks span every project: only members who manage services and reach every
/// project change them or see a hook (which deploys all of a tag's services).
async fn manager(call: &Call) -> Result<Member> {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    if me.project_ids.is_some() {
        return Err(told("Tags span every project: only members with access to all projects manage them."));
    }
    Ok(me)
}

/// A clash with another tag of the organization, said plainly.
fn taken(name: &str) -> impl Fn(sqlx::Error) -> Failure {
    move |e| match e.as_database_error() {
        Some(d) if d.is_unique_violation() => told(format!("There is a tag {name} already.")),
        _ => e.into(),
    }
}

#[derive(Deserialize)]
struct Input {
    name: Option<String>,
    color: Option<String>,
}

pub async fn create(call: &Call) -> Done {
    let me = manager(call).await?;
    let input: Input = call.arg(0)?;
    let name = checked(input.name.as_deref().unwrap_or_default())?;
    let color = color(input.color)?.unwrap_or_else(|| "gray".into());
    let id = new_id();
    sqlx::query("insert into tag (id, organization_id, name, color, deploy_secret) values ($1, $2, $3, $4, $5)")
        .bind(&id)
        .bind(&me.org.id)
        .bind(&name)
        .bind(color)
        .bind(secret())
        .execute(call.db())
        .await
        .map_err(taken(&name))?;
    Ok(json!({ "id": id }))
}

pub async fn update(call: &Call) -> Done {
    let me = manager(call).await?;
    let (id, input): (String, Input) = (call.text(0)?, call.arg(1)?);
    let name = input.name.as_deref().map(checked).transpose()?;
    let changed = sqlx::query("update tag set name = coalesce($3, name), color = coalesce($4, color) where id = $1 and organization_id = $2")
        .bind(id)
        .bind(&me.org.id)
        .bind(&name)
        .bind(color(input.color)?)
        .execute(call.db())
        .await
        .map_err(taken(name.as_deref().unwrap_or_default()))?;
    found(changed.rows_affected())
}

fn found(rows: u64) -> Done {
    if rows == 0 { Err(told("Tag not found.")) } else { Ok(Value::Null) }
}

/// The tag goes from every service; the services stay.
pub async fn delete(call: &Call) -> Done {
    let me = manager(call).await?;
    let gone = sqlx::query("delete from tag where id = $1 and organization_id = $2").bind(call.text(0)?).bind(&me.org.id).execute(call.db()).await?;
    found(gone.rows_affected())
}

/// A new secret for the tag's deploy hook: the old address stops working.
pub async fn rotate_hook(call: &Call) -> Done {
    let me = manager(call).await?;
    let changed =
        sqlx::query("update tag set deploy_secret = $3 where id = $1 and organization_id = $2").bind(call.text(0)?).bind(&me.org.id).bind(secret()).execute(call.db()).await?;
    found(changed.rows_affected())
}

/// The tags of a service, by name; new names become tags of the organization.
pub async fn save_of_service(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let (id, names): (String, Vec<String>) = (call.text(0)?, call.arg(1)?);
    if names.len() > 50 {
        return Err(told("Use at most 50 tags"));
    }
    let service = Service::find(call.db(), &me, &id).await?;
    if service.parent_service_id.is_some() {
        return Err(told("Previews follow their app: tag the app."));
    }
    // Written twice in different ways, the last one counts.
    let mut wanted: IndexMap<String, String> = IndexMap::new();
    for name in &names {
        let name = checked(name)?;
        wanted.insert(name.to_lowercase(), name);
    }
    let mut tx = call.db().begin().await?;
    for name in wanted.values() {
        sqlx::query("insert into tag (id, organization_id, name, deploy_secret) values ($1, $2, $3, $4) on conflict do nothing")
            .bind(new_id())
            .bind(&me.org.id)
            .bind(name)
            .bind(secret())
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("delete from service_tag where service_id = $1").bind(&service.id).execute(&mut *tx).await?;
    sqlx::query("insert into service_tag (service_id, tag_id) select $1, id from tag where organization_id = $2 and lower(name) = any($3)")
        .bind(&service.id)
        .bind(&me.org.id)
        .bind(wanted.into_keys().collect::<Vec<_>>())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(["a", "A.b_c-1", &"x".repeat(40)].iter().all(|n| checked(n).is_ok()));
        assert!(["", "-a", "a b", "ü", &"x".repeat(41)].iter().all(|n| checked(n).is_err()));
        assert!(color(Some("pink".into())).is_err() && color(None).is_ok());
    }
}
