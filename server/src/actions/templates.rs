//! Templates of an organization's own, and the built-in list.

use std::{collections::HashSet, time::Duration};

use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;

use super::{Call, Done, Result, sized, told, whole};
use crate::{
    access::{permissions::Permission, session::Member},
    common::{activity::Entry, ids::new_id, net},
    compose,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    name: String,
    #[serde(default)]
    description: String,
    category: Option<String>,
    icon_url: Option<String>,
    compose: String,
    vars: Vec<Map<String, Value>>,
    expose_service: Option<String>,
    expose_port: Option<i64>,
}

/// A variable with only what a template knows, checked.
fn checked_var(i: usize, var: &Map<String, Value>) -> Result<Value> {
    let bad = |field: &str, why: &str| Err(told(format!("vars.{i}.{field}: {why}")));
    let text = |key: &str| var.get(key).and_then(Value::as_str);
    let key = text("key").unwrap_or_default().trim();
    if !key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return bad("key", "Variable names use letters, numbers and underscores");
    }
    let mut out = Map::from_iter([("key".to_owned(), json!(key))]);
    if let Some(kind) = text("generate") {
        if !matches!(kind, "password" | "strongPassword" | "secret" | "hex32" | "hex16" | "base64key") {
            return bad("generate", "Choose how the value is made");
        }
        out.insert("generate".into(), json!(kind));
    }
    if let Some(prefix) = text("prefix") {
        if !(1..=16).contains(&prefix.len()) || !prefix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            return bad("prefix", "Use up to 16 letters, numbers, dashes or underscores");
        }
        out.insert("prefix".into(), json!(prefix));
    }
    if let Some(value) = text("value") {
        if value.encode_utf16().count() > 4000 {
            return bad("value", "Use at most 4000 characters");
        }
        out.insert("value".into(), json!(value));
    }
    for flag in ["publicUrl", "publicHost"] {
        if let Some(on) = var.get(flag).and_then(Value::as_bool) {
            out.insert(flag.into(), json!(on));
        }
    }
    if let Some(label) = text("label") {
        out.insert("label".into(), json!(sized(label, &format!("vars.{i}.label"), 0, 60, "")?));
    }
    Ok(Value::Object(out))
}

/// Whether the file can be used: templates are deployed in their own organization, so host options are
/// for Root only.
fn check_file(me: &Member, input: &Input, keys: &[&str]) -> Result<()> {
    let file = compose::yaml::parse_any(&input.compose).map_err(|e| told(format!("The compose file is not valid: {e}")))?;
    let services: Vec<&String> = file.get("services").and_then(Value::as_object).map(|s| s.keys().collect()).unwrap_or_default();
    if services.is_empty() {
        return Err(told("The compose file is not valid: it has no services."));
    }
    let issues = compose::security::issues(&input.compose);
    if !issues.is_empty() && !(me.is_instance_admin && me.is_root) {
        let who = if me.is_root { "only admins of the Root organization may use" } else { "only services of the Root organization may use" };
        return Err(told(format!("This compose file uses options {who}: {}.", issues[..issues.len().min(3)].join("; "))));
    }
    if let Some(service) = input.expose_service.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !services.iter().any(|s| *s == service) {
            return Err(told(format!("The compose file has no service named {service}.")));
        }
        if input.expose_port.is_none() {
            return Err(told("Enter the port the exposed service listens on."));
        }
    }
    let mut seen = HashSet::new();
    if let Some(twice) = keys.iter().find(|k| !seen.insert(**k)) {
        return Err(told(format!("{twice} is listed twice.")));
    }
    let missing: Vec<String> = compose::variables(&input.compose).into_iter().filter(|v| !v.has_default && !seen.contains(v.name.as_str())).map(|v| v.name).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let them = if missing.len() == 1 { "it" } else { "them" };
    Err(told(format!("Add {} to the variables, or give {them} a default in the file.", missing.join(", "))))
}

/// Saves a template; null makes a new one.
pub async fn save(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let (id, input): (Option<String>, Input) = (call.arg(0)?, call.arg(1)?);
    let name = sized(&input.name, "name", 1, 60, "Enter a name")?;
    let description = sized(&input.description, "description", 0, 200, "")?;
    let category = sized(input.category.as_deref().unwrap_or("Custom"), "category", 1, 40, "Enter a category")?;
    let icon = input.icon_url.as_deref().filter(|u| !u.is_empty());
    if icon.is_some_and(|u| !Url::parse(u).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))) {
        return Err(told("iconUrl: Use an http(s) image URL"));
    }
    if input.compose.is_empty() {
        return Err(told("compose: Paste a compose file"));
    }
    if input.compose.len() > 200_000 || input.vars.len() > 100 {
        return Err(told("compose: The template is too large"));
    }
    let port = input.expose_port.map(|p| whole(p, "exposePort", 1, 65535)).transpose()?;
    let vars = input.vars.iter().enumerate().map(|(i, v)| checked_var(i, v)).collect::<Result<Vec<_>>>()?;
    check_file(&me, &input, &vars.iter().filter_map(|v| v["key"].as_str()).collect::<Vec<_>>())?;
    let service = input.expose_service.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let is_new = id.is_none();
    let id = id.unwrap_or_else(new_id);
    let query = if is_new {
        "insert into custom_template (id, organization_id, name, description, category, icon_url, compose, vars, expose_service, expose_port, created_by)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
    } else {
        "update custom_template set name = $3, description = $4, category = $5, icon_url = $6, compose = $7, vars = $8, expose_service = $9, expose_port = $10, updated_at = now()
         where id = $1 and organization_id = $2 and ($11 <> '')"
    };
    let done = sqlx::query(query)
        .bind(&id)
        .bind(&me.org.id)
        .bind(&name)
        .bind(description)
        .bind(category)
        .bind(icon)
        .bind(&input.compose)
        .bind(json!(vars))
        .bind(service)
        .bind(port.filter(|_| service.is_some()).and_then(|p| i32::try_from(p).ok()))
        .bind(&me.user.id)
        .execute(call.db())
        .await?;
    if done.rows_affected() == 0 {
        return Err(told("Template not found."));
    }
    let (action, message) = if is_new { ("template.create", format!("Added template {name}")) } else { ("template.update", format!("Updated template {name}")) };
    call.log(&me, Entry { action, message, ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

pub async fn delete(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let name: Option<String> = sqlx::query_scalar("delete from custom_template where id = $1 and organization_id = $2 returning name")
        .bind(call.text(0)?)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    let name = name.ok_or_else(|| told("Template not found."))?;
    call.log(&me, Entry { action: "template.delete", message: format!("Deleted template {name}"), ..Entry::default() }).await;
    Ok(Value::Null)
}

/// Fetches a compose file from a public address, like a "raw" link or a page of GitHub.
pub async fn import(call: &Call) -> Done {
    const LIMIT: usize = 256 * 1024;
    call.member_who_can(Permission::IntegrationsManage).await?;
    let typed = call.text(0)?;
    let url = Url::parse(typed.trim()).map_err(|_| told("Enter a full URL like https://raw.githubusercontent.com/owner/repo/main/compose.yml"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(told("Only http and https URLs can be imported."));
    }
    let host = url.host_str().unwrap_or_default();
    if net::addresses(host).await.map_or(true, |a| a.is_empty()) {
        return Err(told(format!("{host} does not resolve.")));
    }
    if net::host_is_private(host).await {
        return Err(told("That address points at a private network and cannot be imported."));
    }
    let parts: Vec<&str> = url.path().trim_start_matches('/').splitn(4, '/').collect();
    let raw = match parts[..] {
        [owner, repository, "blob", file] if host == "github.com" => format!("https://raw.githubusercontent.com/{owner}/{repository}/{file}"),
        _ => url.to_string(),
    };
    let res = net::get(&raw, HeaderMap::new(), 3, Duration::from_secs(8)).await.map_err(|e| told(format!("Could not fetch the file: {e:#}")))?;
    if !res.status().is_success() {
        return Err(told(format!("The server answered {}.", res.status().as_u16())));
    }
    let bytes = net::read(res, LIMIT)
        .await
        .map_err(|e| told(if e.to_string().contains("larger") { "The file is larger than 256 KB.".into() } else { format!("Could not fetch the file: {e:#}") }))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    match compose::yaml::parse_any(&text) {
        Ok(file) if file.get("services").is_some_and(Value::is_object) => Ok(json!(text)),
        Ok(_) => Err(told("That file is not a compose file: it has no services.")),
        Err(e) => Err(told(format!("That file is not a compose file: {e}"))),
    }
}

/// Loads the built-in list from GitHub now.
pub async fn reload(call: &Call) -> Done {
    call.member_who_can(Permission::ServicesManage).await?;
    let count = call.app.templates.reload().await.map_err(|e| told(format!("Could not load the templates: {e:#}")))?;
    Ok(json!({ "count": count }))
}
