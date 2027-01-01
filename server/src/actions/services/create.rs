//! New services.

use std::sync::LazyLock;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rand::RngCore;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::FromRow;

use super::{
    super::{
        Call, Done, Result,
        domains::add_generated,
        given, given_text, told,
        variables::{self, Row},
    },
    check_login, check_registry, check_stack, check_stack_names, check_yaml, free_name, free_slug, host_only, login_with_access, password,
    rules::{self, default_build, default_runtime},
};
use crate::{
    access::{limits, permissions::Permission, session::Member},
    common::{
        activity::Entry,
        ids::{new_id, random_of},
    },
    databases::engines::engine,
    deploy::queue::{self as deploys, New},
    docker, domains,
    git::webhooks,
    images, servers,
};

#[derive(Deserialize)]
struct Pair {
    key: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    project_id: String,
    environment_id: String,
    name: String,
    server_id: Option<String>,
    #[serde(default)]
    deploy: bool,
}

/// Where a service goes, and a member who may make it there.
async fn place(call: &Call) -> Result<(Member, Place)> {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let mut p: Place = call.arg(0)?;
    p.name = rules::name(&p.name)?;
    let project: bool =
        sqlx::query_scalar("select exists (select 1 from project where id = $1 and organization_id = $2)").bind(&p.project_id).bind(&me.org.id).fetch_one(call.db()).await?;
    if !project || !me.can_access_project(&p.project_id) {
        return Err(told("Project not found."));
    }
    let environment: bool =
        sqlx::query_scalar("select exists (select 1 from environment where id = $1 and project_id = $2)").bind(&p.environment_id).bind(&p.project_id).fetch_one(call.db()).await?;
    if !environment {
        return Err(told("Environment not found."));
    }
    Ok((me, p))
}

async fn server(call: &Call, me: &Member, id: Option<&str>) -> Result<servers::Row> {
    servers::for_deploys(&call.app, id, &me.org.id).await?.map_err(told)
}

pub fn random_secret(bytes: usize) -> String {
    let mut out = vec![0; bytes];
    rand::rng().fill_bytes(&mut out);
    URL_SAFE_NO_PAD.encode(out)
}

/// A password without characters that break an address, or that look like another.
pub fn random_password(length: usize) -> String {
    random_of(b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789", length)
}

struct Fresh<'a> {
    kind: &'a str,
    icon: Option<&'a str>,
    source: Option<Value>,
    build: Option<Value>,
    runtime: Value,
    database: Option<Value>,
    compose: Option<Value>,
}

/// Saves the row of a new service: its id, name and slug.
async fn save(call: &Call, p: &Place, server_id: &str, f: Fresh<'_>) -> Result<(String, String, String)> {
    let name = free_name(call, &p.environment_id, &p.name).await?;
    let (id, slug) = (new_id(), free_slug(call, &name).await?);
    sqlx::query(
        "insert into service (id, project_id, environment_id, server_id, name, slug, type, icon, source, build, runtime, database, compose, webhook_secret)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(&id)
    .bind(&p.project_id)
    .bind(&p.environment_id)
    .bind(server_id)
    .bind(&name)
    .bind(&slug)
    .bind(f.kind)
    .bind(f.icon)
    .bind(f.source)
    .bind(f.build)
    .bind(f.runtime)
    .bind(f.database)
    .bind(f.compose)
    .bind(random_secret(24))
    .execute(call.db())
    .await?;
    Ok((id, name, slug))
}

/// The end of every way: the first deploy when it was asked for, and a line in the log.
async fn finish(call: &Call, me: &Member, p: &Place, id: &str, message: String) -> Done {
    if p.deploy {
        deploys::queue(&call.app, id, "create", New { user_id: Some(me.user.id.clone()), ..New::default() }).await?;
    }
    call.log(me, Entry { project_id: Some(&p.project_id), target: Some(("service", id)), action: "service.created", message, ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

/// A repository as someone chose it. `credential_id`: null for a public one; left out, one with access is
/// looked for.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    repository: String,
    branch: Option<String>,
    #[serde(default, deserialize_with = "given")]
    credential_id: Option<Option<String>>,
}

async fn repository(call: &Call, me: &Member, r: Repository) -> Result<Value> {
    let url = rules::repository(&r.repository)?;
    let branch = r.branch.as_deref().map_or("main", str::trim);
    if branch.is_empty() {
        return Err(told("branch: Enter a branch"));
    }
    let login = match r.credential_id {
        Some(id) => id.filter(|i| !i.is_empty()),
        None => login_with_access(call, me, &url).await?,
    };
    check_login(call, me, login.as_deref(), &url).await?;
    Ok(json!({ "type": "git", "repository": url, "branch": branch, "credentialId": login }))
}

pub async fn create_app(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        source: Value,
        build: Option<Value>,
        port: Option<i64>,
        #[serde(default)]
        env_vars: Vec<Pair>,
        volumes: Option<Value>,
    }
    let (me, p) = place(call).await?;
    let server = server(call, &me, p.server_id.as_deref()).await?;
    let input: Input = call.arg(0)?;
    if input.port.is_some_and(|p| !(1..=65_535).contains(&p)) {
        return Err(told("port: Use a port from 1 to 65535"));
    }
    let volumes = input.volumes.as_ref().map(|v| rules::volumes("volumes", v)).transpose()?.unwrap_or_else(|| json!([]));
    if volumes.as_array().into_iter().flatten().any(|v| v["kind"] != "volume" || v["external"] == true) {
        return Err(told("volumes: Add host paths and files in the service settings."));
    }
    let s = &input.source;
    let kind = given_text(&s["type"]);
    let source = match kind {
        "git" => repository(call, &me, serde_json::from_value(s.clone()).map_err(|e| told(format!("source: {e}")))?).await?,
        "image" => {
            let image = given_text(&s["image"]).trim();
            if image.is_empty() {
                return Err(told("source: Enter an image"));
            }
            let registry = s["registryId"].as_str().filter(|r| !r.is_empty());
            check_registry(call, &me, registry, image).await?;
            let user = s["registryUsername"].as_str().map(str::trim).filter(|u| !u.is_empty() && registry.is_none());
            json!({
                "type": "image", "image": image, "registryId": registry, "registryUsername": user,
                "registryPassword": if registry.is_some() { Value::Null } else { password(call, s["registryPassword"].as_str()) },
            })
        }
        "dockerfile" => {
            let content = given_text(&s["content"]);
            rules::dockerfile(content)?;
            json!({ "type": "dockerfile", "content": content })
        }
        "upload" => json!({ "type": "upload" }),
        _ => return Err(told("source: Choose where the app comes from")),
    };
    let build = match kind {
        "git" | "upload" => {
            let mut build = default_build();
            for (key, value) in input.build.as_ref().map(rules::build).transpose()?.unwrap_or_default() {
                build[key] = value;
            }
            Some(build)
        }
        "dockerfile" => {
            let mut build = default_build();
            build["builder"] = json!("dockerfile");
            Some(build)
        }
        _ => None,
    };
    let reserved = limits::require_service(&call.app, &me.org.id, "app", &server.id).await?;
    let mut runtime = default_runtime(input.port);
    runtime["volumes"] = volumes;
    reserved.fill(&mut runtime);
    let (id, name, slug) = save(call, &p, &server.id, Fresh { kind: "app", icon: None, source: Some(source), build, runtime, database: None, compose: None }).await?;
    let rows: Vec<Row> = input.env_vars.iter().filter(|v| !v.key.trim().is_empty()).map(|v| Row::plain(v.key.trim(), &v.value, true)).collect();
    variables::write(call, &id, &rows).await?;
    add_generated(call, &id, &slug, &me.org.id, None, &server.id).await?;
    if kind == "git" {
        webhooks::register(&call.app, &id).await?;
    }
    finish(call, &me, &p, &id, format!("Created {name}")).await
}

pub fn is_password(text: &str) -> bool {
    (12..=128).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.~-".contains(&b))
}

pub async fn create_database(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        engine: String,
        version: Option<String>,
        username: Option<String>,
        database: Option<String>,
        password: Option<String>,
        kept_id: Option<String>,
    }
    #[derive(FromRow)]
    struct Kept {
        id: String,
        name: String,
        engine: String,
        version: String,
        image: Option<String>,
        username: String,
        password: String,
        token: Option<String>,
        database: String,
        volume: String,
        owned: bool,
        data_mount_path: Option<String>,
        pgdata: Option<String>,
        server_id: String,
        project_id: Option<String>,
    }
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z_][A-Za-z0-9_]*$").expect("the pattern is valid"));
    let input: Input = call.arg(0)?;
    let named = |key: &str, v: Option<String>| {
        let v = v.map(|v| v.trim().to_owned());
        if v.as_ref().is_some_and(|v| !NAME.is_match(v)) { Err(told(format!("{key}: Use letters, numbers and underscores"))) } else { Ok(v) }
    };
    let (me, p) = place(call).await?;
    let (user, database) = (named("username", input.username)?, named("database", input.database)?);
    if input.password.as_ref().is_some_and(|p| !is_password(p)) {
        return Err(told("password: Use 12 to 128 letters, numbers, dots, dashes, underscores or tildes (these work in URLs)."));
    }
    let known = engine(&input.engine).ok_or_else(|| told("engine: Choose a database"))?;
    let kept: Option<Kept> = match input.kept_id.as_deref().filter(|i| !i.is_empty()) {
        Some(id) => {
            let row: Option<Kept> = sqlx::query_as(
                "select id, name, engine, version, image, username, password, token, database, volume, owned, data_mount_path, pgdata, server_id, project_id from kept_database
                 where id = $1 and organization_id = $2",
            )
            .bind(id)
            .bind(&me.org.id)
            .fetch_optional(call.db())
            .await?;
            let seen = |k: &Kept| k.project_id.as_ref().map_or(me.project_ids.is_none(), |p| me.can_access_project(p));
            Some(row.filter(seen).ok_or_else(|| told("That kept data is gone."))?)
        }
        None => None,
    };
    // Data stays where it is.
    let server = server(call, &me, kept.as_ref().map(|k| k.server_id.as_str()).or(p.server_id.as_deref())).await?;
    if let Some(k) = kept.as_ref().filter(|k| !k.volume.starts_with('/')) {
        let m = call.app.machine(&server.id).await?;
        if docker::found(m.docker.inspect_volume(&k.volume).await).map_err(anyhow::Error::from)?.is_none() {
            sqlx::query("delete from kept_database where id = $1").bind(&k.id).execute(call.db()).await?;
            return Err(told(format!("The volume {} is not on {} any more.", k.volume, server.name)));
        }
    }
    let reserved = limits::require_service(&call.app, &me.org.id, "database", &server.id).await?;
    if kept.is_none() && known.engine == "influxdb" && database.as_ref().is_some_and(|d| d.starts_with('_')) {
        return Err(told("InfluxDB keeps names that start with an underscore for itself. Choose another bucket name."));
    }
    let known = kept.as_ref().and_then(|k| engine(&k.engine)).unwrap_or(known);
    let mut runtime = default_runtime(Some(known.port));
    reserved.fill(&mut runtime);
    let seal = |text: &str| call.app.cipher.encrypt(text);
    let settings = match &kept {
        Some(k) => {
            // Taken once: another request that got here first has it.
            let mine = sqlx::query("delete from kept_database where id = $1").bind(&k.id).execute(call.db()).await?.rows_affected();
            if mine == 0 {
                return Err(told("That kept data is used by another database already."));
            }
            json!({
                "engine": k.engine, "version": k.version, "image": k.image, "username": k.username, "password": k.password, "token": k.token, "database": k.database,
                "dataVolume": k.volume, "dataVolumeOwned": k.owned, "dataMountPath": k.data_mount_path, "pgdata": k.pgdata,
                "publicPort": null, "backupSchedule": null, "backupRetention": 7, "s3DestinationId": null,
            })
        }
        None => {
            let version = input.version.filter(|v| known.versions.contains(v)).unwrap_or_else(|| known.default_version.clone());
            let or = |typed: Option<String>, has: bool, own: &str| typed.filter(|t| has && !t.is_empty()).unwrap_or_else(|| own.to_owned());
            let mut out = json!({
                "engine": known.engine, "version": version, "username": or(user, known.has_user, &known.default_user),
                "password": seal(&input.password.filter(|p| !p.is_empty()).unwrap_or_else(|| random_password(28))),
                "database": or(database, known.has_database, &known.default_database),
                "publicPort": null, "backupSchedule": null, "backupRetention": 7, "s3DestinationId": null,
            });
            if known.engine == "influxdb" {
                out["token"] = json!(seal(&random_password(48)));
            }
            out
        }
    };
    let (id, name, _) = save(call, &p, &server.id, Fresh { kind: "database", icon: None, source: None, build: None, runtime, database: Some(settings), compose: None }).await?;
    let from = kept.map(|k| format!(" on the kept data of {}", k.name)).unwrap_or_default();
    finish(call, &me, &p, &id, format!("Created {} database {name}{from}", known.label)).await
}

/// A template, one of the catalog or of the organization.
struct Template {
    id: String,
    name: String,
    compose: String,
    vars: Vec<Value>,
    /// The compose service and port that get a name.
    expose: Option<(String, i32)>,
    domains: Vec<(String, i32)>,
    custom: bool,
    host_access: bool,
}

async fn template(call: &Call, id: &str, organization_id: &str) -> Result<Option<Template>> {
    if let Some(own) = id.strip_prefix("custom:") {
        let row: Option<(String, String, Value, Option<String>, Option<i32>)> =
            sqlx::query_as("select name, compose, vars, expose_service, expose_port from custom_template where id = $1 and organization_id = $2")
                .bind(own)
                .bind(organization_id)
                .fetch_optional(call.db())
                .await?;
        return Ok(row.map(|(name, compose, vars, service, port)| Template {
            id: id.into(),
            name,
            compose,
            vars: vars.as_array().cloned().unwrap_or_default(),
            expose: service.filter(|s| !s.is_empty()).zip(port.filter(|p| *p != 0)),
            domains: Vec::new(),
            custom: true,
            host_access: false,
        }));
    }
    let Some(t) = call.app.templates.get(id).await else { return Ok(None) };
    let with_names = !t.no_domain;
    Ok(Some(Template {
        id: t.id,
        name: t.name,
        compose: t.compose,
        vars: t.vars.iter().map(|v| serde_json::to_value(v).map_err(anyhow::Error::from)).collect::<anyhow::Result<_>>()?,
        expose: with_names.then(|| (t.expose.service, t.expose.port.into())),
        domains: t.domains.into_iter().filter(|_| with_names).map(|d| (d.service, d.port.into())).collect(),
        custom: false,
        host_access: t.host_access,
    }))
}

/// A new random value of a kind.
pub fn generated(kind: &str) -> String {
    let bytes = |n: usize| {
        let mut out = vec![0; n];
        rand::rng().fill_bytes(&mut out);
        out
    };
    match kind {
        "password" => random_password(24),
        // For apps that want every kind of character. A dash is safe in addresses and shells.
        "strongPassword" => {
            format!("{}-{}{}{}", random_password(20), random_of(b"ABCDEFGHJKLMNPQRSTUVWXYZ", 1), random_of(b"abcdefghijkmnopqrstuvwxyz", 1), random_of(b"23456789", 1))
        }
        "hex32" => hex::encode(bytes(32)),
        "hex16" => hex::encode(bytes(16)),
        "base64key" => format!("base64:{}", STANDARD.encode(bytes(32))),
        _ => random_secret(32),
    }
}

/// What a template's variable holds. Public addresses are references: they follow the service's main domain.
pub fn template_value(v: &Value, has_domain: bool) -> String {
    let of = |key: &str| v[key].as_str().filter(|t| !t.is_empty());
    let reference = |name: String, without: &str| if has_domain { format!("${{{{{name}}}}}") } else { without.to_owned() };
    if v["publicUrl"] == true {
        return reference("SERVE_PUBLIC_URL".into(), "http://localhost");
    }
    if v["publicHost"] == true {
        return reference("SERVE_PUBLIC_DOMAIN".into(), "localhost");
    }
    if let Some(service) = of("serviceUrl") {
        return reference(format!("SERVE_PUBLIC_URL_{}", crate::variables::vars::suffix(service)), "http://localhost");
    }
    if let Some(service) = of("serviceHost") {
        return reference(format!("SERVE_PUBLIC_DOMAIN_{}", crate::variables::vars::suffix(service)), "localhost");
    }
    match of("generate") {
        Some(kind) => format!("{}{}", of("prefix").unwrap_or_default(), generated(kind)),
        None => v["value"].as_str().unwrap_or_default().to_owned(),
    }
}

/// Gives a compose service a generated name; None when there is none, or another service has it.
async fn add_name(call: &Call, me: &Member, id: &str, slug: &str, server_id: &str, (service, port): &(String, i32), primary: bool) -> Result<bool> {
    let Some((host, https)) = domains::automatic(&call.app, slug, server_id).await? else { return Ok(false) };
    let domain = new_id();
    let done = sqlx::query(
        "insert into domain (id, service_id, hostname, https, force_https, generated, is_primary, port, compose_service) values ($1, $2, $3, $4, $4, true, $5, $6, $7) on conflict do nothing",
    )
    .bind(&domain)
    .bind(id)
    .bind(host)
    .bind(https)
    .bind(primary)
    .bind(port)
    .bind(service)
    .execute(call.db())
    .await?;
    if done.rows_affected() > 0 {
        crate::domains::certificates::ensure_for(&call.app, &domain, &me.org.id, false).await?;
    }
    Ok(true)
}

pub async fn create_stack(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        mode: String,
        content: Option<String>,
        path: Option<String>,
        source: Option<Repository>,
        template: Option<String>,
        version: Option<String>,
        vars: Option<Map<String, Value>>,
        #[serde(default)]
        env_vars: Vec<Pair>,
    }
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$").expect("the pattern is valid"));
    let (me, p) = place(call).await?;
    let server = server(call, &me, p.server_id.as_deref()).await?;
    let input: Input = call.arg(0)?;
    if !matches!(input.mode.as_str(), "inline" | "git") {
        return Err(told("Invalid input"));
    }
    if input.version.as_ref().is_some_and(|v| !TAG.is_match(v)) {
        return Err(told("version: Not a version"));
    }
    if input.vars.iter().flat_map(Map::values).any(|v| v.as_str().is_none_or(|v| v.encode_utf16().count() > 4000)) {
        return Err(told("vars: Use text of at most 4000 characters"));
    }
    let template = match input.template.as_deref().filter(|t| !t.is_empty()) {
        Some(id) => Some(template(call, id, &me.org.id).await?.ok_or_else(|| told("Template not found."))?),
        None => None,
    };
    let mut content = template.as_ref().map(|t| t.compose.clone()).or(input.content).unwrap_or_default();
    if let (Some(t), Some(version)) = (&template, &input.version) {
        let main = images::main_image(&content, t.expose.as_ref().map(|e| e.0.as_str())).ok_or_else(|| told(format!("{} has no single version to choose.", t.name)))?;
        if *version != main.tag {
            content = main.refs.iter().fold(content, |text, from| images::replace(&text, from, &images::with_tag(from, version)));
        }
    }
    let by_git = input.mode == "git";
    let mut source = None;
    if by_git {
        source = Some(repository(call, &me, input.source.ok_or_else(|| told("Enter a repository."))?).await?);
    } else {
        check_yaml(&content)?;
        // What comes with Serve was read by a person; one that reaches the machine still needs the right.
        if template.as_ref().is_none_or(|t| t.custom || t.host_access) {
            check_stack(call, &me, &content, &p.environment_id, None).await?;
        } else {
            check_stack_names(call, &content, &p.environment_id, None).await?;
        }
    }
    let reserved = limits::require_service(&call.app, &me.org.id, "compose", &server.id).await?;
    let info: Option<Value> = sqlx::query_scalar("select info from server where id = $1").bind(&server.id).fetch_one(call.db()).await?;
    if !server.is_local && info.is_some_and(|i| i.is_object() && i.get("compose") == Some(&Value::Null)) {
        return Err(told(format!("{} has no Docker Compose. Install the compose plugin there first.", server.name)));
    }
    if by_git {
        // The file comes from the repository.
        content.clear();
    }
    let mut runtime = default_runtime(None);
    reserved.fill(&mut runtime);
    let path = input.path.filter(|p| !p.is_empty()).unwrap_or_else(|| "docker-compose.yml".into());
    let compose = json!({
        "mode": input.mode, "content": content, "path": path, "template": template.as_ref().map(|t| &t.id), "hostAccess": host_only(&me, "").is_ok(),
    });
    let icon = template.as_ref().filter(|t| !t.custom).map(|t| t.id.as_str());
    let (id, name, slug) = save(call, &p, &server.id, Fresh { kind: "compose", icon, source, build: None, runtime, database: None, compose: Some(compose) }).await?;
    let rows: Vec<Row> = if let Some(t) = &template {
        let mut named = false;
        if let Some(expose) = &t.expose {
            named = add_name(call, &me, &id, &slug, &server.id, expose, !t.domains.is_empty()).await?;
            if named {
                for extra in &t.domains {
                    add_name(call, &me, &id, &format!("{slug}-{}", extra.0), &server.id, extra, false).await?;
                }
            }
        }
        let chosen = |key: &str| input.vars.as_ref().and_then(|v| v.get(key)?.as_str().map(str::to_owned));
        let row = |v: &Value| {
            let key = given_text(&v["key"]);
            Row::plain(key, &chosen(key).unwrap_or_else(|| template_value(v, named)), false)
        };
        t.vars.iter().map(row).collect()
    } else {
        input.env_vars.iter().filter(|v| !v.key.trim().is_empty()).map(|v| Row::plain(v.key.trim(), &v.value, true)).collect()
    };
    variables::write(call, &id, &rows).await?;
    if by_git {
        webhooks::register(&call.app, &id).await?;
    }
    let message = match &template {
        None => format!("Created compose stack {name}"),
        Some(t) if t.name == name => format!("Created {name}"),
        Some(t) => format!("Created {name} from the {} template", t.name),
    };
    finish(call, &me, &p, &id, message).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_of_templates() {
        let v = |v: Value, on: bool| template_value(&v, on);
        assert_eq!((v(json!({ "publicUrl": true }), true).as_str(), v(json!({ "publicHost": true }), false).as_str()), ("${{SERVE_PUBLIC_URL}}", "localhost"));
        assert_eq!(v(json!({ "serviceUrl": "api-v2" }), true), "${{SERVE_PUBLIC_URL_API_V2}}");
        assert_eq!(v(json!({ "value": "x" }), true), "x");
        assert!(v(json!({ "generate": "hex16", "prefix": "GK" }), true).starts_with("GK") && generated("hex16").len() == 32);
        assert!(is_password(&generated("password")) && is_password(&generated("strongPassword")));
    }
}
