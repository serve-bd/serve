//! Making services and changing their settings

pub mod create;
pub mod rules;
pub mod servers;
mod settings;
pub mod whole;

pub use self::{
    create::{create_app, create_database, create_stack, generated, random_password, random_secret},
    settings::{new_webhook_secret, save_mounts, update},
};

use serde_json::Value;

use super::{Call, Result, told};
use crate::{
    access::session::Member,
    compose::{security, yaml},
    docker::registries::{self, Registry},
    git::{self, Login, clone},
};

/// What reaches the machine itself is for Root's admins, and for Root's own services.
fn host_only(me: &Member, what: &str) -> Result<()> {
    if me.is_instance_admin && me.is_root { Ok(()) } else { Err(told(format!("{what} is only available to admins of the Root organization, for its own services."))) }
}

/// A git login the organization has, for the repository's own server.
async fn check_login(call: &Call, me: &Member, id: Option<&str>, url: &str) -> Result<()> {
    let Some(id) = id.filter(|i| !i.is_empty()) else { return Ok(()) };
    let login = Login::of(&call.app, id, &me.org.id).await?.ok_or_else(|| told("Git credential not found."))?;
    if url.to_lowercase().starts_with("http") { clone::check_host(&login, url).map_err(|e| told(format!("{e:#}"))) } else { Ok(()) }
}

/// The first login of the organization that reaches a repository; None for a public one.
async fn login_with_access(call: &Call, me: &Member, repository: &str) -> Result<Option<String>> {
    let found = git::access::find(&call.app, &me.org.id, repository, None, &mut git::access::Listed::default()).await?.map_err(told)?;
    Ok(found.login.map(|(id, _)| id))
}

/// A saved registry an image is pulled with has to be the one it is in.
async fn check_registry(call: &Call, me: &Member, id: Option<&str>, image: &str) -> Result<()> {
    let Some(id) = id.filter(|i| !i.is_empty()) else { return Ok(()) };
    let r = Registry::find(call.db(), &me.org.id, id).await?.ok_or_else(|| told("That registry is not in this organization."))?;
    if registries::is_same_host(&registries::split(image).0, &r.host) {
        return Ok(());
    }
    Err(told(format!("{image} is not in {} ({}). Use an image from {}, or no registry.", r.name, r.host, r.host)))
}

/// Says where a compose file cannot be read.
fn check_yaml(content: &str) -> Result<()> {
    yaml::problem(content).map_or(Ok(()), |why| Err(told(format!("The compose file is not valid: {why}"))))
}

/// A compose file someone wrote: options that reach the machine are for Root only, and its names may not be
/// those of other services.
async fn check_stack(call: &Call, me: &Member, content: &str, environment_id: &str, own: Option<&str>) -> Result<()> {
    let issues = security::issues(content);
    if !issues.is_empty() && host_only(me, "").is_err() {
        let who = if me.is_root { "only admins of the Root organization may use" } else { "only services of the Root organization may use" };
        let first: Vec<&str> = issues.iter().take(3).map(String::as_str).collect();
        return Err(told(format!("This compose file uses options {who}: {}.", first.join("; "))));
    }
    check_stack_names(call, content, environment_id, own).await
}

/// The proxy would send another service's visitors to a container with its name.
async fn check_stack_names(call: &Call, content: &str, environment_id: &str, own: Option<&str>) -> Result<()> {
    let others: Vec<(String, Option<String>, bool)> =
        sqlx::query_as("select slug, hostname, environment_id = $1 from service where id is distinct from $2").bind(environment_id).bind(own).fetch_all(call.db()).await?;
    let slugs: Vec<&str> = others.iter().map(|(s, ..)| s.as_str()).collect();
    let hosts: Vec<&str> = others.iter().filter(|(_, _, here)| *here).filter_map(|(_, h, _)| h.as_deref()).filter(|h| !h.is_empty()).collect();
    let clashes = security::name_clashes(content, &slugs, &hosts);
    if clashes.is_empty() { Ok(()) } else { Err(told(format!("This compose file uses names of other services: {}.", clashes[..clashes.len().min(3)].join("; ")))) }
}

pub async fn is_name_taken(call: &Call, environment_id: &str, name: &str, except: Option<&str>) -> Result<bool> {
    Ok(crate::services::is_name_taken(call.db(), environment_id, name, except).await?)
}

pub async fn free_name(call: &Call, environment_id: &str, name: &str) -> Result<String> {
    Ok(crate::services::free_name(call.db(), environment_id, name).await?)
}

pub async fn free_slug(call: &Call, name: &str) -> Result<String> {
    Ok(crate::services::free_slug(call.db(), name).await?)
}

/// A kept password, or a new one sealed; none when it is empty.
fn password(call: &Call, typed: Option<&str>) -> Value {
    typed.filter(|p| !p.is_empty()).map_or(Value::Null, |p| call.app.cipher.encrypt(p).into())
}
