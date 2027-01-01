//! Saved registries and the image picker.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{permissions::Permission, session::Member},
    common::{activity::Entry, net},
    docker,
    docker::registries::{self, Registry, host, login_address},
    images,
};

#[derive(Deserialize)]
struct Input {
    kind: String,
    name: String,
    #[serde(default)]
    host: String,
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    namespace: String,
}

/// A registry as it is saved, without its password.
struct Checked {
    kind: String,
    name: String,
    host: String,
    username: String,
    namespace: Option<String>,
}

fn checked(input: &Input) -> Result<Checked> {
    let own = match input.kind.as_str() {
        "dockerhub" => "docker.io",
        "ghcr" => "ghcr.io",
        "gitlab" => "registry.gitlab.com",
        "generic" => "",
        _ => return Err(told("kind: Choose a registry")),
    };
    let name = sized(&input.name, "name", 1, 60, "Enter a name")?;
    let username = sized(&input.username, "username", 1, 200, "Enter the registry username.")?;
    let typed = if input.host.trim().is_empty() { own } else { &input.host };
    let host = host(typed).ok_or_else(|| told("Enter a registry host like registry.example.com or registry.example.com:5000."))?;
    let namespace = sized(&input.namespace, "namespace", 0, 200, "")?.trim_matches('/').to_lowercase();
    Ok(Checked { kind: input.kind.clone(), name, host, username, namespace: Some(namespace).filter(|n| !n.is_empty()) })
}

/// Only Root may use a registry on this server's own network; then the login is tried.
async fn try_login(me: &Member, host: &str, username: &str, password: &str) -> Result<()> {
    if !me.is_root && net::host_is_private(host.split(':').next().unwrap_or(host)).await {
        return Err(told("That registry is on a private network or does not resolve."));
    }
    let login =
        bollard::auth::DockerCredentials { username: Some(username.into()), password: Some(password.into()), serveraddress: Some(login_address(host)), ..Default::default() };
    docker::check_login(&login).await.map_err(|e| told(format!("{e:#}")))
}

async fn registry(call: &Call, me: &Member, id: &str) -> Result<Registry> {
    Registry::find(call.db(), &me.org.id, id).await?.ok_or_else(|| told("Registry not found."))
}

pub async fn add(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let input: Input = call.arg(0)?;
    let r = checked(&input)?;
    if input.password.is_empty() {
        return Err(told("Enter a password or access token."));
    }
    try_login(&me, &r.host, &r.username, &input.password).await?;
    let id = crate::common::ids::new_id();
    sqlx::query("insert into container_registry (id, organization_id, kind, name, host, username, password, namespace) values ($1, $2, $3, $4, $5, $6, $7, $8)")
        .bind(&id)
        .bind(&me.org.id)
        .bind(&r.kind)
        .bind(&r.name)
        .bind(&r.host)
        .bind(&r.username)
        .bind(call.app.cipher.encrypt(&input.password))
        .bind(&r.namespace)
        .execute(call.db())
        .await?;
    let message = format!("Added the registry {} ({})", r.name, r.host);
    call.log(&me, Entry { target: Some(("registry", &id)), action: "registry.added", message, ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

pub async fn update(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let row = registry(call, &me, &call.text(0)?).await?;
    let input: Input = call.arg(1)?;
    let r = checked(&input)?;
    // A saved password goes to its own registry only.
    if input.password.is_empty() && r.host != row.host {
        return Err(told("Enter the password again: the host changed."));
    }
    let password = if input.password.is_empty() { row.login(&call.app).map_err(|e| told(e.to_string()))?.password } else { input.password };
    try_login(&me, &r.host, &r.username, &password).await?;
    sqlx::query("update container_registry set kind = $2, name = $3, host = $4, username = $5, password = $6, namespace = $7 where id = $1")
        .bind(&row.id)
        .bind(&r.kind)
        .bind(&r.name)
        .bind(&r.host)
        .bind(&r.username)
        .bind(call.app.cipher.encrypt(&password))
        .bind(&r.namespace)
        .execute(call.db())
        .await?;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let row = registry(call, &me, &call.text(0)?).await?;
    let users: Vec<String> =
        sqlx::query_scalar("select name from service where distribution->>'registryId' = $1 or source->>'registryId' = $1").bind(&row.id).fetch_all(call.db()).await?;
    if !users.is_empty() {
        let verb = if users.len() == 1 { "uses" } else { "use" };
        return Err(told(format!("{} {verb} this registry. Choose another one in their settings first.", users.join(", "))));
    }
    sqlx::query("delete from container_registry where id = $1").bind(&row.id).execute(call.db()).await?;
    let message = format!("Removed the registry {}", row.name);
    call.log(&me, Entry { target: Some(("registry", &row.id)), action: "registry.removed", message, ..Entry::default() }).await;
    Ok(Value::Null)
}

pub async fn test(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let row = registry(call, &me, &call.text(0)?).await?;
    let login = row.credentials(&call.app).map_err(|e| told(e.to_string()))?;
    docker::check_login(&login).await.map_err(|e| told(format!("{e:#}")))?;
    Ok(Value::Null)
}

/// The images of a saved registry.
pub async fn browse(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let row = registry(call, &me, &call.text(0)?).await?;
    registries::images(&call.app, &row, me.is_root).await.map_err(|e| told(format!("Could not list the images of {}: {e:#}", row.name)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Of {
    registry_id: Option<String>,
    image: String,
}

/// The tags of an image, newest first.
pub async fn tags(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let input: Of = call.arg(0)?;
    let image = sized(&input.image, "image", 1, 300, "Enter an image")?;
    let row = match input.registry_id.filter(|id| !id.is_empty()) {
        Some(id) => Some(registry(call, &me, &id).await?),
        None => None,
    };
    let tags = registries::tags(&call.app, row.as_ref(), &image, me.is_root).await.map_err(|e| told(format!("Could not list the tags: {e:#}")))?;
    Ok(json!({ "tags": tags }))
}

/// The versions a template's app can be made with, its own first. Null: nothing to choose.
pub async fn template_versions(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let id = sized(&call.text(0)?, "", 1, 100, "Choose a template")?;
    let (compose, service) = if let Some(own) = id.strip_prefix("custom:") {
        let row: Option<(String, Option<String>)> = sqlx::query_as("select compose, expose_service from custom_template where id = $1 and organization_id = $2")
            .bind(own)
            .bind(&me.org.id)
            .fetch_optional(call.db())
            .await?;
        let Some(row) = row else { return Ok(Value::Null) };
        row
    } else {
        let Some(t) = call.app.templates.get(&id).await else { return Ok(Value::Null) };
        (t.compose, Some(t.expose.service).filter(|s| !s.is_empty()))
    };
    let Some(main) = images::main_image(&compose, service.as_deref()) else { return Ok(Value::Null) };
    let mut lists = Vec::new();
    for part in &main.refs {
        let name = part.strip_suffix(&format!(":{}", main.tag)).unwrap_or(part);
        match registries::tags(&call.app, None, name, me.is_root).await {
            Ok(tags) => lists.push(tags.into_iter().map(|t| t.name).collect::<Vec<_>>()),
            // The registry does not answer: the template's own version still works.
            Err(_) => return Ok(json!({ "image": main.image, "versions": [main.tag] })),
        }
    }
    // Only versions every part of the app has.
    let first = lists.first().cloned().unwrap_or_default();
    let all: Vec<String> = first.into_iter().filter(|t| lists.iter().all(|l| l.contains(t))).collect();
    Ok(json!({ "image": main.image, "versions": images::choices(&main.tag, &all) }))
}
