//! Deploys of compose stacks.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, bail};
use bollard::query_parameters as query;
use serde_json::{Map, Value, json};
use tokio::fs;

use super::{
    Program, Run,
    app::check_ports,
    args,
    config_file::{self, How},
    container::aliases,
    files::{self, cache_scope, inside, outside, scope_caches, scope_dockerfiles},
    image::{self, Deployment},
    volumes::list,
};
use crate::{
    App,
    access::auth::is_instance_admin,
    common::{crypto::sha256_hex, settings},
    compose::{security, service_names, variables, yaml},
    dashboard::Service,
    docker::{
        self, label,
        networks::{self, STACK_LABEL},
        registries, removed,
    },
    git::clone,
    instance::data_dir,
    machine::Machine,
    mesh, proxy,
    variables::{
        env, refs,
        vars::{self, Domain, Vars, compose_alias},
    },
};

const FILE: &str = ".serve-compose.yml";

fn read(content: &str) -> anyhow::Result<Map<String, Value>> {
    let doc = yaml::parse_any(content).map_err(|e| anyhow::anyhow!("The compose file is not valid: {}", yaml::problem(content).unwrap_or_else(|| e.to_string())))?;
    if doc.get("services").is_none_or(|s| !s.is_object()) {
        bail!("The compose file has no services.");
    }
    Ok(doc)
}

/// An object at a key, made when there is none.
fn object<'a>(of: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let v = of.entry(key).or_insert(Value::Null);
    if !v.is_object() {
        *v = json!({});
    }
    v.as_object_mut().expect("it was made an object")
}

/// The file with Serve's labels, the ports from the dashboard and the stack's own range. The environment's
/// network is not in it: compose would give it the bare names of the services too (see `join`). In an isolated
/// stack each service has its full name on the stack's own network, where the proxy joins.
fn transform(content: &str, slug: &str, service_id: &str, subnet: &str, ports: &[Value], isolated: bool) -> anyhow::Result<Map<String, Value>> {
    let mut doc = read(content)?;
    // Services others wait for to finish run once: they must not start again.
    let mut once: HashSet<String> = HashSet::new();
    for s in object(&mut doc, "services").values() {
        once.extend(s["depends_on"].as_object().into_iter().flatten().filter(|(_, c)| c["condition"] == "service_completed_successfully").map(|(n, _)| n.clone()));
    }
    let labels = [(label::MANAGED, "true"), (label::SERVICE, service_id), (label::SLUG, slug), (label::KIND, "compose")];
    for (name, s) in object(&mut doc, "services").iter_mut() {
        let Some(s) = s.as_object_mut() else { continue };
        let own_policy = s.get("deploy").is_some_and(|d| d["restart_policy"].is_object());
        if !s.contains_key("restart") && !own_policy && !once.contains(name) {
            s.insert("restart".into(), json!("unless-stopped"));
        }
        let mine = ports.iter().filter(|p| p["service"] == name.as_str());
        let more: Vec<Value> = mine
            .map(|p| {
                let mut out = json!({ "target": p["container"], "published": p["host"].to_string(), "protocol": p["protocol"], "mode": "host" });
                if let Some(ip) = p["bindAddress"].as_str().filter(|ip| !ip.is_empty() && *ip != "0.0.0.0") {
                    out["host_ip"] = json!(ip);
                }
                out
            })
            .collect();
        if !more.is_empty() {
            let own = s.get("ports").and_then(Value::as_array).cloned().unwrap_or_default();
            s.insert("ports".into(), own.into_iter().chain(more).collect());
        }
        if let Some(Value::Array(own)) = s.get_mut("labels") {
            own.extend(labels.iter().map(|(k, v)| json!(format!("{k}={v}"))));
        } else {
            object(s, "labels").extend(labels.iter().map(|(k, v)| ((*k).to_owned(), json!(v))));
        }
        if !isolated || s.get("network_mode").is_some_and(|m| !m.is_null()) {
            continue;
        }
        if let Some(Value::Array(names)) = s.get("networks") {
            let named: Map<String, Value> = names.iter().filter_map(|n| Some((n.as_str()?.to_owned(), Value::Null))).collect();
            s.insert("networks".into(), named.into());
        }
        let own = object(object(s, "networks"), "default");
        let mut names: Vec<Value> = own.get("aliases").and_then(Value::as_array).cloned().unwrap_or_default();
        let full = json!(compose_alias(slug, name));
        if !names.contains(&full) {
            names.push(full);
        }
        own.insert("aliases".into(), names.into());
    }
    let nets = object(&mut doc, "networks");
    if nets.get("default").is_none_or(Value::is_null) {
        nets.insert("default".into(), json!({ "ipam": { "config": [{ "subnet": subnet }] } }));
    }
    if isolated {
        let own = object(nets, "default");
        if let Some(Value::Array(l)) = own.get_mut("labels") {
            l.push(json!(format!("{STACK_LABEL}={service_id}")));
        } else {
            object(own, "labels").insert(STACK_LABEL.into(), json!(service_id));
        }
    }
    Ok(doc)
}

/// Variables for compose, which reads each value back exactly and fills nothing into it.
fn env_file(vars: &Vars) -> String {
    let value = |v: &str| {
        if !v.contains('\'') {
            return format!("'{v}'");
        }
        let safe = v.chars().fold(String::new(), |mut out, c| {
            match c {
                '\\' | '"' | '$' => out.extend(['\\', c]),
                '\n' => out += "\\n",
                '\r' => out += "\\r",
                c => out.push(c),
            }
            out
        });
        format!("\"{safe}\"")
    };
    vars.iter().map(|(k, v)| format!("{k}={}\n", value(v))).collect()
}

/// The service a stack's own name leads to: the one with its main domain, else the first in the file.
pub fn main_service(content: &str, of_domain: Option<&str>) -> Option<String> {
    let names = service_names(content);
    of_domain.filter(|d| names.iter().any(|n| n == d)).map(str::to_owned).or_else(|| names.into_iter().next())
}

/// A stack ready to be started on a server.
pub struct Stack<'a> {
    pub slug: &'a str,
    /// The folder of its files there.
    pub dir: String,
    /// The environment's network; None for an isolated stack.
    pub network: Option<&'a str>,
    pub main: Option<(String, Vec<String>)>,
    /// Fetches every image again.
    pub pull: bool,
}

/// `docker compose up`: containers are made first, joined to the environment's network, then started. Every way
/// that makes containers of a stack anew goes through here.
pub async fn up(run: &Run, m: &Machine, stack: &Stack<'_>) -> anyhow::Result<()> {
    let compose = async |more: Vec<String>| {
        let mut list = args(["compose", "-p", stack.slug, "--project-directory", &stack.dir, "-f", &format!("{}/{FILE}", stack.dir)]);
        list.extend(more);
        run.docker(m, Program { args: list, dir: Some(Path::new(&stack.dir)), clean: true, ..Program::default() }).await
    };
    let pull = if stack.pull { args(["--pull", "always"]) } else { Vec::new() };
    let start = args(["up", "-d", "--remove-orphans", "--wait", "--wait-timeout", "300"]);
    removed::keeping_logs(&run.app.db, &m.docker, stack.slug, async {
        if let Some(network) = stack.network {
            compose([args(["up", "--no-start", "--build", "--remove-orphans"]), pull].concat()).await?;
            join(m, stack.slug, network, stack.main.as_ref()).await?;
            compose(start).await?;
        } else {
            compose([start, args(["--build"]), pull].concat()).await?;
        }
        Ok(())
    })
    .await
}

async fn containers(m: &Machine, slug: &str, more: String) -> anyhow::Result<Vec<bollard::models::ContainerSummary>> {
    let filters = HashMap::from([("label", vec![format!("com.docker.compose.project={slug}"), more])]);
    let all = m.docker.list_containers(Some(query::ListContainersOptionsBuilder::default().all(true).filters(&filters).build())).await?;
    // Not the ones of `compose run`.
    Ok(all.into_iter().filter(|c| label_of(c, "com.docker.compose.oneoff") != Some("True")).collect())
}

fn label_of<'a>(c: &'a bollard::models::ContainerSummary, key: &str) -> Option<&'a str> {
    c.labels.as_ref()?.get(key).map(String::as_str)
}

/// Puts a stack's containers in the environment's network under their full names only: with the bare ones, two
/// stacks that both have a `db` would answer for each other. A container made anew loses it.
pub async fn join(m: &Machine, slug: &str, network: &str, main: Option<&(String, Vec<String>)>) -> anyhow::Result<()> {
    for c in containers(m, slug, format!("{}=compose", label::KIND)).await? {
        let (Some(id), Some(service)) = (c.id.as_deref(), label_of(&c, "com.docker.compose.service")) else { continue };
        let info = m.docker.inspect_container(id, None).await?;
        let mode = info.host_config.and_then(|h| h.network_mode).unwrap_or_default();
        // Shares the network of the server or of another container.
        if matches!(mode.as_str(), "host" | "none") || mode.starts_with("container:") || mode.starts_with("service:") {
            continue;
        }
        let mut names = vec![compose_alias(slug, service)];
        names.extend(main.filter(|(s, _)| s == service).map(|(_, own)| own.clone()).unwrap_or_default());
        if let Some(now) = info.network_settings.and_then(|n| n.networks?.remove(network)) {
            let has = now.aliases.unwrap_or_default();
            let own = [info.name.unwrap_or_default().trim_start_matches('/').to_owned(), id.chars().take(12).collect()];
            if has.iter().all(|a| names.contains(a) || own.contains(a)) && names.iter().all(|a| has.contains(a)) {
                continue;
            }
            networks::leave(m, id, network).await?;
        }
        networks::join_as(m, id, network, names).await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))?;
    }
    Ok(())
}

/// Takes a stack down by its name alone; its files may be gone.
pub async fn down(run: &Run, m: &Machine, slug: &str, volumes: bool) -> anyhow::Result<()> {
    networks::leave(m, &m.proxy_container(), &format!("{slug}_default")).await?;
    let mut list = args(["compose", "-p", slug, "down", "--remove-orphans"]);
    if volumes {
        list.push("-v".into());
    }
    run.docker(m, Program { args: list, clean: true, quiet: true, ..Program::default() }).await.map(drop)
}

/* Rollbacks */

/// Why a stack's deployment cannot be gone back to; None when it can.
pub fn rollback_problem(status: &str, commit: Option<&str>, snapshot: Option<&Value>) -> Option<&'static str> {
    if status != "success" {
        return Some("Only successful deployments can be restored.");
    }
    let Some(snap) = snapshot.filter(|s| s.is_object()) else {
        return Some(
            "This deployment ran before Serve recorded the compose file and images of each deployment, so it cannot be rolled back exactly. Deployments from now on can be.",
        );
    };
    if snap["images"].as_object().is_none_or(Map::is_empty) {
        return Some("No images were recorded for this deployment, so it cannot be rolled back exactly.");
    }
    if snap["mode"] == "git" && (snap["file"].as_str().is_none_or(str::is_empty) || commit.is_none_or(str::is_empty)) {
        return Some("The commit or compose file path of this deployment was not recorded, so it cannot be rolled back.");
    }
    None
}

/// Serve's own tag for the image a service ran in a deployment.
fn snapshot_tag(slug: &str, deployment_id: &str, service: &str) -> String {
    let tag = format!("{deployment_id}-{service}");
    let tag = if tag.len() <= 128 { tag } else { format!("{deployment_id}-{}", &sha256_hex(service)[..16]) };
    format!("serve/compose/{slug}:{tag}")
}

/// Where an image can be pulled by its digest, from the repository the file named when it is there.
fn digest_of(image: &str, all: &[String]) -> Option<String> {
    let wanted = registries::split(image);
    all.iter().find(|d| registries::split(d) == wanted).or_else(|| all.first()).cloned()
}

/// The recorded file with the recorded images: nothing is built, and nothing newer is pulled.
async fn pinned(run: &Run, m: &Machine, content: &str, images: &Map<String, Value>) -> anyhow::Result<String> {
    let mut doc = read(content)?;
    let services = object(&mut doc, "services");
    for (name, i) in images {
        let text = |key: &str| i[key].as_str().unwrap_or_default();
        let here = docker::found(m.docker.inspect_image(text("tag")).await)?.and_then(|i| i.id);
        let (image, policy) = if here.as_deref() == Some(text("id")) {
            run.log.line(format!("{name}: {} (kept as {})", text("ref"), text("tag")));
            (text("tag"), "never")
        } else if !text("digest").is_empty() {
            run.log.line(format!("{name}: {} (pulled if missing)", text("digest")));
            (text("digest"), "missing")
        } else {
            let place = if m.is_local() { "this server" } else { &m.row.name };
            bail!(
                "The image service {name} ran in that deployment ({}) is no longer on {place}: Serve keeps the images of the last deployments only (set in the server's settings). It cannot be rolled back to exactly.",
                text("ref")
            );
        };
        let s = services.get_mut(name).and_then(Value::as_object_mut).with_context(|| format!("Service {name} is missing from the recorded compose file."))?;
        s.insert("image".into(), json!(image));
        s.insert("pull_policy".into(), json!(policy));
        s.shift_remove("build");
    }
    for name in services.keys().filter(|n| !images.contains_key(*n)) {
        run.log.line(format!("{name}: ran no container in that deployment; left as the file has it"));
    }
    Ok(Value::Object(doc).to_string())
}

/// The image each service runs after a deploy, kept under Serve's own tag so that a rollback finds it.
async fn record_images(m: &Machine, s: &Service, deployment_id: &str, content: &str, before: &Map<String, Value>) -> anyhow::Result<Map<String, Value>> {
    let doc = read(content)?;
    let is_built = |name: &str| doc["services"][name].get("build").is_some_and(|b| !b.is_null());
    let mut out = Map::new();
    for c in containers(m, &s.slug, format!("{}={}", label::SERVICE, s.id)).await? {
        let Some(name) = label_of(&c, "com.docker.compose.service").filter(|n| !out.contains_key(*n)) else { continue };
        let info = m.docker.inspect_image(c.image_id.as_deref().unwrap_or_default()).await?;
        let id = info.id.unwrap_or_default();
        let old = before.get(name);
        let named = old.and_then(|o| o["ref"].as_str()).or(c.image.as_deref()).unwrap_or_default();
        let tag = snapshot_tag(&s.slug, deployment_id, name);
        docker::tag(&m.docker, &id, &tag).await?;
        // A built image is only where it was built.
        let digest = match old {
            Some(o) => o["digest"].clone(),
            None if is_built(name) => Value::Null,
            None => json!(digest_of(named, &info.repo_digests.unwrap_or_default())),
        };
        out.insert(name.to_owned(), json!({ "ref": named, "id": id, "digest": digest, "tag": tag }));
    }
    Ok(out)
}

/* The deploy */

struct Rollback {
    commit: Option<String>,
    mode: String,
    content: String,
    file: Option<String>,
    images: Map<String, Value>,
}

async fn rollback_of(run: &Run, dep: &Deployment) -> anyhow::Result<Option<Rollback>> {
    let Some(id) = &dep.rollback_of else { return Ok(None) };
    let old = Deployment::load(&run.app, id).await?.filter(|o| o.service_id == dep.service_id).context("The deployment to roll back to no longer exists.")?;
    if let Some(why) = rollback_problem(&old.status, old.commit_sha.as_deref(), old.compose_snapshot.as_ref()) {
        bail!(why);
    }
    let of_commit = old.commit_sha.as_ref().filter(|c| !c.is_empty()).map(|c| format!(" (commit {})", c.chars().take(7).collect::<String>()));
    run.log.step(format!("Rolling back to deployment {}{}", old.id.chars().take(8).collect::<String>(), of_commit.unwrap_or_default()));
    dep.same_commit(&run.app, id).await?;
    let snap = old.compose_snapshot.unwrap_or_default();
    let text = |key: &str| snap[key].as_str().map(str::to_owned);
    Ok(Some(Rollback {
        commit: old.commit_sha,
        mode: text("mode").unwrap_or_default(),
        content: text("content").unwrap_or_default(),
        file: text("file"),
        images: image::object(snap["images"].clone()),
    }))
}

/// Where the files of a stack are on this machine, and what they say.
struct Files {
    /// The folder of the compose file.
    dir: PathBuf,
    /// The folder that goes to another server.
    root: PathBuf,
    content: String,
    /// The compose file's place in the repository.
    file: Option<String>,
    /// What git tracks; None for a file written in Serve.
    tracked: Option<Vec<String>>,
}

async fn check_out(run: &Run, s: &mut Service, dep: &Deployment, back: Option<&Rollback>, env: &mut env::Env, home: &Path) -> anyhow::Result<Files> {
    let (app, log) = (&run.app, &run.log);
    let mut source = s.source().clone();
    if source["type"] != "git" {
        bail!("Compose from git needs a git source.");
    }
    let commit = back.and_then(|b| b.commit.as_deref());
    log.step(commit.map_or_else(|| "Cloning repository".into(), |c| format!("Checking out commit {}", c.chars().take(7).collect::<String>())));
    let root = home.join("repo");
    let found = run
        .cancel
        .or(log.lines(|lines| {
            let (source, root, id, organization) = (&mut source, &root, &s.id, &s.organization_id);
            async move {
                clone::mend_login(app, id, source, organization, &lines).await?;
                // Updated in place: mounted folders beside the files keep their data.
                clone::update(app, &clone::Wanted { source, organization_id: Some(organization), submodules: true }, root, commit, &lines).await
            }
        }))
        .await
        .map_err(|e| match commit {
            Some(c) => anyhow::anyhow!("Could not check out commit {c} ({e:#}). The git host may not serve commits by id, or the commit is gone from the repository."),
            None => e,
        })?;
    if back.is_none() {
        dep.found_commit(app, &found, source["branch"].as_str().unwrap_or("main")).await?;
    }
    s.source = Some(source);
    let compose = s.compose.clone().unwrap_or_default();
    let own = compose["path"].as_str().filter(|p| !p.is_empty()).unwrap_or("docker-compose.yml");
    let wanted = back.and_then(|b| b.file.as_deref()).unwrap_or(own);
    let mut path = inside(&root, wanted, "Compose file path")?;
    const NAMES: [&str; 4] = ["docker-compose.yml", "docker-compose.yaml", "compose.yaml", "compose.yml"];
    if back.is_none() && !path.exists() && path.file_name().is_some_and(|n| NAMES.iter().any(|x| n == *x)) {
        // Any of the usual names is fine; one that someone chose is not guessed at.
        if let Some(other) = NAMES.iter().map(|n| path.with_file_name(n)).find(|p| p.exists()) {
            log.line(format!("{own} not found; using {}", other.strip_prefix(&root).unwrap_or(&other).display()));
            path = other;
        }
    }
    let missing = || format!("Compose file {wanted} not found in the repository.");
    if !path.is_file() {
        bail!(missing());
    }
    if !outside(&root, std::slice::from_ref(&path)).await?.is_empty() {
        bail!("Compose file {wanted} points outside the repository.");
    }
    let read_now = fs::read_to_string(&path).await.with_context(missing)?;
    let content = back.map_or(read_now, |b| b.content.clone());
    let file = path.strip_prefix(&root)?.to_string_lossy().into_owned();
    let dir = path.parent().unwrap_or(&root).to_owned();
    if back.is_none() {
        let beside = file.rsplit_once('/').map_or("", |(dir, _)| dir);
        match config_file::read(&root, beside, None).await? {
            None if dep.trigger != "redeploy" => config_file::forget(run, s).await?,
            None => {}
            Some(f) if dep.trigger == "redeploy" => log.line(format!("Redeploy: {} is not applied again, so changes made in the dashboard stay. Deploy to apply it.", f.path)),
            Some(f) => {
                let how = How { deployment_id: Some(&dep.id), commit: Some(&found.sha), compose_services: service_names(&content), ..How::default() };
                if config_file::apply(run, s, &f, how).await? {
                    *env = env::resolve(app, &s.id).await?;
                    log.hide(&env.secrets);
                    env.stop_on_failed()?;
                }
            }
        }
        config_file::require_variables(s, env)?;
    }
    // Docker reads these on the server, and follows links.
    let doc = Value::Object(read(&content)?);
    let escaping = outside(&root, &files::local_paths(&doc, &dir)).await?;
    if !escaping.is_empty() {
        let names = escaping.iter().map(|p| p.strip_prefix(&root).unwrap_or(p).display().to_string()).collect::<Vec<_>>().join(", ");
        bail!("The compose file uses paths that lead outside the repository: {names}");
    }
    scope_dockerfiles(&files::dockerfiles(&doc, &dir), &cache_scope(&app.cipher, &s.organization_id), &root).await?;
    if compose["mode"] == "git" {
        // So that the dashboard knows its services and ports.
        save(app, s, json!({ "content": content })).await?;
    }
    Ok(Files { dir, root, content, file: Some(file), tracked: Some(found.files) })
}

/// Changes parts of the stack's settings, over what someone may have saved meanwhile.
async fn save(app: &App, s: &mut Service, patch: Value) -> sqlx::Result<()> {
    sqlx::query("update service set compose = compose || $2 where id = $1").bind(&s.id).bind(&patch).execute(&app.db).await?;
    if let (Some(c), Value::Object(patch)) = (&mut s.compose, patch) {
        patch.into_iter().for_each(|(k, v)| c[k] = v);
    }
    Ok(())
}

/// Checked at every deploy, also for files that were saved before a rule existed: only Root may use options that
/// reach the server, and only when one of its admins set the stack up.
async fn check_rights(app: &App, s: &mut Service, dep: &Deployment, content: &str) -> anyhow::Result<()> {
    let others: Vec<(String, Option<String>, bool)> =
        sqlx::query_as("select slug, hostname, environment_id = $2 from service where id <> $1").bind(&s.id).bind(&s.environment_id).fetch_all(&app.db).await?;
    let slugs: Vec<&str> = others.iter().map(|o| o.0.as_str()).collect();
    let hosts: Vec<&str> = others.iter().filter(|o| o.2).filter_map(|o| o.1.as_deref()).filter(|h| !h.is_empty()).collect();
    let first = |all: &[String]| all.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
    let clashes = security::name_clashes(content, &slugs, &hosts);
    if !clashes.is_empty() {
        bail!("The compose file uses names of other services: {}", first(&clashes));
    }
    let issues = security::issues(content);
    if issues.is_empty() {
        return Ok(());
    }
    let compose = s.compose.clone().unwrap_or_default();
    let is_root = settings::root_organization(&app.db).await.ok().flatten().as_ref() == Some(&s.organization_id);
    if compose["hostAccess"] != true || !is_root {
        bail!(
            "The compose file uses options only admins of the Root organization may set up: {}. An admin of the Root organization can save the stack's compose settings to allow them.",
            first(&issues)
        );
    }
    // A file from git changes with every push: a new option needs such an admin once.
    let added: Vec<String> = issues.iter().filter(|i| !list(&compose, "hostAccessIssues").iter().any(|a| a == i.as_str())).cloned().collect();
    if added.is_empty() {
        return Ok(());
    }
    let admin = match &dep.created_by {
        Some(user) => is_instance_admin(&app.db, user).await.unwrap_or(false),
        None => false,
    };
    if !admin {
        bail!("The compose file asks for host-level options no admin of the Root organization has deployed yet: {}. Such an admin deploys it once to approve them.", first(&added));
    }
    Ok(save(app, s, json!({ "hostAccessIssues": issues })).await?)
}

/// Every variable of the file has a value: one that is not set would silently be empty.
fn check_variables(content: &str, vars: &Vars) -> anyhow::Result<()> {
    let used = variables(content);
    let unset: Vec<&str> = used.iter().filter(|v| !v.has_default && !vars.contains_key(&v.name)).map(|v| v.name.as_str()).collect();
    if !unset.is_empty() {
        let (what, it) = if unset.len() == 1 { ("a variable that is", "it") } else { ("variables that are", "them") };
        bail!("The compose file uses {what} not set: {}. Add {it} in Variables (an empty value is fine if that is intended), then deploy again.", unset.join(", "));
    }
    let empty: Vec<String> = used
        .iter()
        .filter(|v| v.required && vars.get(&v.name).is_some_and(String::is_empty))
        .map(|v| v.message.as_ref().map_or_else(|| v.name.clone(), |m| format!("{} ({m})", v.name)))
        .collect();
    if !empty.is_empty() {
        bail!("The compose file needs a value for {}. Fill {} in Variables, then deploy again.", empty.join(", "), if empty.len() == 1 { "it" } else { "them" });
    }
    Ok(())
}

/// postgres:18 and newer keep their data elsewhere, and do not start with the old mount.
fn check_postgres(content: &str) -> anyhow::Result<()> {
    for (name, s) in read(content)?["services"].as_object().into_iter().flatten() {
        let image = s["image"].as_str().unwrap_or_default();
        let short = image.strip_prefix("docker.io/").unwrap_or(image);
        let Some(tag) = short.strip_prefix("library/").unwrap_or(short).strip_prefix("postgres") else { continue };
        let digits: String = tag.trim_start_matches(':').chars().take_while(char::is_ascii_digit).collect();
        let major = if matches!(tag, "" | ":latest" | ":alpine") { 99 } else { digits.parse().unwrap_or(0) };
        let target = |v: &Value| v.as_str().and_then(|t| t.split(':').nth(1)).or_else(|| v["target"].as_str()).map(str::to_owned);
        if major >= 18 && list(s, "volumes").iter().any(|v| target(v).as_deref() == Some("/var/lib/postgresql/data")) {
            bail!(
                "Service {name} runs {image}, which stores its data in /var/lib/postgresql. Change the volume target from /var/lib/postgresql/data to /var/lib/postgresql, then deploy again."
            );
        }
    }
    Ok(())
}

/// A range for the stack's own network, kept with it. The one it has is changed when another network took it.
async fn subnet(run: &Run, s: &mut Service, m: &Machine) -> anyhow::Result<String> {
    let own = format!("{}_default", s.slug);
    let nets = m.docker.list_networks(None::<query::ListNetworksOptions>).await?;
    let used: Vec<String> = nets.into_iter().filter(|n| n.name.as_ref() != Some(&own)).filter_map(|n| n.ipam?.config).flatten().filter_map(|c| c.subnet).collect();
    if let Some(now) = s.compose.as_ref().and_then(|c| c["subnet"].as_str()).filter(|n| !n.is_empty()) {
        if !used.iter().any(|u| u == now) {
            return Ok(now.to_owned());
        }
        run.log.line(format!("Subnet {now} is now used by another network; choosing a new one"));
    }
    // One at a time, so that two stacks do not pick the same.
    let mut tx = run.app.db.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve:compose-subnet'))").execute(&mut *tx).await?;
    let mut all: Vec<String> =
        sqlx::query_scalar("select compose->>'subnet' from service where type = 'compose' and id <> $1 and compose->>'subnet' <> ''").bind(&s.id).fetch_all(&mut *tx).await?;
    all.extend(used);
    let picked = docker::stack_subnet(&all).context("No free private subnet left for this stack.")?;
    sqlx::query("update service set compose = jsonb_set(compose, '{subnet}', to_jsonb($2::text)) where id = $1").bind(&s.id).bind(&picked).execute(&mut *tx).await?;
    tx.commit().await?;
    if let Some(c) = &mut s.compose {
        c["subnet"] = json!(picked);
    }
    Ok(picked)
}

/// The files of a stack go to its server. A file git no longer tracks goes there too: it would still be read.
async fn upload(m: &Machine, files: &Files, home: &str) -> anyhow::Result<String> {
    let root = format!("{home}/{}", if files.tracked.is_some() { "repo" } else { "compose" });
    let note = format!("{home}/.serve-uploaded-files.json");
    if let Some(now) = &files.tracked {
        let before: Vec<String> = m.read_text(&note).await.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let gone = clone::stale(&before, now);
        if !gone.is_empty() {
            m.remove_inside(&root, &gone).await?;
        }
    }
    m.upload_dir(&files.root.to_string_lossy(), &root).await?;
    if let Some(now) = &files.tracked {
        m.write(&note, serde_json::to_string(now)?, None).await?;
    }
    let rest = files.dir.strip_prefix(&files.root)?.to_string_lossy().into_owned();
    Ok(if rest.is_empty() { root } else { format!("{root}/{rest}") })
}

/// Deploys a stack. The compose file it ran, as it was written.
pub async fn deploy(run: &Run, s: &mut Service, dep: &Deployment, m: &Arc<Machine>) -> anyhow::Result<String> {
    let (app, log) = (&run.app, &run.log);
    let back = rollback_of(run, dep).await?;
    let compose = s.compose.clone().filter(Value::is_object).context("This stack has no compose file.")?;
    let mode = back.as_ref().map_or_else(|| compose["mode"].as_str().unwrap_or("inline").to_owned(), |b| b.mode.clone());
    let mut env = env::resolve(app, &s.id).await?;
    log.hide(&env.secrets);
    env.stop_on_failed()?;
    let home = data_dir().join("services").join(&s.id);
    let files = if mode == "git" {
        Box::pin(check_out(run, s, dep, back.as_ref(), &mut env, &home)).await?
    } else {
        let content = back.as_ref().map_or_else(|| compose["content"].as_str().unwrap_or_default().to_owned(), |b| b.content.clone());
        Files { dir: home.join("compose"), root: home.join("compose"), content, file: None, tracked: None }
    };
    let raw = &files.content;
    let content = match &back {
        Some(b) => pinned(run, m, raw, &b.images).await?,
        None => raw.clone(),
    };
    check_rights(app, s, dep, raw).await?;
    run.cancel.check()?;
    // A stack is one copy: replica references mean the first and only one.
    let mut vars = refs::replica_env(&env.runtime, 0, 1, &env.literal);
    vars.shift_remove("SERVE_REPLICA_INDEX");
    vars.shift_remove("SERVE_REPLICA_COUNT");
    check_variables(&content, &vars)?;
    check_postgres(&content)?;
    let subnet = subnet(run, s, m).await?;
    let network = networks::ensure(m, &s.environment_id).await?;
    let stack = s.compose.clone().unwrap_or_default();
    let (ports, isolated) = (list(&stack, "ports"), stack["isolated"] == true);
    check_ports(m, ports, &s.id, None).await?;
    if !isolated {
        mesh::before_start(run, s, &m.row.id, None).await;
    }
    let doc = transform(&content, &s.slug, &s.id, &subnet, ports, isolated)?;
    let own_net = doc["networks"]["default"]["name"].as_str().map_or_else(|| format!("{}_default", s.slug), str::to_owned);
    // Compose removes the network of a stack when its settings change; the proxy would keep it from that.
    networks::leave(m, &m.proxy_container(), &own_net).await?;
    let columns = format!("select {} from domain d where d.service_id = $1", Domain::COLUMNS);
    let domains: Vec<Domain> = sqlx::query_as(sqlx::AssertSqlSafe(columns)).bind(&s.id).fetch_all(&app.db).await?;
    let main = main_service(&content, vars::primary(&domains).and_then(|d| d.compose_service.as_deref()));
    let text = scope_caches(&serde_json::to_string_pretty(&doc)?, &cache_scope(&app.cipher, &s.organization_id));
    fs::create_dir_all(&files.dir).await?;
    files::write(&files.dir.join(FILE), text, 0o644).await?;
    files::write(&files.dir.join(".env"), env_file(&vars), 0o600).await?;
    sqlx::query("update deployment set status = 'deploying' where id = $1").bind(&dep.id).execute(&app.db).await?;
    crate::deploy::queue::report_commit(&app.db, &dep.id).await;
    super::run::set_status(app, &s.id, "deploying").await?;
    let dir = if m.is_local() {
        files.dir.to_string_lossy().into_owned()
    } else {
        log.step(format!("Uploading the project to {}", m.row.name));
        run.cancel.or(upload(m, &files, &m.path(&format!("services/{}", s.id)))).await?
    };
    let stack =
        Stack { slug: &s.slug, dir, network: (!isolated).then_some(network.as_str()), main: main.map(|n| (n, aliases(&s.slug, s.hostname.as_deref()))), pull: dep.pull_images };
    log.step(format!("Starting {} compose services", service_names(&content).len()));
    let started = Box::pin(up(run, m, &stack)).await;
    if isolated {
        // Also after a failure: the old version may still run.
        if let Err(e) = docker::join(&m.docker, &m.proxy_container(), &own_net).await {
            log.line(format!("Could not attach the proxy to {own_net}: {e:#}"));
        } else if docker::found(m.docker.inspect_network(&own_net, None).await)?.is_none() {
            log.line(format!("Network {own_net} was not found; domains of this stack cannot be routed."));
        }
    }
    started?;
    let recorded = async {
        let images = record_images(m, s, &dep.id, raw, back.as_ref().map_or(&Map::new(), |b| &b.images)).await?;
        let mut snapshot = json!({ "mode": mode, "content": raw, "images": images });
        if let Some(file) = &files.file {
            snapshot["file"] = json!(file);
        }
        sqlx::query("update deployment set compose_snapshot = $2 where id = $1").bind(&dep.id).bind(snapshot).execute(&app.db).await?;
        prune(app, s, m, &images).await
    };
    if let Err(e) = recorded.await {
        log.line(format!("Could not record the images of this deployment, so it cannot be rolled back to: {e:#}"));
    }
    sqlx::query("update service set current_deployment_id = $2, status = 'running', up_during_deploy = false where id = $1").bind(&s.id).bind(&dep.id).execute(&app.db).await?;
    mesh::after_start(run, &m.row.id).await;
    log.step("Routing traffic");
    match proxy::sync_service(app, &s.id, None).await {
        Ok(_) => log.line("Proxy updated"),
        Err(e) => log.line(format!("Warning: proxy update failed: {e:#}")),
    }
    Ok(files.content)
}

/// Keeps the images of the newest deployments, as many as the server is set to.
async fn prune(app: &App, s: &Service, m: &Machine, now: &Map<String, Value>) -> anyhow::Result<()> {
    let recent: Vec<Value> = sqlx::query_scalar(
        "select compose_snapshot from deployment where service_id = $1 and status = 'success' and compose_snapshot is not null order by created_at desc limit $2",
    )
    .bind(&s.id)
    .bind(i64::from(m.row.image_retention.max(1)))
    .fetch_all(&app.db)
    .await?;
    let kept = recent.iter().filter_map(|r| r["images"].as_object()).chain([now]);
    let keep: Vec<String> = kept.flat_map(Map::values).filter_map(|i| i["tag"].as_str().map(str::to_owned)).collect();
    image::prune_tags(&m.docker, &format!("serve/compose/{}", s.slug), &keep).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms() {
        let file = "services:\n  web:\n    image: a\n    labels: [x=y]\n    depends_on:\n      job: { condition: service_completed_successfully }\n    networks: [front]\n  job:\n    image: b\n  db:\n    image: c\n    restart: always\n    network_mode: host\nnetworks:\n  front:\n";
        let ports = [json!({ "service": "web", "host": 8080, "container": 80, "protocol": "tcp", "bindAddress": "127.0.0.1" })];
        let get = |isolated| Value::Object(transform(file, "st-1", "s", "10.210.0.0/24", &ports, isolated).unwrap());
        let plain = get(false);
        let web = &plain["services"]["web"];
        assert_eq!((&web["restart"], &plain["services"]["job"]["restart"], &plain["services"]["db"]["restart"]), (&json!("unless-stopped"), &Value::Null, &json!("always")));
        assert_eq!(web["labels"], json!(["x=y", "serve.managed=true", "serve.service=s", "serve.slug=st-1", "serve.kind=compose"]));
        assert_eq!(web["ports"], json!([{ "target": 80, "published": "8080", "protocol": "tcp", "mode": "host", "host_ip": "127.0.0.1" }]));
        assert_eq!((&web["networks"], &plain["networks"]["default"]["ipam"]["config"][0]["subnet"]), (&json!(["front"]), &json!("10.210.0.0/24")));
        let own = get(true);
        assert_eq!(own["services"]["web"]["networks"], json!({ "front": null, "default": { "aliases": ["st-1-web"] } }));
        assert_eq!((&own["services"]["db"]["networks"], &own["networks"]["default"]["labels"]["serve.stack-network"]), (&Value::Null, &json!("s")));
        assert!(transform("a: 1", "s", "s", "x", &[], false).is_err());
    }

    #[test]
    fn values_stay_as_they_are() {
        let vars = Vars::from_iter([("A", "x ${B} \"$"), ("B", "it's \"$5\"\n\\")].map(|(k, v)| (k.to_owned(), v.to_owned())));
        assert_eq!(env_file(&vars), "A='x ${B} \"$'\nB=\"it's \\\"\\$5\\\"\\n\\\\\"\n");
    }

    #[test]
    fn checks() {
        let get = |f: &str, v: &[(&str, &str)]| check_variables(f, &v.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()).map_err(|e| e.to_string());
        assert!(get("a: ${X}", &[]).unwrap_err().starts_with("The compose file uses a variable that is not set: X. Add it"));
        assert!(get("a: ${X:-1} ${Y}", &[("Y", "")]).is_ok());
        assert!(get("a: ${X:?Give one}", &[("X", "")]).unwrap_err().contains("X (Give one)"));
        let postgres = |image: &str| check_postgres(&format!("services:\n  db:\n    image: {image}\n    volumes: ['d:/var/lib/postgresql/data']\n")).is_err();
        assert!(postgres("postgres:18-alpine") && postgres("docker.io/library/postgres") && !postgres("postgres:17") && !postgres("postgres-exporter:20"));
        assert_eq!(digest_of("nginx:1", &["x/y@sha256:1".into(), "nginx@sha256:2".into()]).as_deref(), Some("nginx@sha256:2"));
        assert_eq!(main_service("services: { b: {}, a: {} }", Some("a")).as_deref(), Some("a"));
        assert_eq!(main_service("services: { b: {}, a: {} }", Some("c")).as_deref(), Some("b"));
        assert!(snapshot_tag("s", "d", &"x".repeat(200)).len() < 60);
    }
}
