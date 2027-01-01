//! Deploys of apps; new containers start beside the old ones, and visitors move over once they are healthy.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, bail};
use bollard::{
    models::{ContainerSummary, ContainerUpdateBody},
    query_parameters::StopContainerOptionsBuilder,
};
use futures_util::future::join_all;
use serde_json::{Value, json};
use tokio::{sync::watch, time::timeout};

use super::{
    Cancelled, Run, args,
    container::{self, Spec, aliases, body, restart_policy, wait_healthy},
    handoff::Handoff,
    image::{self, Deployment, Native, Part, ensure_on, is_built, platform, prepare},
    volumes::{self, list},
};
use crate::{
    App, backups,
    common::settings,
    dashboard::{Service, distribution::normalized},
    docker::{self, label, networks, registries::Registry, removed},
    machine::Machine,
    mesh, proxy,
    variables::{
        env::{self, Env},
        refs,
        vars::Vars,
    },
};

/// One line per server in a deployment's `targets`.
struct Targets {
    list: Vec<Value>,
    dep: String,
}

impl Targets {
    fn set(&mut self, server: &str, status: &str, error: Option<&str>) {
        if let Some(t) = self.list.iter_mut().find(|t| t["serverId"] == server) {
            t["status"] = json!(status);
            if let Some(e) = error {
                t["error"] = json!(e.chars().take(500).collect::<String>());
            }
        }
    }

    async fn save(&self, app: &App) -> sqlx::Result<()> {
        if self.list.len() > 1 {
            sqlx::query("update deployment set targets = $2 where id = $1").bind(&self.dep).bind(json!(self.list)).execute(&app.db).await?;
        }
        Ok(())
    }
}

/// A server a deployment runs on, asked first whether it is there. One that is being set up is waited for.
pub async fn connect(run: &Run, id: &str, role: &str) -> anyhow::Result<Arc<Machine>> {
    let status = async || sqlx::query_scalar::<_, String>("select status from server where id = $1").bind(id).fetch_optional(&run.app.db).await;
    let mut now = status().await?.with_context(|| format!("The {role} server no longer exists. Choose another one in Settings → Servers & registry."))?;
    if now == "validating" {
        run.log.line(format!("Waiting for the {role} server to finish setting up…"));
        for _ in 0..300 {
            run.cancel.sleep(Duration::from_secs(3)).await?;
            now = status().await?.unwrap_or_default();
            if now != "validating" {
                break;
            }
        }
        run.app.machines.forget(id).await;
    }
    let m = run.app.machine(id).await?;
    let name = &m.row.name;
    if !m.is_local() {
        if matches!(now.as_str(), "pending" | "validating") {
            bail!("{name} is not set up yet. Validate it in Servers first.");
        }
        run.cancel.or(async { m.docker.ping().await.map_err(|e| anyhow::anyhow!("Could not reach {name}: {}", docker::reason(&e))) }).await?;
    }
    docker::ensure_network(&m.docker, &m.network()).await?;
    run.log.line(format!("Connected to {name}{}", if m.is_local() { String::new() } else { format!(" ({})", m.row.host) }));
    Ok(m)
}

/// What only services of Root may use, by what this one uses.
async fn check_rights(app: &App, s: &Service) -> anyhow::Result<()> {
    let r = &s.runtime;
    let any = |key: &str| !list(r, key).is_empty();
    let uses: Vec<&str> = [
        (list(r, "volumes").iter().any(|v| v["kind"] == "bind"), "host path mounts"),
        (any("ports"), "published host ports"),
        (r["privileged"] == true || any("capAdd"), "privileged mode or extra capabilities"),
        (any("securityOpt"), "security options"),
        (!matches!(r["gpus"], Value::Null | Value::Bool(false)) || any("devices"), "GPUs or host devices"),
        (list(r, "volumes").iter().any(|v| v["external"] == true) || any("networks"), "volumes or networks made outside Serve"),
    ]
    .into_iter()
    .filter_map(|(used, name)| used.then_some(name))
    .collect();
    if !uses.is_empty() && settings::root_organization(&app.db).await.ok().flatten().as_ref() != Some(&s.organization_id) {
        bail!("Only services of the Root organization may use {}. Remove them in the service settings.", uses.join(", "));
    }
    Ok(())
}

/// Builds for servers of another CPU type than the build server's, each on one of them, at the same time.
async fn side_builds(run: &Run, s: &Service, dep: &Deployment, build: &Arc<Machine>, all: &[Arc<Machine>], commit: &watch::Receiver<Option<String>>) -> Vec<Native> {
    let mut out: Vec<Native> = Vec::new();
    let Some(own) = platform(build).await else { return out };
    let kinds = join_all(all.iter().map(|m| platform(m))).await;
    for (m, kind) in all.iter().zip(kinds) {
        let Some(kind) = kind.filter(|k| *k != own && !out.iter().any(|n| n.platform == *k)) else { continue };
        let run = run.on(&m.row.name);
        run.log.line(format!("{} is {kind} and {} is {own}: building the {kind} image on {} at the same time.", m.row.name, build.row.name, m.row.name));
        let (tell, done) = watch::channel(None);
        let part = Part::Other { server: m.row.id.clone(), commit: commit.clone() };
        let (mut s, dep, machine) = (s.clone(), dep.clone(), m.clone());
        tokio::spawn(async move {
            let network = image::network_for(&run, &s, &machine).await;
            let made = prepare(&run, &mut s, &dep, &machine, network.as_ref(), &part).await;
            tell.send_replace(Some(made.map(drop).map_err(|e| format!("{e:#}"))));
        });
        out.push(Native { machine: m.clone(), platform: kind, done });
    }
    out
}

pub async fn deploy(run: &Run, s: &mut Service, dep: &Deployment, own: &Arc<Machine>) -> anyhow::Result<()> {
    let (app, log) = (&run.app, &run.log);
    let spread = normalized(s);
    let source = s.source().clone();
    let built = is_built(&source);
    if built && !spread["registryId"].is_null() && spread["repository"].is_null() {
        bail!("Enter the repository to push to, like team/app.");
    }
    check_rights(app, s).await?;
    let registry = match spread["registryId"].as_str() {
        Some(id) => {
            let found = Registry::find(&app.db, &s.organization_id, id).await?;
            Some(found.context("The registry of this service was removed. Choose another one in Settings → Servers & registry.")?)
        }
        None => None,
    };
    let target = |m: &Machine, primary: bool| json!({ "serverId": m.row.id, "name": m.row.name, "primary": primary, "status": "pending" });
    let mut targets = Targets { list: vec![target(own, true)], dep: dep.id.clone() };
    let mut extras: Vec<Arc<Machine>> = Vec::new();
    let extra_ids: Vec<&str> = list(&spread, "extraServerIds").iter().filter_map(Value::as_str).collect();
    for id in &extra_ids {
        match connect(run, id, "extra").await {
            Ok(m) => {
                targets.list.push(target(&m, false));
                extras.push(m);
            }
            // One server that is down does not stop the others.
            Err(e) => {
                run.cancel.check()?;
                log.line(format!("Warning: skipping an extra server: {e:#}"));
                let name: Option<String> = sqlx::query_scalar("select name from server where id = $1").bind(id).fetch_optional(&app.db).await?;
                if let Some(name) = name {
                    targets.list.push(json!({ "serverId": id, "name": name, "primary": false, "status": "skipped", "error": format!("{e:#}") }));
                }
            }
        }
    }
    targets.save(app).await?;
    let build = match spread["buildServerId"].as_str().filter(|_| built && dep.rollback_of.is_none()) {
        Some(id) => connect(run, id, "build").await?,
        None => own.clone(),
    };
    let (tell, commit) = watch::channel(None);
    // Builds at the side stop with this deployment, and when the main one fails.
    let side = Run { cancel: run.cancel.child(), ..run.clone() };
    let guard = StopOnDrop(side.cancel.clone());
    let others: Vec<Arc<Machine>> = std::iter::once(own).chain(&extras).filter(|m| m.row.id != build.row.id).cloned().collect();
    let natives = if built && dep.rollback_of.is_none() && s.runtime["platform"].as_str().is_none_or(str::is_empty) && !others.is_empty() {
        side_builds(&side, s, dep, &build, &others, &commit).await
    } else {
        Vec::new()
    };
    let network = if Arc::ptr_eq(&build, own) { image::network_for(run, s, own).await } else { None };
    let mut prepared = Box::pin(prepare(run, s, dep, &build, network.as_ref(), &Part::Main(tell))).await?;
    run.cancel.check()?;
    if let Some(r) = registry.as_ref().filter(|_| built && !prepared.rollback) {
        let pushed = image::push(run, s, dep, &spread, r, &prepared.image, &build.docker).await?;
        sqlx::query("update deployment set registry_image = $2 where id = $1").bind(&dep.id).bind(&pushed).execute(&app.db).await?;
        prepared.pushed = Some(pushed);
        run.cancel.check()?;
    }
    sqlx::query("update deployment set image = $2, status = 'deploying' where id = $1").bind(&dep.id).bind(&prepared.image).execute(&app.db).await?;
    crate::deploy::queue::report_commit(&app.db, &dep.id).await;
    super::run::set_status(app, &s.id, "deploying").await?;
    if let Some(port) = prepared.port.filter(|_| s.runtime["port"].as_i64().unwrap_or(0) == 0 && s.runtime["detectPort"] != false) {
        // Saved, so that domains lead there.
        sqlx::query("update service set runtime = jsonb_set(runtime, '{port}', to_jsonb($2::bigint)) where id = $1").bind(&s.id).bind(port).execute(&app.db).await?;
        s.runtime["port"] = json!(port);
        log.line(format!("Using detected port {port}"));
    }
    let mut env = env::resolve(app, &s.id).await?;
    log.hide(&env.secrets);
    env.stop_on_failed()?;
    let git: (Option<String>, Option<String>) = sqlx::query_as("select commit_sha, branch from deployment where id = $1").bind(&dep.id).fetch_one(&app.db).await?;
    for (key, value) in [("SOURCE_COMMIT", &git.0), ("SERVE_GIT_COMMIT", &git.0), ("SERVE_GIT_BRANCH", &git.1)] {
        if let Some(value) = value.as_ref().filter(|v| !v.is_empty()) {
            env.runtime.entry(key.into()).or_insert_with(|| value.clone());
        }
    }
    let total = refs::replicas_per_server(&s.runtime) * (1 + extra_ids.len());
    let short = refs::short_picks(&env.runtime, total);
    if !short.is_empty() {
        log.line(format!("Warning: replica.pick in {} has fewer values than the {total} replicas. The others get an empty value.", short.join(", ")));
    }
    if !env.missing.is_empty() {
        log.line(format!("Warning: unresolved variable references: {}", env.missing.join(", ")));
    }
    let native = async |m: &Machine| if natives.is_empty() { None } else { platform(m).await.and_then(|p| natives.iter().find(|n| n.platform == p)) };
    let holders: Vec<Arc<Machine>> = [&build, own].into_iter().chain(&extras).cloned().collect();
    if targets.list.len() > 1 {
        log.step(format!("Deploying to {}", own.row.name));
    }
    targets.set(&own.row.id, "deploying", None);
    targets.save(app).await?;
    let first = async {
        Box::pin(ensure_on(run, own, s, dep, &prepared, registry.as_ref(), &holders, native(own).await)).await?;
        let declared = volumes::declared(&own.docker, &prepared.image).await?;
        keep_volumes(run, s, &declared).await?;
        let on = On { run, s, dep, m: own, image: &prepared.image, env: &env, primary: true, offset: 0, total, declared: &declared, adopt: dep.adopt.as_deref() };
        Box::pin(on.start(async || Ok(()))).await?;
        anyhow::Ok(declared)
    };
    let declared = match first.await {
        Ok(declared) => declared,
        Err(e) => {
            targets.set(&own.row.id, "failed", Some(&format!("{e:#}")));
            targets.save(app).await?;
            return Err(e);
        }
    };
    targets.set(&own.row.id, "success", None);
    targets.save(app).await?;
    // The others at once. One that fails keeps its old version, and the deployment is a success with a warning.
    let list_of_targets = tokio::sync::Mutex::new(targets);
    let note = async |id: &str, status: &str, error: Option<&str>| {
        let mut t = list_of_targets.lock().await;
        t.set(id, status, error);
        t.save(app).await
    };
    let each = extras.iter().map(async |m| {
        let id = &m.row.id;
        let run = run.on(&m.row.name);
        let mut s = s.clone();
        note(id, "deploying", None).await?;
        let place = extra_ids.iter().position(|e| e == id).unwrap_or(0) + 1;
        let done = async {
            run.log.step(format!("Deploying to {}", m.row.name));
            Box::pin(ensure_on(&run, m, &mut s, dep, &prepared, registry.as_ref(), &holders, native(m).await)).await?;
            let offset = place * refs::replicas_per_server(&s.runtime);
            let on = On { run: &run, s: &s, dep, m, image: &prepared.image, env: &env, primary: false, offset, total, declared: &declared, adopt: None };
            Box::pin(on.start(async || Ok(note(id, "success", None).await?))).await
        };
        match done.await {
            Ok(()) => note(id, "success", None).await?,
            Err(e) => {
                let why = format!("{e:#}");
                run.log.line(format!("Failed: {why}"));
                note(id, "failed", Some(&why)).await?;
            }
        }
        // The service's own server sends visitors to the ones that run the new version.
        if let Err(e) = proxy::sync_service(app, &s.id, Some(&own.row.id)).await {
            run.log.line(format!("Warning: load balancing on {}: {e:#}", own.row.name));
        }
        anyhow::Ok(())
    });
    for done in join_all(each).await {
        done?;
    }
    drop(guard);
    let targets = list_of_targets.into_inner();
    let failed: Vec<&Value> = targets.list.iter().filter(|t| t["status"] != "success").collect();
    if !failed.is_empty() {
        let text = |t: &Value, key: &str| t[key].as_str().unwrap_or_default().to_owned();
        let names = failed.iter().map(|t| text(t, "name")).collect::<Vec<_>>().join(", ");
        log.line(format!("Warning: not running the new version on {names}. Those servers keep the previous version."));
        let why = failed.iter().map(|t| format!("{}: {}", text(t, "name"), t["error"].as_str().map_or_else(|| text(t, "status"), str::to_owned))).collect::<Vec<_>>().join("; ");
        let why: String = format!("Not deployed to {why}").chars().take(4000).collect();
        sqlx::query("update deployment set error = $2 where id = $1").bind(&dep.id).bind(why).execute(&app.db).await?;
    }
    if !Arc::ptr_eq(&build, own) && !extras.iter().any(|m| m.row.id == build.row.id) {
        tidy(image::prune(app, s, &build, &prepared.image).await);
    }
    Ok(())
}

struct StopOnDrop(super::Cancel);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Old images that stay only take room.
fn tidy(done: anyhow::Result<()>) {
    if let Err(e) = done {
        tracing::warn!("Old images were not removed: {e:#}");
    }
}

/// Paths an image keeps data in get a named volume, saved with the service: Docker's own would be new and empty
/// after each deploy.
async fn keep_volumes(run: &Run, s: &mut Service, declared: &[String]) -> anyhow::Result<()> {
    let missing = volumes::missing(declared, list(&s.runtime, "volumes"));
    if missing.is_empty() {
        return Ok(());
    }
    let path = |v: &Value| v["mountPath"].as_str().unwrap_or_default().to_owned();
    let replicas = refs::replicas_per_server(&s.runtime);
    if replicas > 1 {
        let paths = missing.iter().map(path).collect::<Vec<_>>().join(", ");
        run.log.line(format!(
            "Warning: the image stores data in {paths}. Each of the {replicas} replicas keeps its own copy, lost on the next deploy. Add a volume in Persistent storage to keep it."
        ));
        return Ok(());
    }
    for v in &missing {
        let name = volumes::name(&s.slug, v["source"].as_str().unwrap_or_default());
        run.log.line(format!("The image stores data in {}: kept in volume {name} across deploys.", path(v)));
    }
    let add = json!(missing);
    sqlx::query("update service set runtime = jsonb_set(runtime, '{volumes}', coalesce(runtime->'volumes', '[]') || $2) where id = $1")
        .bind(&s.id)
        .bind(&add)
        .execute(&run.app.db)
        .await?;
    let mut all = list(&s.runtime, "volumes").to_vec();
    all.extend(missing);
    s.runtime["volumes"] = json!(all);
    Ok(())
}

fn label_of<'a>(c: &'a ContainerSummary, key: &str) -> Option<&'a str> {
    c.labels.as_ref()?.get(key).map(String::as_str)
}

fn name_of(c: &ContainerSummary) -> String {
    let name = c.names.as_ref().and_then(|n| n.first()).map(|n| n.trim_start_matches('/').to_owned());
    name.unwrap_or_else(|| c.id.as_deref().unwrap_or_default().chars().take(12).collect())
}

fn id_of(c: &ContainerSummary) -> &str {
    c.id.as_deref().unwrap_or_default()
}

/// Running containers of others, without the one that is taken over.
async fn others(m: &Machine, service_id: &str, adopt: Option<&str>) -> anyhow::Result<Vec<ContainerSummary>> {
    let all = m.docker.list_containers(None::<bollard::query_parameters::ListContainersOptions>).await?;
    Ok(all.into_iter().filter(|c| label_of(c, label::SERVICE) != Some(service_id) && Some(id_of(c)) != adopt).collect())
}

/// Another container has a port already.
pub async fn check_ports(m: &Machine, ports: &[Value], service_id: &str, adopt: Option<&str>) -> anyhow::Result<()> {
    if ports.is_empty() {
        return Ok(());
    }
    let all = others(m, service_id, adopt).await?;
    for p in ports {
        let own = p["bindAddress"].as_str().filter(|a| !a.is_empty() && *a != "0.0.0.0");
        let holds = |c: &&ContainerSummary| {
            c.ports.iter().flatten().any(|x| {
                let ip = x.ip.as_deref().unwrap_or("0.0.0.0");
                x.public_port.map(i64::from) == p["host"].as_i64()
                    && x.typ.is_some_and(|t| p["protocol"] == t.to_string().as_str())
                    && (matches!(ip, "0.0.0.0" | "::") || own.is_none_or(|o| o == ip))
            })
        };
        if let Some(c) = all.iter().find(holds) {
            bail!("Port {} is already used by the container {} on {}. Choose another port in Domains & ports.", p["host"], name_of(c), m.row.name);
        }
    }
    Ok(())
}

/// Data made outside Serve that another container uses: two on the same data break it.
pub async fn check_data(m: &Machine, sources: &[&str], service_id: &str, adopt: Option<&str>) -> anyhow::Result<()> {
    if sources.is_empty() {
        return Ok(());
    }
    for c in others(m, service_id, adopt).await? {
        if let Some(used) = c.mounts.iter().flatten().find_map(|x| x.name.as_deref().into_iter().chain(x.source.as_deref()).find(|n| sources.contains(n))) {
            bail!("The data in {used} is used by the running container {}. Stop it, or move it into the project, before deploying.", name_of(&c));
        }
    }
    Ok(())
}

/// A deployment on one server.
struct On<'a> {
    run: &'a Run,
    s: &'a Service,
    dep: &'a Deployment,
    m: &'a Machine,
    image: &'a str,
    env: &'a Env,
    /// The service's own server: it runs the commands around a deploy and marks the deployment current.
    primary: bool,
    /// This server's first replica, and all of them on all servers.
    offset: usize,
    total: usize,
    /// Paths the image declares with VOLUME.
    declared: &'a [String],
    adopt: Option<&'a Handoff>,
}

impl On<'_> {
    fn vars(&self, index: usize) -> Vars {
        let mut env = self.env.runtime.clone();
        env.extend(self.env.replicas.get(&(index + 1)).cloned().unwrap_or_default());
        refs::replica_env(&env, index, self.total, &self.env.literal)
    }

    /// Starts the containers, waits for them, moves visitors over and retires the old version. `switch`: runs when
    /// the new ones are healthy.
    async fn start(&self, switch: impl AsyncFnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
        let Self { run, s, dep, m, .. } = *self;
        let (app, log, d, r) = (&run.app, &run.log, &m.docker, &s.runtime);
        let (mounts, ports) = (list(r, "volumes"), list(r, "ports"));
        let old: Vec<ContainerSummary> = docker::of_service(d, &s.id, true).await?.into_iter().filter(|c| label_of(c, label::DEPLOYMENT) != Some(&dep.id)).collect();
        let replicas = refs::replicas_per_server(r);
        let stateful = volumes::stateful(self.declared, mounts);
        let paths = || stateful.iter().filter_map(|v| v["mountPath"].as_str()).collect::<Vec<_>>().join(", ");
        // Host ports and data that two copies must not share: the old version stops first.
        let recreate = r["deployStrategy"] == "recreate";
        let stop_first = !ports.is_empty() || recreate || !stateful.is_empty();
        let copied = self.adopt.filter(|a| a.is_copy());
        let adopt = self.adopt.filter(|a| !a.is_copy());
        let adopt_first = adopt.is_some() && (stop_first || mounts.iter().any(|v| v["kind"] != "file"));
        let policy = match adopt {
            Some(a) => a.policy(d).await?,
            None => None,
        };
        if !stateful.is_empty() && replicas > 1 {
            log.line(format!("Warning: the {replicas} replicas share the data in {}. Most databases need exactly one; use 1 replica unless the app supports this.", paths()));
        }
        check_ports(m, ports, &s.id, adopt.map(|a| a.container_id.as_str())).await?;
        let outside: Vec<&str> = mounts.iter().filter(|v| v["external"] == true).filter_map(|v| v["source"].as_str()).collect();
        check_data(m, &outside, &s.id, self.adopt.map(|a| a.container_id.as_str())).await?;
        if !sqlx::query_scalar::<_, bool>("select exists (select 1 from service where id = $1)").bind(&s.id).fetch_one(&app.db).await? {
            return Err(Cancelled("The service was deleted".into()).into());
        }
        let network = networks::ensure(m, &s.environment_id).await?;
        volumes::prepare(m, &s.id, mounts, log).await?;
        mesh::before_start(run, s, &m.row.id, Some(&dep.id)).await;
        let fresh = dep.rollback_of.is_none();
        if self.primary && fresh {
            backups::before_deploy(run, list(r, "backupBeforeDeploy")).await?;
        }
        let command = |key: &str| r[key].as_str().filter(|c| !c.is_empty());
        if let Some(command) = command("preDeployCommand").filter(|_| self.primary) {
            if fresh {
                log.step("Running the pre-deploy command");
                self.before(command, &network).await?;
                run.cancel.check()?;
            } else {
                log.line("Skipping the pre-deploy command for a rollback");
            }
        }
        let stop_wait = |default: i32| r["stopTimeout"].as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(default);
        if stop_first && !old.is_empty() {
            log.line(if recreate {
                "Stopping the previous version first (recreate strategy)".into()
            } else if !ports.is_empty() {
                "Stopping the previous version first because host ports are published".into()
            } else {
                format!("Stopping the previous version first: it keeps data in {}, which two copies must not use at once", paths())
            });
            for c in &old {
                let _ = d.stop_container(id_of(c), Some(StopContainerOptionsBuilder::default().t(stop_wait(10)).build())).await;
            }
        }
        let (mut started, mut taken) = (Vec::new(), false);
        let begin = async {
            if let Some(a) = copied.filter(|a| !a.volumes.is_empty()) {
                log.step(format!("Copying the data of {}", a.name));
                a.copy_volumes(d, &s.id, log).await?;
            }
            if let Some(a) = adopt.filter(|_| adopt_first) {
                log.step(format!("Taking over from {}", a.name));
                taken = true;
                a.retire(d, log, stop_wait(30)).await?;
            }
            if r["swappiness"].is_number() && d.info().await.ok().and_then(|i| i.cgroup_version).is_some_and(|v| v.to_string() == "2") {
                log.line(format!("Note: {} uses cgroup v2, which has no per-container swappiness. That setting is ignored there.", m.row.name));
            }
            log.step(format!("Starting {replicas} container{}", if replicas > 1 { "s" } else { "" }));
            // Data an earlier version kept in a volume without a name.
            let newest = old.iter().filter(|c| label_of(c, label::KIND) == Some("app")).max_by_key(|c| c.created);
            if let Some(newest) = newest.filter(|_| !stateful.is_empty()) {
                volumes::keep_nameless(d, &s.slug, &s.id, &stateful, newest, log).await?;
                run.cancel.check()?;
            }
            for i in 0..replicas {
                let name = format!("{}-{}-{}", s.slug, &dep.id[..dep.id.len().min(6)], i + 1);
                removed::remove(&app.db, d, &name, 0).await?;
                let env = self.vars(self.offset + i);
                let spec = Spec { name: &name, env: &env, aliases: aliases(&s.slug, s.hostname.as_deref()), ..self.spec("app", &network, &env, r) };
                started.push(container::start(m, &spec).await?);
                log.line(format!("Started {name}"));
            }
            log.step("Waiting for healthchecks");
            for done in join_all(started.iter().map(|id| wait_healthy(run, m, id, r, &network))).await {
                done?;
            }
            log.line("All containers are healthy");
            run.cancel.check()
        };
        if let Err(e) = Box::pin(begin).await {
            // Back to how it was.
            for id in &started {
                note(removed::remove(&app.db, d, id, 0).await);
            }
            if let Some(a) = adopt.filter(|_| taken) {
                log.line(format!("Putting {} back", a.name));
                note(a.restore(d, policy, log).await);
            }
            if stop_first && !old.is_empty() {
                log.line("Restarting the previous version");
                let policy = serde_json::from_value(restart_policy(r["restartPolicy"].as_str().unwrap_or("unless-stopped"))).ok();
                for c in &old {
                    let _ = d.update_container(id_of(c), ContainerUpdateBody { restart_policy: policy.clone(), ..ContainerUpdateBody::default() }).await;
                    note(d.start_container(id_of(c), None).await.map_err(Into::into));
                }
            }
            return Err(e);
        }
        if self.primary {
            sqlx::query("update service set current_deployment_id = $2, status = 'running', up_during_deploy = false where id = $1")
                .bind(&s.id)
                .bind(&dep.id)
                .execute(&app.db)
                .await?;
        }
        switch().await?;
        mesh::after_start(run, &m.row.id).await;
        log.step("Routing traffic");
        match proxy::sync_service(app, &s.id, Some(&m.row.id)).await {
            Ok(_) => log.line("Proxy updated"),
            Err(e) => log.line(format!("Warning: proxy update failed: {e:#}")),
        }
        if let Some(a) = adopt.filter(|_| !adopt_first) {
            log.step(format!("Taking over from {}", a.name));
            a.retire(d, log, stop_wait(15)).await?;
        }
        if !old.is_empty() {
            let mut seconds = 0;
            if !stop_first {
                let drain = r["drainSeconds"].as_u64().unwrap_or(3);
                let time = if drain > 0 { format!(" for {drain}s") } else { String::new() };
                log.line(format!("Draining {} old container{}{time}", old.len(), if old.len() > 1 { "s" } else { "" }));
                tokio::time::sleep(Duration::from_secs(drain)).await;
                seconds = stop_wait(15);
            }
            for done in join_all(old.iter().map(|c| removed::remove(&app.db, d, id_of(c), seconds))).await {
                if let Err(e) = done {
                    log.line(format!("Warning: an old container stays: {e:#}"));
                }
            }
        }
        tidy(image::prune(app, s, m, self.image).await);
        if let (Some(command), Some(id)) = (command("postDeployCommand").filter(|_| self.primary && fresh), started.first()) {
            log.step("Running the post-deploy command");
            self.after(id, command).await;
        }
        Ok(())
    }

    fn spec<'b>(&'b self, kind: &'b str, network: &'b str, env: &'b Vars, runtime: &'b Value) -> Spec<'b> {
        Spec {
            name: "",
            image: self.image,
            slug: &self.s.slug,
            service_id: &self.s.id,
            deployment_id: Some(&self.dep.id),
            kind,
            env,
            runtime,
            aliases: Vec::new(),
            network,
            cmd: None,
            healthcheck: None,
            timing: container::Timing::default(),
            more_binds: Vec::new(),
        }
    }

    fn command_limit(&self) -> Duration {
        Duration::from_secs(self.s.runtime["healthcheckTimeout"].as_u64().unwrap_or(900).max(60))
    }

    /// Runs the pre-deploy command in a container of the new image. One that fails stops the deployment.
    async fn before(&self, command: &str, network: &str) -> anyhow::Result<()> {
        let mut runtime = self.s.runtime.clone();
        for (key, v) in [("ports", json!([])), ("restartPolicy", json!("no")), ("command", Value::Null)] {
            runtime[key] = v;
        }
        let env = self.vars(0);
        let spec = Spec { cmd: Some(args(["sh", "-c", command])), ..self.spec("predeploy", network, &env, &runtime) };
        let body = body(&spec, &self.m.path(&format!("services/{}", self.s.id)))?;
        let ran = docker::run_once(&self.m.docker, body, |line| self.run.log.line(line));
        let ran = async { timeout(self.command_limit(), ran).await.context("The pre-deploy command timed out.")? };
        let (code, _) = self.run.cancel.or(ran).await?;
        if code != 0 {
            bail!("The pre-deploy command exited with code {code}. The previous version keeps running.");
        }
        self.run.log.line("Pre-deploy command finished");
        Ok(())
    }

    /// Runs the post-deploy command in a new container. It never fails a deployment.
    async fn after(&self, container: &str, command: &str) {
        let log = &self.run.log;
        let ran = self.run.cancel.or(async {
            let ran = log.lines(|lines| async move { crate::docker::exec::run(&self.m.docker, container, command, Some(lines)).await });
            Ok(timeout(self.command_limit(), ran).await)
        });
        log.line(match ran.await {
            Ok(Ok(Ok(0))) => "Post-deploy command finished".to_owned(),
            Ok(Ok(Ok(code))) => format!("Warning: the post-deploy command exited with code {code}. The new version keeps running."),
            Ok(Ok(Err(e))) => format!("Warning: the post-deploy command could not run: {e:#}. The new version keeps running."),
            Ok(Err(_)) => "Warning: the post-deploy command timed out. The new version keeps running.".into(),
            Err(e) => format!("Warning: the post-deploy command was stopped: {e:#}. The new version keeps running."),
        });
    }
}

/// Something of the way back that did not work: the first error is the one people read.
fn note(done: anyhow::Result<()>) {
    if let Err(e) = done {
        tracing::warn!("While putting the previous version back: {e:#}");
    }
}
