use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::FromRow;
use url::Url;

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{permissions::Permission, session::Member},
    common::{activity::Entry, ids::new_id},
    variables::secrets::{CREDENTIALS, Client, KINDS, needed},
};

#[derive(Deserialize)]
struct Input {
    name: String,
    kind: String,
    config: Map<String, Value>,
    /// Empty ones keep what is saved.
    credentials: Map<String, Value>,
    access: Access,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Access {
    project_ids: Vec<String>,
    environment_ids: Vec<String>,
}

#[derive(FromRow)]
struct Saved {
    id: String,
    name: String,
    kind: String,
    config: Value,
    credentials: String,
}

async fn saved(call: &Call, me: &Member, id: &str) -> Result<Saved> {
    sqlx::query_as("select id, name, kind, config, credentials from secret_provider where id = $1 and organization_id = $2")
        .bind(id)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?
        .ok_or_else(|| told("Secret manager not found."))
}

/// A manager as it is saved.
struct Checked {
    name: String,
    client: Client,
    access: Value,
}

fn address(config: &Value) -> String {
    config["url"].as_str().unwrap_or_default().trim().trim_end_matches('/').to_lowercase()
}

/// Drops empty values, checks what must be there, and fills credentials in from the saved ones. Those are
/// used only for the kind and address they were saved for, or they would be sent to another one.
async fn checked(call: &Call, me: &Member, input: Input, stored: Option<&Saved>) -> Result<Checked> {
    const TEXTS: [(&str, usize); 8] =
        [("url", 500), ("mount", 200), ("namespace", 200), ("projectId", 200), ("environment", 100), ("project", 200), ("config", 200), ("region", 40)];
    let name = input.name.trim().to_lowercase();
    let edge = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let is_name = (1..=40).contains(&name.len()) && name.bytes().all(|b| edge(b) || b == b'-') && !name.starts_with('-') && !name.ends_with('-');
    if !is_name {
        return Err(told("name: Use lowercase letters, digits and dashes, like prod-vault"));
    }
    if !KINDS.contains(&input.kind.as_str()) {
        return Err(told("kind: Choose a secret manager"));
    }
    let mut config = Map::new();
    for (key, max) in TEXTS {
        let value = sized(input.config.get(key).and_then(Value::as_str).unwrap_or_default(), key, 0, max, "")?;
        if !value.is_empty() {
            config.insert(key.into(), json!(value));
        }
    }
    if let Some(version) = input.config.get("kvVersion").and_then(Value::as_i64) {
        if !matches!(version, 1 | 2) {
            return Err(told("kvVersion: Choose version 1 or 2"));
        }
        config.insert("kvVersion".into(), json!(version));
    }
    let same = stored.filter(|s| s.kind == input.kind && address(&s.config) == address(&json!(config)));
    let mut credentials: Map<String, Value> = same.and_then(|s| call.app.cipher.decrypt(&s.credentials)).and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default();
    for key in CREDENTIALS {
        let value = sized(input.credentials.get(key).and_then(Value::as_str).unwrap_or_default(), key, 0, 8000, "")?;
        if !value.is_empty() {
            credentials.insert(key.into(), json!(value));
        }
    }
    for (key, label) in needed(&input.kind) {
        if !config.contains_key(*key) && !credentials.contains_key(*key) {
            return Err(told(format!("Enter the {label}.")));
        }
    }
    if let Some(url) = config.get("url").and_then(Value::as_str) {
        let url = Url::parse(url).map_err(|_| told("Enter the URL with http:// or https://."))?;
        match url.scheme() {
            "https" => {}
            // Tokens go over the network: plain HTTP is for Root only, on its own network.
            "http" if me.is_root => {}
            "http" => return Err(told("Use an https:// URL, so the token is never sent in the clear.")),
            _ => return Err(told("The URL must start with http:// or https://.")),
        }
        config.insert("url".into(), json!(url.as_str().trim_end_matches('/')));
    }
    // Only this organization's projects and their environments.
    let projects: Vec<String> =
        sqlx::query_scalar("select id from project where organization_id = $1 and id = any($2)").bind(&me.org.id).bind(input.access.project_ids).fetch_all(call.db()).await?;
    let environments: Vec<String> = sqlx::query_scalar("select id from environment where project_id = any($1) and id = any($2)")
        .bind(&projects)
        .bind(input.access.environment_ids)
        .fetch_all(call.db())
        .await?;
    Ok(Checked { name, client: Client { kind: input.kind, config, credentials, private: me.is_root }, access: json!({ "projectIds": projects, "environmentIds": environments }) })
}

async fn write(call: &Call, me: &Member, id: &str, p: &Checked) -> Result<()> {
    let taken =
        sqlx::query("select from secret_provider where organization_id = $1 and name = $2 and id <> $3").bind(&me.org.id).bind(&p.name).bind(id).fetch_optional(call.db()).await?;
    if taken.is_some() {
        return Err(told(format!("A secret manager named {} exists already.", p.name)));
    }
    sqlx::query(
        "insert into secret_provider (id, organization_id, name, kind, config, credentials, access) values ($1, $2, $3, $4, $5, $6, $7)
         on conflict (id) do update set name = excluded.name, kind = excluded.kind, config = excluded.config, credentials = excluded.credentials, access = excluded.access, updated_at = now()",
    )
    .bind(id)
    .bind(&me.org.id)
    .bind(&p.name)
    .bind(&p.client.kind)
    .bind(json!(p.client.config))
    .bind(call.app.cipher.encrypt(&json!(p.client.credentials).to_string()))
    .bind(&p.access)
    .execute(call.db())
    .await?;
    Ok(())
}

pub async fn create(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let p = checked(call, &me, call.arg(0)?, None).await?;
    let id = new_id();
    write(call, &me, &id, &p).await?;
    call.log(&me, Entry { action: "secret_provider.created", message: format!("Added secret manager {}", p.name), ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

pub async fn update(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let saved = saved(call, &me, &call.text(0)?).await?;
    let p = checked(call, &me, call.arg(1)?, Some(&saved)).await?;
    write(call, &me, &saved.id, &p).await?;
    call.log(&me, Entry { action: "secret_provider.updated", message: format!("Updated secret manager {}", p.name), ..Entry::default() }).await;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let saved = saved(call, &me, &call.text(0)?).await?;
    sqlx::query("delete from secret_provider where id = $1").bind(&saved.id).execute(call.db()).await?;
    call.log(&me, Entry { action: "secret_provider.deleted", message: format!("Removed secret manager {}", saved.name), ..Entry::default() }).await;
    Ok(Value::Null)
}

/// Tries what is in the form; the id of a saved one fills in its credentials.
pub async fn test(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let id: Option<String> = call.arg(1)?;
    let saved = if let Some(id) = &id { Some(saved(call, &me, id).await?) } else { None };
    let p = checked(call, &me, call.arg(0)?, saved.as_ref()).await?;
    let message = p.client.test().await.map_err(|e| told(format!("{e:#}")))?;
    Ok(json!({ "message": message }))
}
