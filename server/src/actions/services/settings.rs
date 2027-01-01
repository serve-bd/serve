//! Changing the settings of a service.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{Postgres, QueryBuilder};

use super::{
    super::{Call, Done, Result, certificates::may_use, create_secret, given, given_text, is_cron, told},
    check_login, check_registry, check_stack, check_yaml, host_only, is_name_taken, password, rules,
};
use crate::{
    access::{host_access, limits, permissions::Permission, session::Member},
    compose::{
        mounts::{self, Mount},
        security,
    },
    dashboard::Service,
    databases::{
        engines::engine,
        ports::{self, Holder},
    },
    docker::registries,
    git::webhooks,
    proxy,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    name: Option<String>,
    #[serde(default, deserialize_with = "given")]
    hostname: Option<Option<String>>,
    auto_deploy: Option<bool>,
    previews_enabled: Option<bool>,
    #[serde(default, deserialize_with = "given")]
    preview_domain: Option<Option<String>>,
    source: Option<Value>,
    build: Option<Value>,
    runtime: Option<Value>,
    database: Option<Value>,
    compose: Option<Value>,
}

/// A column with its new value.
enum Column {
    Text(&'static str, Option<String>),
    Flag(&'static str, bool),
    Json(&'static str, Value),
}

pub async fn update(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let input: Input = call.arg(1)?;
    let mut columns: Vec<Column> = Vec::new();
    if let Some(name) = input.name.as_deref().map(rules::name).transpose()? {
        if is_name_taken(call, &service.environment_id, &name, Some(&service.id)).await? {
            return Err(told(format!("Another service in this environment is already called {name}. References like ${{{{name.KEY}}}} need unique names.")));
        }
        columns.push(Column::Text("name", Some(name)));
    }
    if let Some(name) = &input.hostname {
        columns.push(Column::Text("hostname", hostname(call, &service, name.as_deref()).await?));
    }
    if let Some(on) = input.auto_deploy {
        columns.push(Column::Flag("auto_deploy", on));
    }
    if let Some(on) = input.previews_enabled {
        if on && service.r#type != "app" {
            return Err(told("Preview deployments are only for apps built from a repository."));
        }
        columns.push(Column::Flag("previews_enabled", on));
    }
    if let Some(template) = &input.preview_domain {
        columns.push(Column::Text("preview_domain", preview_domain(call, &me, &service, template.as_deref()).await?));
    }
    // What runs with access to the machine runs what these say.
    let changes = input.source.is_some() || input.build.is_some() || input.runtime.is_some() || input.compose.is_some();
    if changes && host_access::in_runtime(&service.runtime) {
        host_only(&me, "Changing a service that has host-level access")?;
    }
    if let Some(s) = &input.source {
        let (source, build) = source(call, &me, &service, s).await?;
        columns.push(Column::Json("source", source));
        if let Some(build) = build.filter(|_| input.build.is_none()) {
            columns.push(Column::Json("build", build));
        }
    }
    if let Some(b) = &input.build {
        let checked = rules::build(b)?;
        let builder = given_text(checked.get("buildpacksBuilder").unwrap_or(&Value::Null));
        let now = service.build.clone().unwrap_or_default();
        if !builder.is_empty() && now["buildpacksBuilder"] != builder && !is_known_builder(builder) {
            host_only(&me, "A buildpacks builder image from another publisher")?;
        }
        let mut build = rules::default_build();
        merge(&mut build, now.as_object().cloned().unwrap_or_default());
        merge(&mut build, checked);
        columns.push(Column::Json("build", build));
    }
    if let Some(r) = &input.runtime {
        columns.push(Column::Json("runtime", runtime(call, &me, &service, rules::runtime(r)?).await?));
    }
    if let (Some(d), Some(now)) = (&input.database, &service.database) {
        columns.push(Column::Json("database", database(call, &me, &service, now, rules::database(d)?).await?));
    }
    if let Some(now) = service.compose.as_ref().filter(|c| c.is_object()) {
        let mut next = now.clone();
        if let Some(c) = &input.compose {
            stack(call, &me, &service, &mut next, c).await?;
        }
        // Whoever changes it decides whether its options reach the machine, as every deploy checks.
        if service.r#type == "compose" && (input.compose.is_some() || input.source.is_some()) {
            next["hostAccess"] = json!(host_only(&me, "").is_ok());
        }
        if next != *now {
            columns.push(Column::Json("compose", next));
        }
    }
    if columns.is_empty() {
        return Ok(Value::Null);
    }
    let mut query: QueryBuilder<Postgres> = QueryBuilder::new("update service set ");
    let mut parts = query.separated(", ");
    for c in columns {
        match c {
            Column::Text(name, v) => parts.push(name).push_unseparated(" = ").push_bind_unseparated(v),
            Column::Flag(name, v) => parts.push(name).push_unseparated(" = ").push_bind_unseparated(v),
            Column::Json(name, v) => parts.push(name).push_unseparated(" = ").push_bind_unseparated(v),
        };
    }
    query.push(" where id = ").push_bind(&service.id).build().execute(call.db()).await?;
    if input.source.is_some() {
        webhooks::follow(&call.app, service.source(), &service.id).await?;
    }
    if input.runtime.is_some_and(|r| r.get("port").is_some())
        && let Err(e) = proxy::sync_service(&call.app, &service.id, None).await
    {
        tracing::warn!("The site of {} after its port changed: {e:#}", service.id);
    }
    Ok(Value::Null)
}

fn merge(into: &mut Value, from: Map<String, Value>) {
    for (key, value) in from {
        into[key] = value;
    }
}

/// Builder images whose makers are known.
fn is_known_builder(image: &str) -> bool {
    let image = image.strip_prefix("docker.io/").unwrap_or(image);
    ["heroku/builder:", "paketobuildpacks/builder-", "paketobuildpacks/ubuntu-noble-builder"].iter().any(|p| image.starts_with(p))
}

/// Another private name for a service. None: only its own.
async fn hostname(call: &Call, service: &Service, name: Option<&str>) -> Result<Option<String>> {
    let Some(name) = name.map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty() && *n != service.slug) else { return Ok(None) };
    if service.r#type == "compose" {
        return Err(told("Compose stacks name each container themselves; set a custom hostname on apps and databases."));
    }
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    if name.len() > 63 || !edge(name.chars().next()) || !edge(name.chars().last()) || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err(told("Use lowercase letters, numbers and dashes, like postgres or api-db."));
    }
    if name.starts_with("serve-") {
        return Err(told("Names starting with serve- are reserved."));
    }
    // Containers of stacks answer as <slug>-<service>.
    let taken: bool =
        sqlx::query_scalar("select exists (select 1 from service where id <> $1 and (slug = $2 or starts_with($2, slug || '-') or (environment_id = $3 and hostname = $2)))")
            .bind(&service.id)
            .bind(&name)
            .bind(&service.environment_id)
            .fetch_one(call.db())
            .await?;
    if taken {
        return Err(told(format!("{name} is already used by another service. Choose a different name.")));
    }
    let stacks: Vec<(String, Option<String>)> = sqlx::query_as("select name, compose->>'content' from service where environment_id = $1 and type = 'compose' and id <> $2")
        .bind(&service.environment_id)
        .bind(&service.id)
        .fetch_all(call.db())
        .await?;
    for (stack, content) in stacks {
        if content.is_some_and(|c| !security::name_clashes(&c, &[], &[&name]).is_empty()) {
            return Err(told(format!("The compose stack {stack} in this environment has a service called {name}. Choose a different name.")));
        }
    }
    Ok(Some(name))
}

/// The address of previews, with {pr} for the number of the pull request. None: names Serve makes.
async fn preview_domain(call: &Call, me: &Member, service: &Service, template: Option<&str>) -> Result<Option<String>> {
    let Some(template) = template.map(normal_template).filter(|t| !t.is_empty()) else { return Ok(None) };
    if service.r#type != "app" {
        return Err(told("Preview deployments are only for apps built from a repository."));
    }
    if !me.can(Permission::DomainsManage) {
        return Err(told("You need permission to manage domains to set the preview URL."));
    }
    let (first, parent) = template.split_once('.').unwrap_or((&template, ""));
    if template.matches("{pr}").count() != 1 || !first.contains("{pr}") {
        return Err(told("Put {pr} once, in the first part, like pr-{pr}.example.com."));
    }
    if super::super::domains::hostname(&template.replace("{pr}", "123")).is_err() {
        return Err(told("Enter a host name like pr-{pr}.example.com."));
    }
    if template.replace("{pr}", "1234567").len() > 100 {
        return Err(told("Use a preview URL of at most 100 characters."));
    }
    // It takes every name beside it.
    may_use(call, me, &format!("*.{parent}")).await?;
    Ok(Some(template))
}

fn normal_template(text: &str) -> String {
    static NUMBER: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\{\{\s*(pr|pr_id|pr_number|pull_request)\s*\}\}|\{(pr_id|pr_number)\}").expect("the pattern is valid"));
    let text = text.trim().to_lowercase();
    let text = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")).unwrap_or(&text);
    let text = NUMBER.replace_all(text.split('/').next().unwrap_or_default().trim_end_matches('.'), "{pr}").into_owned();
    text.strip_prefix("*.").map_or(text.clone(), |rest| format!("pr-{{pr}}.{rest}"))
}

/// Where a service comes from now, and how it is built when it was not built before.
async fn source(call: &Call, me: &Member, service: &Service, s: &Value) -> Result<(Value, Option<Value>)> {
    let now = service.source();
    let kind = given_text(&s["type"]);
    let app_only = |why: &str| if service.r#type == "app" { Ok(()) } else { Err(told(why)) };
    let no_build = service.build.as_ref().is_none_or(Value::is_null);
    Ok(match kind {
        "git" => {
            let url = rules::repository(given_text(&s["repository"]))?;
            let branch = given_text(&s["branch"]).trim();
            if branch.is_empty() {
                return Err(told("branch: Enter a branch"));
            }
            let login = s["credentialId"].as_str().filter(|i| !i.is_empty());
            check_login(call, me, login, &url).await?;
            let mut out = json!({ "type": "git", "repository": url, "branch": branch, "credentialId": login });
            // Left out, they stay as they were.
            let keep = |key: &str| if s[key].is_null() && now["type"] == "git" { &now[key] } else { &s[key] };
            if *keep("commitStatuses") == false {
                out["commitStatuses"] = json!(false);
            }
            if *keep("githubDeployments") == true {
                out["githubDeployments"] = json!(true);
            }
            (out, None)
        }
        "dockerfile" => {
            app_only("Only apps can be built from a Dockerfile.")?;
            let content = given_text(&s["content"]);
            rules::dockerfile(content)?;
            let mut build = rules::default_build();
            build["builder"] = json!("dockerfile");
            (json!({ "type": "dockerfile", "content": content }), no_build.then_some(build))
        }
        "upload" => {
            app_only("Only apps can be deployed from the CLI.")?;
            (json!({ "type": "upload" }), no_build.then(rules::default_build))
        }
        "image" => {
            let image = given_text(&s["image"]).trim();
            if image.is_empty() {
                return Err(told("source: Enter an image"));
            }
            let before = if now["type"] == "image" { now } else { &Value::Null };
            let registry = s.get("registryId").unwrap_or(&before["registryId"]).as_str().filter(|r| !r.is_empty());
            check_registry(call, me, registry, image).await?;
            if registry.is_some() {
                return Ok((json!({ "type": "image", "image": image, "registryId": registry, "registryUsername": null, "registryPassword": null }), None));
            }
            let typed = s.get("registryPassword");
            // A saved password goes to its own registry only.
            let moved = || !registries::is_same_host(&registries::split(image).0, &registries::split(given_text(&before["image"])).0);
            if typed.is_none() && !before["registryPassword"].is_null() && moved() {
                return Err(told("Enter the registry password again: the image is on another registry."));
            }
            let sealed = typed.map_or_else(|| before["registryPassword"].clone(), |t| password(call, t.as_str()));
            let user = s["registryUsername"].as_str().filter(|u| !u.is_empty());
            (json!({ "type": "image", "image": image, "registryId": null, "registryUsername": user, "registryPassword": sealed }), None)
        }
        _ => return Err(told("source: Choose where the app comes from")),
    })
}

/// How a service runs. What gives it more of the machine is for Root.
async fn runtime(call: &Call, me: &Member, service: &Service, new: Map<String, Value>) -> Result<Value> {
    let now = &service.runtime;
    for id in new.get("backupBeforeDeploy").and_then(Value::as_array).into_iter().flatten() {
        let project: Option<String> =
            sqlx::query_scalar("select p.id from service s join project p on p.id = s.project_id where s.id = $1 and s.type = 'database' and p.organization_id = $2")
                .bind(id.as_str())
                .bind(&me.org.id)
                .fetch_optional(call.db())
                .await?;
        if !project.is_some_and(|p| me.can_access_project(&p)) {
            return Err(told("Choose databases of this organization to back up before deploys."));
        }
    }
    let mut next = now.clone();
    merge(&mut next, new.clone());
    let spread = service.distribution.as_ref();
    if next["cpuLimit"] != now["cpuLimit"] || next["memoryLimit"] != now["memoryLimit"] || next["replicas"] != now["replicas"] {
        limits::require_change(&call.app, &me.org.id, &service.r#type, (now, spread), (&next, spread)).await?;
    }
    let empty = Vec::new();
    let of = |v: &'_ Value, key: &str| v[key].as_array().cloned().unwrap_or_default();
    let ports = next["ports"].as_array().unwrap_or(&empty);
    if next["volumes"] != now["volumes"] && of(&next, "volumes").iter().any(|v| v["kind"] == "bind") {
        host_only(me, "Mounting host paths")?;
    }
    if next["ports"] != now["ports"] && !ports.is_empty() {
        host_only(me, "Publishing host ports")?;
    }
    if ports.iter().any(|p| p["host"].as_i64().unwrap_or(0) < 1024) {
        return Err(told("Ports below 1024 are reserved for the proxy and system services."));
    }
    if next["replicas"].as_i64().unwrap_or(1) > 1 && !ports.is_empty() {
        return Err(told("Published host ports only work with a single replica."));
    }
    let is_new = |key: &str| !new.get(key).is_none_or(|v| v.is_null() || *v == now[key]);
    let adds = |key: &str| new.get(key).and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| !of(now, key).contains(v)));
    if (new.get("privileged") == Some(&json!(true)) && now["privileged"] != true) || adds("capAdd") {
        host_only(me, "Privileged mode and extra capabilities")?;
    }
    if adds("securityOpt") {
        host_only(me, "Security options")?;
    }
    if !next["swapLimit"].is_null() && next["memoryLimit"].is_null() {
        return Err(told("Set a memory limit first: swap is added on top of it."));
    }
    if is_new("swapLimit") && new["swapLimit"] != 0 {
        host_only(me, "Swap")?;
    }
    // More than others get when the server is busy.
    if is_new("cpuWeight") && new["cpuWeight"].as_i64().is_some_and(|w| w > 1024) {
        host_only(me, "A CPU weight above the default (1024)")?;
    }
    if is_new("gpus") || (is_new("devices") && !of(&next, "devices").is_empty()) {
        host_only(me, "GPUs and host devices")?;
    }
    let reserved = |l: &Value| given_text(&l["key"]).starts_with("serve.") || given_text(&l["key"]).starts_with("com.docker.");
    if new.get("labels").and_then(Value::as_array).is_some_and(|l| l.iter().any(reserved)) {
        return Err(told("Labels starting with serve. or com.docker. are reserved."));
    }
    if new.get("restartSchedule").and_then(Value::as_str).is_some_and(|s| !s.is_empty() && !is_cron(s, 5..=6)) {
        return Err(told("The restart schedule is not a valid cron expression."));
    }
    Ok(next)
}

/// Whether a storage is the organization's.
async fn has_storage(call: &Call, me: &Member, id: &str) -> Result<()> {
    let own = "select exists (select 1 from s3_destination where id = $1 and organization_id = $2)";
    if sqlx::query_scalar(own).bind(id).bind(&me.org.id).fetch_one(call.db()).await? { Ok(()) } else { Err(told("Backup storage not found.")) }
}

async fn database(call: &Call, me: &Member, service: &Service, now: &Value, mut new: Map<String, Value>) -> Result<Value> {
    let known = engine(given_text(&now["engine"])).ok_or_else(|| told("Unsupported database."))?;
    if new.get("version").is_some_and(|v| v != "" && !known.versions.iter().any(|k| v == k.as_str())) {
        return Err(told("Unsupported version."));
    }
    if new.get("backupSchedule").and_then(Value::as_str).is_some_and(|s| !s.is_empty() && !is_cron(s, 5..=6)) {
        return Err(told("The backup schedule is not a valid cron expression."));
    }
    let copies = new.get("backupCopyDestinationIds").and_then(Value::as_array).cloned().unwrap_or_default();
    for id in copies.iter().chain(new.get("s3DestinationId")).filter_map(Value::as_str).filter(|i| !i.is_empty()) {
        has_storage(call, me, id).await?;
    }
    if let Some(ranges) = new.get("publicAllow").and_then(Value::as_array) {
        let out = crate::actions::databases::ranges(&ranges.iter().map(|r| given_text(r).to_owned()).collect::<Vec<_>>())?;
        new.insert("publicAllow".into(), if out.is_empty() { Value::Null } else { json!(out) });
    }
    let holder = (service.id.as_str(), Holder::Database);
    let port_now = now["publicPort"].as_u64();
    if new.get("publicPort").is_some_and(|p| p == "auto") {
        let port = match port_now {
            Some(port) => port,
            None => ports::free(&call.app, std::slice::from_ref(&service.server_id), holder, u16::try_from(known.port + 10_000).unwrap_or(20_000)).await?.into(),
        };
        new.insert("publicPort".into(), json!(port));
    }
    if let Some(port) = new.get("publicPort").and_then(Value::as_u64).filter(|p| Some(*p) != port_now) {
        if let Some(old) = port_now {
            return Err(told(format!("The public port is {old} and stays: clients and firewalls use it. Turn public access off and on again for a new one.")));
        }
        let mut busy = ports::held(&call.app, &service.server_id, holder).await?;
        busy.extend(ports::published(&*call.app.machine(&service.server_id).await?, &service.id).await?);
        if u16::try_from(port).is_ok_and(|p| busy.contains(&p)) {
            return Err(told(format!("Port {port} is already used on this server.")));
        }
    }
    if let Some(phrase) = new.get("backupPassphrase") {
        if !me.is_admin {
            return Err(told("Only organization admins can change backup encryption."));
        }
        let sealed = phrase.as_str().map(|p| call.app.cipher.encrypt(p));
        new.insert("backupPassphrase".into(), json!(sealed));
    }
    let bind = |v: &Value| v.as_str().unwrap_or("0.0.0.0").to_owned();
    // A domain that opened this port no longer decides about it once a person did.
    let moved = new.get("publicPort").is_some_and(|p| p.as_u64() != port_now) || new.get("publicBind").is_some_and(|b| bind(b) != bind(&now["publicBind"]));
    let mut next = now.clone();
    merge(&mut next, new);
    if moved && now["domainOpened"]["public"] == true {
        next["domainOpened"]["public"] = json!(false);
    }
    Ok(next)
}

async fn stack(call: &Call, me: &Member, service: &Service, next: &mut Value, c: &Value) -> Result<()> {
    if let Some(content) = c.get("content") {
        let content = content.as_str().ok_or_else(|| told("compose: Use text"))?;
        // One from a repository is checked when it is there: at each deploy.
        if next["mode"] == "inline" {
            check_yaml(content)?;
            check_stack(call, me, content, &service.environment_id, Some(&service.id)).await?;
        }
        next["content"] = json!(content);
    }
    if let Some(path) = c.get("path").and_then(Value::as_str) {
        next["path"] = json!(path);
    }
    if let Some(on) = c.get("isolated").and_then(Value::as_bool) {
        next["isolated"] = json!(on);
    }
    if let Some(ports) = c.get("ports").filter(|p| !p.is_null()) {
        let ports = rules::stack_ports(ports)?;
        let all = ports.as_array().cloned().unwrap_or_default();
        if !all.is_empty() && *next.get("ports").unwrap_or(&json!([])) != ports {
            host_only(me, "Publishing host ports")?;
        }
        let mut seen = HashSet::new();
        for p in &all {
            if p["host"].as_i64().unwrap_or(0) < 1024 {
                return Err(told("Ports below 1024 are reserved for the proxy and system services."));
            }
            if !seen.insert((p["host"].to_string(), given_text(&p["protocol"]).to_owned())) {
                return Err(told(format!("Port {} is used twice.", p["host"])));
            }
        }
        next["ports"] = ports;
    }
    Ok(())
}

pub async fn new_webhook_secret(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    sqlx::query("update service set webhook_secret = $2 where id = $1").bind(&service.id).bind(create_secret()).execute(call.db()).await?;
    // The repository has to know the new one.
    if service.source()["type"] == "git" && !service.source()["webhook"]["id"].is_null() {
        webhooks::register(&call.app, &service.id).await?;
    }
    Ok(Value::Null)
}

/// Replaces the storage of one service of a stack by a change of its compose file, which is saved as one typed in the
/// editor is: with the same checks.
pub async fn save_mounts(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let id = call.text(0)?;
    let s = Service::find(call.db(), &me, &id).await?;
    let c = s.compose.as_ref().filter(|_| s.r#type == "compose").ok_or_else(|| told("Not a compose service."))?;
    if c["mode"] == "git" {
        return Err(told("This stack is read from the repository. Change its storage in the compose file there."));
    }
    let mounts: Vec<Mount> = call.arg(2)?;
    let content = mounts::write(c["content"].as_str().unwrap_or_default(), &call.text(1)?, &mounts).map_err(|e| told(format!("{e:#}")))?;
    update(&Call::new(call.app.clone(), call.headers.clone(), vec![id.into(), json!({ "compose": { "content": content } })])).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_of_previews() {
        for text in [" https://PR-{{ pr_id }}.a.test/x ", "pr-{pr_number}.a.test.", "*.a.test"] {
            assert_eq!(normal_template(text), "pr-{pr}.a.test", "{text}");
        }
        assert!(is_known_builder("docker.io/heroku/builder:24") && !is_known_builder("evil/heroku/builder:24"));
    }
}
