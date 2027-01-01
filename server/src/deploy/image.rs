//! The image of a deployment: built, pulled or used again, and brought to every server it runs on.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, bail};
use bollard::{Docker, auth::DockerCredentials, query_parameters as query};
use futures_util::{StreamExt, TryStreamExt};
use regex::Regex;
use serde_json::{Map, Value, json};
use sqlx::FromRow;
use tokio::{sync::watch, time::Instant};
use tokio_util::io::{ReaderStream, StreamReader};

use super::{
    Run, archive,
    builders::Build,
    config_file::{self, File, How},
    files::{cache_scope, inside, outside},
    handoff::Handoff,
    network::{self, Network},
    size,
};
use crate::{
    App,
    dashboard::Service,
    deploy::queue::NO_UPLOAD,
    docker,
    docker::{
        networks,
        registries::{self, Registry},
    },
    git::clone,
    instance::{self, data_dir},
    machine::Machine,
    variables::env::{self, Env},
};

/// Uploads per service whose files are kept.
pub const KEPT_UPLOADS: i64 = 5;

/// A deployment's row, as far as a deploy reads it.
#[derive(Debug, Clone, FromRow)]
pub struct Deployment {
    pub id: String,
    pub service_id: String,
    pub trigger: String,
    pub status: String,
    pub commit_sha: Option<String>,
    pub branch: Option<String>,
    pub image: Option<String>,
    pub registry_image: Option<String>,
    pub rollback_of: Option<String>,
    pub upload: Option<Value>,
    pub pull_images: bool,
    pub created_by: Option<String>,
    pub adopt: Option<sqlx::types::Json<Handoff>>,
    pub compose_snapshot: Option<Value>,
}

impl Deployment {
    pub async fn load(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(
            "select id, service_id, trigger, status, commit_sha, commit_message, commit_author, branch, image, registry_image, rollback_of, upload, pull_images, created_by, adopt,
               compose_snapshot from deployment where id = $1",
        )
        .bind(id)
        .fetch_optional(&app.db)
        .await
    }

    /// Records what was checked out.
    pub async fn found_commit(&self, app: &App, c: &clone::Checkout, branch: &str) -> sqlx::Result<()> {
        sqlx::query("update deployment set commit_sha = $2, commit_message = $3, commit_author = $4, branch = $5 where id = $1")
            .bind(&self.id)
            .bind(&c.sha)
            .bind(&c.message)
            .bind(&c.author)
            .bind(branch)
            .execute(&app.db)
            .await?;
        crate::deploy::queue::report_commit(&app.db, &self.id).await;
        Ok(())
    }

    /// The same as an earlier deployment ran.
    pub async fn same_commit(&self, app: &App, of: &str) -> sqlx::Result<()> {
        sqlx::query(
            "update deployment d set commit_sha = o.commit_sha, commit_message = o.commit_message, commit_author = o.commit_author, branch = o.branch,
               registry_image = o.registry_image from deployment o where d.id = $1 and o.id = $2",
        )
        .bind(&self.id)
        .bind(of)
        .execute(&app.db)
        .await?;
        crate::deploy::queue::report_commit(&app.db, &self.id).await;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct Prepared {
    /// The tag every server runs: serve/<slug>:<deployment>.
    pub image: String,
    pub port: Option<i64>,
    /// Where other servers pull it; None when it never left its server.
    pub pushed: Option<String>,
    pub rollback: bool,
}

/// Which build of a deployment this is. Builds side by side build one commit.
pub enum Part {
    /// Tells the others the commit it found.
    Main(watch::Sender<Option<String>>),
    /// For a server of another CPU type, in a folder of its own.
    Other { server: String, commit: watch::Receiver<Option<String>> },
}

pub fn repository(slug: &str) -> String {
    format!("serve/{slug}")
}

/// Whether an image is made here, not pulled.
pub fn is_built(source: &Value) -> bool {
    matches!(source["type"].as_str(), Some("git" | "dockerfile" | "upload"))
}

/// "linux/arm64" of what a server or an image calls it.
pub fn platform_of(architecture: &str) -> Option<&'static str> {
    match architecture.to_lowercase().as_str() {
        "x86_64" | "amd64" => Some("linux/amd64"),
        "aarch64" | "arm64" => Some("linux/arm64"),
        a if a == "arm" || a.starts_with("armv7") => Some("linux/arm/v7"),
        _ => None,
    }
}

pub async fn platform(m: &Machine) -> Option<&'static str> {
    platform_of(&m.docker.info().await.ok()?.architecture?)
}

/// Whether a platform is not the server's own: it runs then, but slowly.
async fn is_foreign(run: &Run, m: &Machine, wanted: Option<&str>) -> bool {
    let (Some(wanted), Some(own)) = (wanted, platform(m).await) else { return false };
    if own == wanted {
        return false;
    }
    let name = &m.row.name;
    run.log.line(format!("Warning: {name} is {own} and this service uses {wanted}. It runs under emulation, which is slow and needs QEMU (binfmt) on the server."));
    true
}

/// The first TCP port an image listens on.
async fn port_of(d: &Docker, image: &str) -> Option<i64> {
    let ports = d.inspect_image(image).await.ok()?.config?.exposed_ports?;
    ports.iter().filter_map(|p| p.strip_suffix("/tcp")?.parse().ok()).min()
}

/* Pulling */

/// Why another try can help; None: it cannot.
fn passes(why: &str, just_pushed: bool) -> Option<&'static str> {
    static OVER: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)denied|unauthorized|no matching manifest").expect("the pattern is valid"));
    static LATE: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i): not found|manifest unknown").expect("the pattern is valid"));
    static BUSY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)too many requests|server misbehaving|bad gateway|service unavailable|gateway time-?out|i/o timeout|handshake timeout|connection (reset|refused)|unexpected EOF|Client\.Timeout|deadline exceeded")
            .expect("the pattern is valid")
    });
    // Two fetches of the same layers at a time: the one that ends first can take them away from the other.
    if ["lease does not exist", "content digest"].iter().any(|w| why.contains(w)) {
        Some("another download took its layers")
    } else if OVER.is_match(why) {
        None
    } else if LATE.is_match(why) {
        just_pushed.then_some("the registry may not show a new push yet")
    } else {
        BUSY.is_match(why).then_some("the registry had a problem that can pass")
    }
}

/// These often run seconds after something pushed the image.
pub fn runs_after_push(trigger: &str) -> bool {
    matches!(trigger, "deploy-hook" | "webhook" | "api" | "cli")
}

/// Pulls an image, and tries again for a minute when that can help.
pub async fn pull(run: &Run, d: &Docker, image: &str, login: Option<DockerCredentials>, platform: Option<&str>, just_pushed: bool) -> anyhow::Result<()> {
    let mut waits = [5, 10, 15, 30].into_iter();
    loop {
        let login = login.clone();
        let done = run.cancel.or(run.log.lines(|lines| async move { docker::pull_once(d, image, login, platform, Some(&lines)).await })).await;
        let Err(e) = done else { return Ok(()) };
        run.cancel.check()?;
        let said = format!("{e:#}");
        let (Some(why), Some(wait)) = (passes(&said, just_pushed), waits.next()) else { return Err(e) };
        run.log.line(said.lines().next().unwrap_or_default());
        run.log.line(format!("Trying again in {wait} seconds: {why}."));
        run.cancel.sleep(Duration::from_secs(wait)).await?;
    }
}

/// The login for an image: its saved registry's, else the one stored with the service.
pub async fn pull_login(run: &Run, organization_id: &str, source: &Value) -> anyhow::Result<Option<DockerCredentials>> {
    let text = |key: &str| source[key].as_str().filter(|v| !v.is_empty());
    if let Some(id) = text("registryId") {
        return match Registry::find(&run.app.db, organization_id, id).await? {
            Some(r) => Ok(Some(r.credentials(&run.app)?)),
            None => {
                run.log.line("The registry this image used was removed: pulling without a login.");
                Ok(None)
            }
        };
    }
    let password = text("registryPassword").and_then(|p| run.app.cipher.decrypt(p));
    let (Some(username), Some(password)) = (text("registryUsername"), password) else { return Ok(None) };
    let host = registries::split(text("image").unwrap_or_default()).0;
    Ok(Some(DockerCredentials { username: Some(username.into()), password: Some(password), serveraddress: Some(registries::login_address(&host)), ..DockerCredentials::default() }))
}

/// Whether the server has an image, for this platform when one is given.
async fn has(d: &Docker, image: &str, wanted: Option<&str>) -> anyhow::Result<bool> {
    let Some(info) = docker::found(d.inspect_image(image).await)? else { return Ok(false) };
    let own = format!("{}/{}", info.os.unwrap_or_default(), info.architecture.unwrap_or_default());
    // An ARM image names its version too.
    Ok(wanted.is_none_or(|w| w == own || w.strip_prefix(&own).is_some_and(|rest| rest.strip_prefix('/') == info.variant.as_deref())))
}

/// Pulls the service's image onto a server (or uses the one there) and gives it the deployment's tag.
async fn bring_source(run: &Run, s: &Service, dep: &Deployment, m: &Machine, target: &str) -> anyhow::Result<()> {
    let source = s.source();
    let image = source["image"].as_str().unwrap_or_default();
    let (name, tag) = docker::with_tag(image);
    let full = if image.contains('@') { image.to_owned() } else { format!("{name}:{tag}") };
    let wanted = s.runtime["platform"].as_str().filter(|p| !p.is_empty());
    let foreign = is_foreign(run, m, wanted).await;
    let d = &m.docker;
    if s.runtime["pullPolicy"] == "missing" && !dep.pull_images && has(d, &full, wanted).await? {
        run.log.line(format!("Using {image} already on {} (pull policy: if missing)", m.row.name));
    } else {
        run.log.line(format!("Pulling {image}{}", wanted.map(|p| format!(" for {p}")).unwrap_or_default()));
        let login = pull_login(run, &s.organization_id, source).await?;
        pull(run, d, &full, login, wanted, runs_after_push(&dep.trigger)).await?;
    }
    docker::tag(d, &full, target).await?;
    if foreign {
        // A shared tag (alpine:3) must not lead to another platform for everything else there.
        docker::untag(d, &full).await;
    }
    Ok(())
}

/* Building */

/// The environment's network, for a build on the service's own server. Without it the build goes on.
pub async fn network_for(run: &Run, s: &Service, m: &Machine) -> Option<Network> {
    if !is_built(s.source()) || s.r#type != "app" {
        return None;
    }
    let found = async {
        let name = networks::ensure(m, &s.environment_id).await?;
        let hosts = network::hosts(m, &name).await?;
        anyhow::Ok(Network { name, hosts })
    };
    found.await.inspect_err(|e| run.log.line(format!("Build steps cannot reach this environment's services: {e:#}"))).ok()
}

/// A key of all that a build of a commit depends on. It is on the image as a label, so it is keyed: variables
/// may hold secrets.
fn build_key(app: &App, s: &Service, settings: &Value, env: &Env, commit: &str) -> String {
    let source = s.source();
    let mut settings = settings.as_object().cloned().unwrap_or_default();
    for key in ["noCache", "noCacheOnce", "buildTimeoutMinutes", "watchPaths"] {
        settings.shift_remove(key);
    }
    let mut vars: Vec<(&String, &String)> = env.build.iter().collect();
    vars.sort();
    let all = json!({
        "v": 2, "serve": instance::version(), "commit": commit, "repository": source["repository"], "branch": source["branch"], "settings": settings, "env": vars,
        "platform": s.runtime["platform"],
    });
    app.cipher.keyed(&all.to_string())
}

/// The newest image of the service built with the same key: (tag, its deployment).
async fn built_before(s: &Service, d: &Docker, key: &str) -> anyhow::Result<Option<(String, Option<String>)>> {
    let filters = HashMap::from([("label", vec![format!("{}={}", docker::label::SERVICE, s.id), format!("{}={key}", docker::label::BUILD_KEY)])]);
    let mut images = d.list_images(Some(query::ListImagesOptionsBuilder::default().filters(&filters).build())).await?;
    images.sort_by_key(|i| std::cmp::Reverse(i.created));
    let own = format!("{}:", repository(&s.slug));
    Ok(images.into_iter().find_map(|i| Some((i.repo_tags.iter().find(|t| t.starts_with(&own))?.clone(), i.labels.get(docker::label::DEPLOYMENT).cloned()))))
}

/// The folder of a build; it goes with it.
struct Work(PathBuf);

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Work {
    async fn empty(&self) -> anyhow::Result<()> {
        let _ = tokio::fs::remove_dir_all(&self.0).await;
        Ok(tokio::fs::create_dir_all(&self.0).await?)
    }
}

/// Stops a build that takes too long.
struct Limit(tokio::task::JoinHandle<()>);

impl Drop for Limit {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn limit(cancel: &super::Cancel, settings: &Value) -> Option<Limit> {
    let minutes = settings["buildTimeoutMinutes"].as_u64().filter(|m| *m > 0)?;
    let cancel = cancel.clone();
    Some(Limit(tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(minutes * 60)).await;
        cancel.time_out(format!("The build exceeded {minutes} minutes."));
    })))
}

fn with(settings: &Value, source: &Value, once: bool) -> Value {
    let mut out = settings.clone();
    if out["noCache"] == true || once {
        out["noCache"] = json!(true);
    }
    if source["type"] == "dockerfile" {
        for (key, v) in [("builder", "dockerfile"), ("dockerfile", "Dockerfile"), ("rootDir", "/")] {
            out[key] = json!(v);
        }
    }
    out
}

/// Makes the image on a server: builds it, pulls it, or takes an earlier one. Other servers get it later, with
/// `ensure_on`. The service gets what serve.json changed.
pub async fn prepare(run: &Run, s: &mut Service, dep: &Deployment, m: &Machine, network: Option<&Network>, part: &Part) -> anyhow::Result<Prepared> {
    let (app, log) = (&run.app, &run.log);
    let target = format!("{}:{}", repository(&s.slug), dep.id);
    let made = |port| Prepared { image: target.clone(), port, pushed: None, rollback: false };
    if let Some(id) = &dep.rollback_of {
        let old = Deployment::load(app, id).await?.and_then(|o| Some((o.image.clone().filter(|i| !i.is_empty())?, o)));
        let (image, old) = old.context("The image for that deployment was cleaned up and can no longer be restored.")?;
        let from = old.registry_image.as_ref().map(|r| format!(" ({r})")).unwrap_or_default();
        log.step(format!("Rolling back to deployment {}{from}", &old.id[..old.id.len().min(8)]));
        dep.same_commit(app, id).await?;
        return Ok(Prepared { image, port: None, pushed: old.registry_image, rollback: true });
    }
    let source = s.source().clone();
    let kind = source["type"].as_str().context("This service has no source configured.")?.to_owned();
    if kind == "upload" && dep.upload.is_none() {
        bail!(NO_UPLOAD);
    }
    if kind == "image" {
        log.step(format!("Getting {}", source["image"].as_str().unwrap_or_default()));
        bring_source(run, s, dep, m, &target).await?;
        return Ok(made(port_of(&m.docker, &target).await));
    }
    let platform = s.runtime["platform"].as_str().filter(|p| !p.is_empty()).map(str::to_owned);
    is_foreign(run, m, platform.as_deref()).await;
    let mut env = env::resolve(app, &s.id).await?;
    log.hide(&env.secrets);
    env.stop_on_failed()?;
    if !env.missing.is_empty() {
        log.line(format!("Warning: unresolved variable references (left empty): {}", env.missing.join(", ")));
    }
    let other = matches!(part, Part::Other { .. });
    let work = Work(data_dir().join("builds").join(match part {
        Part::Main(_) => dep.id.clone(),
        Part::Other { server, .. } => format!("{}-{server}", dep.id),
    }));
    let saved = s.build.clone().filter(Value::is_object).unwrap_or_else(crate::actions::services::rules::default_build);
    let once = saved["noCacheOnce"] == true;
    let mut settings = with(&saved, &source, once);
    if once && !other {
        let mut used = saved.clone();
        used["noCacheOnce"] = json!(false);
        sqlx::query("update service set build = $2 where id = $1").bind(&s.id).bind(&used).execute(&app.db).await?;
        s.build = Some(used);
    }
    // A build of its own stops alone when it takes too long.
    let build_run = Run { cancel: run.cancel.child(), ..run.clone() };
    let mut _timer = limit(&build_run.cancel, &settings);
    let done = async {
        let mut origin: Vec<(String, String)> = Vec::new();
        let mut label = |key: &str, value: &str| origin.push((key.into(), value.into()));
        let mut commit: Option<String> = None;
        if let Some(upload) = &dep.upload {
            unpack(&build_run, &source, upload, &settings, &work).await?;
            if let Some(sha) = &dep.commit_sha {
                label("org.opencontainers.image.revision", sha);
            }
            if let Some(branch) = &dep.branch {
                label(docker::label::BRANCH, branch);
            }
            commit = dep.commit_sha.clone().filter(|_| upload["dirty"] != true);
        } else if kind == "git" {
            log.step("Cloning repository");
            let sha = check_out(&build_run, s, dep, &settings, &work, part).await?;
            let source = s.source();
            let address = clone::address(source["repository"].as_str().unwrap_or_default());
            if let Ok(mut url) = url::Url::parse(&address) {
                // Never a login in a label.
                let _ = url.set_username("");
                let _ = url.set_password(None);
                label("org.opencontainers.image.source", url.as_str());
            }
            label("org.opencontainers.image.revision", &sha);
            label(docker::label::BRANCH, source["branch"].as_str().unwrap_or("main"));
            commit = Some(sha);
        } else {
            log.step("Preparing the Dockerfile");
            work.empty().await?;
            super::files::write(&work.0.join("Dockerfile"), source["content"].as_str().unwrap_or_default(), 0o644).await?;
        }
        if dep.upload.is_some() || kind == "git" {
            let beside = saved["dockerfile"].as_str().filter(|_| saved["builder"] == "dockerfile");
            let file = config_file::read(&work.0, saved["rootDir"].as_str().unwrap_or("/"), beside).await?;
            let sha = commit.as_deref().or(dep.commit_sha.as_deref());
            settings = apply_file(run, s, dep, file, &saved, &source, once, sha, &mut env, other).await?;
            // The file may give it another time.
            _timer = limit(&build_run.cancel, &settings);
        }
        if settings["noCache"] == true {
            log.line("Building without cache");
        }
        if let Some(sha) = commit.as_deref().filter(|_| kind == "git" && dep.upload.is_none()) {
            let key = build_key(app, s, &settings, &env, sha);
            label(docker::label::BUILD_KEY, &key);
            let before = if settings["noCache"] == true { None } else { built_before(s, &m.docker, &key).await? };
            if let Some((tag, by)) = before {
                let by = by.map_or_else(|| "before".into(), |d| d.chars().take(8).collect::<String>());
                log.line(format!("Using the image deployment {by} built from this commit with the same settings. Deploy without cache to build again."));
                docker::tag(&m.docker, &tag, &target).await?;
                return Ok(made(port_of(&m.docker, &target).await));
            }
        }
        build_run.cancel.check()?;
        let text = |key: &str| settings[key].as_str().filter(|v| !v.is_empty());
        let root = text("rootDir").unwrap_or("/");
        let dir = inside(&work.0, root, "Root directory")?;
        let dockerfile = inside(&dir, text("dockerfile").unwrap_or("Dockerfile"), "Dockerfile path")?;
        if !dir.is_dir() {
            bail!("Root directory \"{root}\" does not exist in the repository.");
        }
        if !outside(&work.0, &[dir.clone(), dockerfile]).await?.is_empty() {
            bail!("The root directory or Dockerfile path leads outside the repository.");
        }
        log.step(if m.is_local() { "Building image".into() } else { format!("Building image on {}", m.row.name) });
        let started = Instant::now();
        origin.extend([(docker::label::MANAGED, "true"), (docker::label::SERVICE, &s.id), (docker::label::DEPLOYMENT, &dep.id)].map(|(k, v)| (k.to_owned(), v.to_owned())));
        let build = Build {
            run: &build_run,
            machine: m,
            dir: &dir,
            image: &target,
            settings: &settings,
            env: &env.build,
            labels: origin,
            scope: &cache_scope(&app.cipher, &s.organization_id),
            platform: platform.as_deref(),
            network,
            commit: commit.as_deref(),
        };
        let port = Box::pin(build.build()).await?;
        log.line(format!("Build finished in {:.1}s", started.elapsed().as_secs_f64()));
        Ok(made(match port {
            Some(port) => Some(port),
            None => port_of(&m.docker, &target).await,
        }))
    };
    let done = Box::pin(done).await;
    // Told once more when the build stopped before it had a commit: nobody waits for one that never comes.
    if let Part::Main(tell) = part {
        tell.send_if_modified(|c| {
            c.is_none() && {
                *c = Some(String::new());
                true
            }
        });
    }
    done
}

/// Writes out an upload of the CLI.
async fn unpack(run: &Run, source: &Value, upload: &Value, _settings: &Value, work: &Work) -> anyhow::Result<()> {
    let log = &run.log;
    log.step("Unpacking the uploaded files");
    if source["type"] != "upload" {
        let instead = if source["type"] == "git" { "instead of the repository" } else { "built with the saved Dockerfile" };
        log.line(format!("A one-off deploy of files uploaded from the CLI, {instead}."));
    }
    let archive = upload["archive"].as_str().unwrap_or_default();
    if !crate::deploy::queue::upload_exists(archive) {
        bail!("The uploaded files were deleted (Serve keeps those of the last {KEPT_UPLOADS} uploads). Run serve deploy again.");
    }
    work.empty().await?;
    let done = run.cancel.or(archive::unpack(&data_dir().join("uploads").join(archive), &work.0)).await?;
    let files = format!("{} file{}", done.files, if done.files == 1 { "" } else { "s" });
    log.line(format!("{files}, {} unpacked{}", size(done.bytes), if upload["dirty"] == true { ", with changes that were not committed" } else { "" }));
    if source["type"] == "dockerfile" {
        super::files::write(&work.0.join("Dockerfile"), source["content"].as_str().unwrap_or_default(), 0o644).await?;
    }
    Ok(())
}

/// Clones the repository; its commit.
async fn check_out(run: &Run, s: &mut Service, dep: &Deployment, settings: &Value, work: &Work, part: &Part) -> anyhow::Result<String> {
    let (app, log) = (&run.app, &run.log);
    let mut source = s.source().clone();
    let submodules = settings["submodules"].as_bool().unwrap_or(true);
    let organization = s.organization_id.clone();
    let found = run
        .cancel
        .or(log.lines(|lines| {
            let (source, id, organization) = (&mut source, &s.id, &organization);
            async move {
                clone::mend_login(app, id, source, organization, &lines).await?;
                clone::clone(app, &clone::Wanted { source, organization_id: Some(organization), submodules }, &work.0, &lines).await
            }
        }))
        .await?;
    let branch = source["branch"].as_str().filter(|b| !b.is_empty()).unwrap_or("main").to_owned();
    s.source = Some(source);
    match part {
        Part::Main(tell) => {
            dep.found_commit(app, &found, &branch).await?;
            tell.send_replace(Some(found.sha.clone()));
        }
        Part::Other { commit, .. } => {
            let mut commit = commit.clone();
            let first = run.cancel.or(async { Ok(commit.wait_for(Option::is_some).await.ok().and_then(|c| c.clone())) }).await?;
            if first.is_some_and(|f| !f.is_empty() && f != found.sha) {
                bail!("{branch} moved to another commit during this deploy. Redeploy to build the same commit everywhere.");
            }
        }
    }
    Ok(found.sha)
}

/// Applies serve.json; the build settings after it.
#[expect(clippy::too_many_arguments, reason = "each is one thing of the build that asks")]
async fn apply_file(
    run: &Run,
    s: &mut Service,
    dep: &Deployment,
    file: Option<File>,
    saved: &Value,
    source: &Value,
    once: bool,
    commit: Option<&str>,
    env: &mut Env,
    other: bool,
) -> anyhow::Result<Value> {
    let again = dep.trigger == "redeploy";
    if other {
        // The main build saves it.
        let own = file.filter(|_| !again).map(|f| config_file::build_settings(s, saved, &f)).transpose()?;
        return Ok(with(own.as_ref().unwrap_or(saved), source, once));
    }
    let of_stack = s.config_file.as_ref().and_then(|c| c["path"].as_str()).is_some_and(|p| p.starts_with("serve-compose.yml"));
    match file {
        None if !again && !of_stack => config_file::forget(run, s).await?,
        None => {}
        Some(f) if again => run.log.line(format!("Redeploy: {} is not applied again, so changes made in the dashboard stay. Deploy to apply it.", f.path)),
        Some(f) => {
            let how = How { deployment_id: Some(&dep.id), commit, ..How::default() };
            if config_file::apply(run, s, &f, how).await? {
                *env = env::resolve(&run.app, &s.id).await?;
                run.log.hide(&env.secrets);
                env.stop_on_failed()?;
            }
        }
    }
    config_file::require_variables(s, env)?;
    Ok(with(s.build.as_ref().unwrap_or(saved), source, once))
}

/* On other servers */

/// Copies an image from one Docker to another: saved there, packed on the way, loaded here.
pub async fn copy(run: &Run, image: &str, from: &Docker, to: &Docker) -> anyhow::Result<()> {
    /// No data for this long, or no end after all was sent.
    const STILL: Duration = Duration::from_secs(120);
    const LOADING: Duration = Duration::from_secs(15 * 60);
    let (bytes, sent) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
    let source = {
        let (bytes, sent) = (bytes.clone(), sent.clone());
        let (from, image) = (from.clone(), image.to_owned());
        // Its own task holds the connection: the stream has to live as long as the upload.
        let (send, got) = tokio::sync::mpsc::channel(8);
        tokio::spawn(async move {
            let mut parts = from.export_image(&image).boxed();
            while let Some(part) = parts.next().await {
                if let Ok(part) = &part {
                    bytes.fetch_add(part.len() as u64, Ordering::Relaxed);
                }
                if send.send(part.map_err(|e| std::io::Error::other(docker::reason(&e)))).await.is_err() {
                    return;
                }
            }
            sent.store(true, Ordering::Relaxed);
        });
        futures_util::stream::unfold(got, |mut got| async { got.recv().await.map(|part| (part, got)) })
    };
    let packed = async_compression::tokio::bufread::GzipEncoder::with_quality(StreamReader::new(Box::pin(source)), async_compression::Level::Fastest);
    let options = query::ImportImageOptionsBuilder::default().quiet(true).build();
    let load = async {
        let mut said = to.import_image_stream(options, ReaderStream::with_capacity(packed, 256 * 1024), None).boxed();
        while let Some(event) = said.try_next().await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))? {
            if let Some(why) = event.error_detail.and_then(|e| e.message) {
                bail!(why);
            }
        }
        Ok(())
    };
    let watch = async {
        let (mut last, mut moved, mut told) = (0, Instant::now(), Instant::now());
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (now, over) = (bytes.load(Ordering::Relaxed), sent.load(Ordering::Relaxed));
            if now != last {
                (last, moved) = (now, Instant::now());
            }
            if told.elapsed() > Duration::from_secs(5) && !over {
                told = Instant::now();
                run.log.line(format!("Copied {} MB", now / 1_000_000));
            }
            if over && moved.elapsed() > LOADING {
                break anyhow::anyhow!("The other server took more than 15 minutes to load the copied image. Check its disk and Docker, then deploy again.");
            }
            if !over && moved.elapsed() > STILL {
                break anyhow::anyhow!("Copying the image stopped: nothing moved for 120 seconds. Check the connection to both servers and deploy again.");
            }
        }
    };
    run.cancel
        .or(async {
            tokio::select! {
                done = load => done,
                why = watch => Err(why),
            }
        })
        .await?;
    run.log.line(format!("Copied {} MB", bytes.load(Ordering::Relaxed) / 1_000_000));
    Ok(())
}

/// A build for servers of another CPU type, running on one of them.
#[derive(Clone)]
pub struct Native {
    pub machine: Arc<Machine>,
    pub platform: &'static str,
    pub done: watch::Receiver<Option<Result<(), String>>>,
}

impl Native {
    async fn wait(&self) -> Result<(), String> {
        let mut done = self.done.clone();
        done.wait_for(Option::is_some).await.map_or_else(|_| Err("it was stopped".into()), |d| d.clone().unwrap_or(Ok(())))
    }
}

/// Makes the deployment's image available on a server.
pub async fn ensure_on(
    run: &Run,
    m: &Arc<Machine>,
    s: &mut Service,
    dep: &Deployment,
    p: &Prepared,
    registry: Option<&Registry>,
    holders: &[Arc<Machine>],
    native: Option<&Native>,
) -> anyhow::Result<()> {
    let (log, d, name) = (&run.log, &m.docker, &m.row.name);
    let holders = match native {
        Some(n) => {
            let done = run.cancel.or(async { Ok(n.wait().await) }).await?;
            done.map_err(|e| anyhow::anyhow!("The {} build on {} failed: {e}", n.platform, n.machine.row.name))?;
            if n.machine.row.id == m.row.id {
                return Ok(());
            }
            std::slice::from_ref(&n.machine)
        }
        None => holders,
    };
    if docker::image_exists(d, &p.image).await? {
        return Ok(());
    }
    let mut found = Vec::new();
    for h in holders.iter().filter(|h| h.row.id != m.row.id) {
        if let Ok(info) = h.docker.inspect_image(&p.image).await {
            let of = platform_of(info.architecture.as_deref().unwrap_or_default());
            found.push((h, info.id.unwrap_or_default(), of));
        }
    }
    let own = platform(m).await;
    let wanted = s.runtime["platform"].as_str().filter(|p| !p.is_empty()).map(str::to_owned);
    let built = is_built(s.source()) && !p.rollback;
    if let (Some(own), Some(of)) = (own, found.first().and_then(|f| f.2))
        && native.is_none()
        && built
        && wanted.is_none()
        && own != of
    {
        log.line(format!("{name} is {own} and the image was built for {of}. Building it on {name} instead."));
        let commit: Option<Option<String>> = sqlx::query_scalar("select commit_sha from deployment where id = $1").bind(&dep.id).fetch_optional(&run.app.db).await?;
        let (_tell, commit) = watch::channel(Some(commit.flatten().unwrap_or_default()));
        let network = network_for(run, s, m).await;
        Box::pin(prepare(run, s, dep, m, network.as_ref(), &Part::Other { server: m.row.id.clone(), commit })).await?;
        return Ok(());
    }
    if let Some(pushed) = p.pushed.as_ref().filter(|_| native.is_none()) {
        log.line(format!("Pulling {pushed}"));
        is_foreign(run, m, wanted.as_deref()).await;
        let login = registry.map(|r| r.credentials(&run.app)).transpose()?;
        pull(run, d, pushed, login, wanted.as_deref(), true).await?;
        docker::tag(d, pushed, &p.image).await?;
        docker::untag(d, pushed).await;
        return Ok(());
    }
    if !p.rollback && s.source()["type"] == "image" {
        return bring_source(run, s, dep, m, &p.image).await;
    }
    // One of the server's own CPU type first.
    found.sort_by_key(|f| f.2 != own);
    let Some((from, id, of)) = found.into_iter().next() else {
        if p.rollback {
            bail!("The image for that deployment is on no server any more (cleaned up). Redeploy instead.");
        }
        bail!("The image is not on {name}, and no other server has it to copy.");
    };
    if docker::image_exists(d, &id).await? {
        docker::tag(d, &id, &p.image).await?;
        log.line(format!("The image is already on {name}"));
        return Ok(());
    }
    log.line(format!("Copying the image from {}", from.row.name));
    if let (Some(own), Some(of)) = (own, of)
        && own != of
    {
        log.line(format!("Warning: the image is {of} and {name} is {own}. It runs under emulation, which is slow and needs QEMU (binfmt) on the server."));
    }
    copy(run, &p.image, &from.docker, d).await
}

/// Pushes the image to the service's registry: the reference other servers pull.
pub async fn push(run: &Run, s: &Service, dep: &Deployment, spread: &Value, registry: &Registry, image: &str, d: &Docker) -> anyhow::Result<String> {
    let row: (Option<String>, Option<String>) = sqlx::query_as("select commit_sha, branch from deployment where id = $1").bind(&dep.id).fetch_one(&run.app.db).await?;
    let path = registries::repository(spread["repository"].as_str().unwrap_or_default());
    let path = path.context("Use a repository like team/app: lower-case letters, digits, dots, dashes and slashes.")?;
    let day = chrono::Utc::now().format("%Y%m%d").to_string();
    let tag = registries::render_tag(spread["tag"].as_str(), row.0.as_deref().unwrap_or_default(), &dep.id, row.1.as_deref().unwrap_or_default(), &s.slug, &day);
    let repo = format!("{}/{path}", registry.host);
    run.log.step(format!("Pushing {repo}:{tag} to {}", registry.name));
    let mut digest = None;
    let login = registry.credentials(&run.app)?;
    for tag in std::iter::once(tag.as_str()).chain((spread["tagLatest"] == true && tag != "latest").then_some("latest")) {
        let name = format!("{repo}:{tag}");
        docker::tag(d, image, &name).await?;
        let done = run.cancel.or(push_one(run, d, &repo, tag, login.clone())).await;
        // The name was only for the push.
        docker::untag(d, &name).await;
        digest = digest.or(done?);
    }
    run.log.line(format!("Pushed {repo}:{tag}{}", digest.as_ref().map(|d| format!(" ({d})")).unwrap_or_default()));
    Ok(digest.map_or_else(|| format!("{repo}:{tag}"), |d| format!("{repo}@{d}")))
}

async fn push_one(run: &Run, d: &Docker, repo: &str, tag: &str, login: DockerCredentials) -> anyhow::Result<Option<String>> {
    static DIGEST: LazyLock<Regex> = LazyLock::new(|| Regex::new("digest: (sha256:[a-f0-9]{64})").expect("the pattern is valid"));
    let mut events = d.push_image(repo, Some(query::PushImageOptionsBuilder::default().tag(tag).build()), Some(login)).boxed();
    let (mut digest, mut last) = (None, String::new());
    while let Some(event) = events.try_next().await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))? {
        if let Some(why) = event.error_detail.and_then(|e| e.message) {
            bail!(why);
        }
        let Some(status) = event.status.filter(|s| s != "Pushing") else { continue };
        if let Some(found) = DIGEST.captures(&status) {
            digest = Some(found[1].to_owned());
        }
        if status != last {
            run.log.line(&status);
            last = status;
        }
    }
    Ok(digest)
}

/// Keeps the newest images of a service for rollbacks, as many as the server is set to, and the current one.
pub async fn prune(app: &App, s: &Service, m: &Machine, current: &str) -> anyhow::Result<()> {
    let mut keep: Vec<String> = sqlx::query_scalar(
        "select image from (select image, created_at from deployment where service_id = $1 and status = 'success' order by created_at desc limit $2) d where image is not null",
    )
    .bind(&s.id)
    .bind(i64::from(m.row.image_retention.max(1)) + 1)
    .fetch_all(&app.db)
    .await?;
    keep.push(current.to_owned());
    prune_tags(&m.docker, &repository(&s.slug), &keep).await
}

/// Takes these names from a repository's images, all but the ones to keep.
pub async fn prune_tags(d: &Docker, repo: &str, keep: &[String]) -> anyhow::Result<()> {
    let filters = HashMap::from([("reference", vec![format!("{repo}:*")])]);
    let images = d.list_images(Some(query::ListImagesOptionsBuilder::default().filters(&filters).build())).await?;
    for tag in images.iter().flat_map(|i| &i.repo_tags).filter(|t| !keep.contains(t)) {
        docker::done(d.remove_image(tag, None::<query::RemoveImageOptions>, None).await, &[404, 409])?;
    }
    Ok(())
}

/// Labels and so on as a map.
pub fn object(v: Value) -> Map<String, Value> {
    if let Value::Object(o) = v { o } else { Map::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_try_helps() {
        assert!(passes("manifest for x: not found", false).is_none() && passes("manifest for x: not found", true).is_some());
        assert!(passes("pull access denied: not found", true).is_none() && passes("502 Bad Gateway", false).is_some() && passes("boom", true).is_none());
    }

    #[test]
    fn platforms() {
        assert_eq!(
            (platform_of("x86_64"), platform_of("aarch64"), platform_of("armv7l"), platform_of("riscv")),
            (Some("linux/amd64"), Some("linux/arm64"), Some("linux/arm/v7"), None)
        );
    }
}
