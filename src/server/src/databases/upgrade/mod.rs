//! A new version of a database that cannot open the old data. The data is copied first: the new version is filled
//! beside the old one and takes over only when both hold the same. The old one is cut off from its networks
//! meanwhile, so nothing written is lost, and its volume is kept. Whatever goes wrong, the old database runs again as
//! it was.

mod copy;
mod postgres;

use std::{collections::HashMap, time::Duration};

use anyhow::bail;
use bollard::{
    Docker,
    container::LogOutput,
    exec::{CreateExecOptions, StartExecResults},
    models::{ContainerInspectResponse, NetworkDisconnectRequest},
    query_parameters::{CreateContainerOptionsBuilder, RemoveContainerOptionsBuilder, RemoveVolumeOptions, RenameContainerOptionsBuilder, StopContainerOptionsBuilder},
};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, mpsc},
};

use super::plan::{File, Plan, data_path};
use crate::{
    App,
    common::ids::new_id,
    dashboard::Service,
    databases::engines::{engine, sh},
    deploy::{
        Cancel, Run,
        container::{Spec, aliases, body},
        log::Log,
        size, volumes,
        volumes::list,
    },
    docker::{self, exec::Marked, label, networks, removed},
    machine::Machine,
    variables::vars::Vars,
};

/// Old private names the database still answers to, noted on the new version while it is filled.
const NAMES: &str = "serve.old-names";
/// The engines whose data is copied for a new version.
const ENGINES: [&str; 4] = ["postgres", "mysql", "mariadb", "mongodb"];

fn new_name(s: &Service) -> String {
    format!("{}-upgrade", s.slug)
}

/// The old container, between the switch and the new one's first start.
fn old_name(s: &Service) -> String {
    format!("{}-before-upgrade", s.slug)
}

/// What works on the copy before the new version starts on it.
fn step_name(s: &Service) -> String {
    format!("{}-upgrade-step", s.slug)
}

/// The old version's configuration file, until the new version is up.
fn kept_file(file: &str) -> String {
    format!("{file}.before-upgrade")
}

/// What the switch left to tidy up once the new version runs.
pub struct Switched {
    old_volume: String,
    files: Vec<String>,
}

impl Switched {
    pub async fn finish(self, run: &Run, m: &Machine, s: &Service) -> anyhow::Result<()> {
        removed::remove(&run.app.db, &m.docker, &old_name(s), 0).await?;
        for f in &self.files {
            m.remove(&kept_file(f)).await?;
        }
        run.log.line(format!("The old data stays in volume {}. Delete it on the project page when you do not need it any more.", self.old_volume));
        Ok(())
    }
}

/// Called before a deploy replaces a database's container. When the new image needs a copy of the data, makes it
/// and saves the settings to start with; None when there is nothing to do. `names`: old names still in use.
pub async fn upgrade(run: &Run, m: &Machine, s: &mut Service, plan: &Plan, names: &[String]) -> anyhow::Result<Option<Switched>> {
    let Some(old) = ours(&m.docker, s, &s.slug).await? else { return Ok(None) };
    match s.database()["engine"].as_str() {
        Some("postgres") => Box::pin(postgres::upgrade(run, m, s, plan, old, names)).await,
        Some("mysql" | "mariadb" | "mongodb") => Box::pin(copy::upgrade(run, m, s, plan, old, names)).await,
        _ => Ok(None),
    }
}

/// A container of this service by its name.
async fn ours(d: &Docker, s: &Service, name: &str) -> anyhow::Result<Option<ContainerInspectResponse>> {
    let info = docker::found(d.inspect_container(name, None).await)?;
    Ok(info.filter(|i| i.config.as_ref().and_then(|c| c.labels.as_ref()?.get(label::SERVICE)) == Some(&s.id)))
}

fn env_of<'a>(info: &'a ContainerInspectResponse, key: &str) -> Option<&'a str> {
    info.config.as_ref()?.env.as_ref()?.iter().find_map(|e| e.strip_prefix(key)?.strip_prefix('='))
}

fn image_of(info: &ContainerInspectResponse) -> &str {
    info.config.as_ref().and_then(|c| c.image.as_deref()).unwrap_or_default()
}

fn id_of(info: &ContainerInspectResponse) -> &str {
    info.id.as_deref().unwrap_or_default()
}

fn runs(info: &ContainerInspectResponse) -> bool {
    info.state.as_ref().and_then(|s| s.running) == Some(true)
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|l| !l.is_empty())
}

/// The version setting, or the image of its own, that runs an image again.
fn version_of(image: &str, kind: &str) -> Value {
    let known = engine(kind).expect("the engine is one Serve runs");
    let (name, tag) = image.rsplit_once(':').unwrap_or((image, ""));
    if name == known.image && known.versions.iter().any(|v| v == tag) { json!({ "version": tag, "image": null }) } else { json!({ "image": image }) }
}

/* Commands in both versions */

/// A command that ran and said why it failed. A pipe that closed says nothing.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct CommandError(String);

/// A version of the database, and how its admin signs in.
#[derive(Clone)]
pub(super) struct Side {
    pub docker: Docker,
    pub container: String,
    pub env: Vec<String>,
    pub password: String,
    pub cancel: Cancel,
}

impl Side {
    pub async fn run(&self, command: &str) -> anyhow::Result<String> {
        self.cancel.or(self.exchange(command, None, None)).await
    }

    pub async fn feed(&self, command: &str, input: impl Into<Bytes>) -> anyhow::Result<String> {
        let (send, got) = mpsc::channel(1);
        let _ = send.send(input.into()).await;
        drop(send);
        self.cancel.or(self.exchange(command, Some(got), None)).await
    }

    /// Runs a command. `input` goes to it as fast as it reads, and what it writes goes to `output`: a dump can be
    /// larger than the memory.
    async fn exchange(&self, command: &str, input: Option<mpsc::Receiver<Bytes>>, output: Option<mpsc::Sender<Bytes>>) -> anyhow::Result<String> {
        // Docker keeps its end of the input open after the command ended, so the command's end is written too.
        let mark = format!("failed-{}", new_id());
        let whole = if input.is_some() { format!("(\n{command}\n)\nc=$?; [ $c = 0 ] || echo {mark} >&2; exit $c") } else { command.to_owned() };
        let mut marked = Marked::new(&self.docker, &self.container);
        let mut env = self.env.clone();
        env.push(marked.mark.clone());
        let options = CreateExecOptions {
            cmd: Some(["sh", "-c", &whole].map(str::to_owned).into()),
            env: Some(env),
            attach_stdin: Some(input.is_some()),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            ..CreateExecOptions::default()
        };
        let id = self.docker.create_exec(&self.container, options).await?.id;
        let StartExecResults::Attached { output: mut said, input: mut stdin } = self.docker.start_exec(&id, None).await? else { bail!("The command did not start.") };
        let (mut text, mut errors) = (String::new(), String::new());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let write = async {
            let Some(mut input) = input else { return };
            let copy = async {
                while let Some(part) = input.recv().await {
                    if stdin.write_all(&part).await.is_err() {
                        return;
                    }
                }
                let _ = stdin.shutdown().await;
            };
            tokio::select! {
                () = copy => {}
                _ = stopped => {}
            }
        };
        let read = async {
            let mut stop = Some(stop);
            while let Some(part) = said.next().await {
                match part? {
                    LogOutput::StdErr { message } => {
                        errors += &String::from_utf8_lossy(&message);
                        if errors.contains(&mark) {
                            errors = errors.replace(&mark, "");
                            drop(stop.take());
                            break;
                        }
                        if errors.len() > 40_000 {
                            errors = errors.split_off(errors.floor_char_boundary(errors.len() - 20_000));
                        }
                    }
                    LogOutput::StdOut { message } | LogOutput::Console { message } => match &output {
                        Some(out) => {
                            if out.send(message).await.is_err() {
                                bail!("The other side stopped reading.");
                            }
                        }
                        None => text += &String::from_utf8_lossy(&message),
                    },
                    LogOutput::StdIn { .. } => {}
                }
            }
            anyhow::Ok(())
        };
        let ((), done) = tokio::join!(write, read);
        done?;
        for _ in 0..600 {
            let state = self.docker.inspect_exec(&id).await?;
            if state.running == Some(true) {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            marked.over = true;
            let code = state.exit_code.unwrap_or(1);
            if code == 0 {
                return Ok(text);
            }
            let hidden = errors.replace(&self.password, "***");
            let all: Vec<&str> = hidden.trim().lines().collect();
            let from = all.iter().position(|l| l.contains("ERROR") || l.contains("FATAL") || l.to_lowercase().contains("error:")).unwrap_or(0);
            let why = all.iter().skip(from).take(3).copied().collect::<Vec<_>>().join("\n");
            return Err(CommandError(if why.is_empty() { format!("The command stopped with code {code}.") } else { why }).into());
        }
        bail!("The command did not end.")
    }

    async fn inspect(&self) -> anyhow::Result<ContainerInspectResponse> {
        Ok(self.docker.inspect_container(&self.container, None).await?)
    }

    async fn start(&self) -> anyhow::Result<()> {
        docker::done(self.docker.start_container(&self.container, None).await, &[304]).map_err(|e| anyhow::anyhow!(docker::reason(&e)))
    }

    /// `ready` asks over TCP: while the image sets up its data, its server answers on the socket only.
    async fn wait_ready(&self, what: &str, ready: &str, minutes: u64) -> anyhow::Result<()> {
        let until = std::time::Instant::now() + Duration::from_secs(minutes * 60);
        while std::time::Instant::now() < until {
            self.cancel.check()?;
            if self.run(ready).await.is_ok() {
                return Ok(());
            }
            let state = self.inspect().await?.state.unwrap_or_default();
            if state.running != Some(true) || state.restarting == Some(true) {
                bail!("{what} did not start:\n{}", docker::last_lines(&self.docker, &self.container, 12).await?.trim());
            }
            self.cancel.sleep(Duration::from_secs(1)).await?;
        }
        bail!("{what} did not accept connections within {minutes} minutes.")
    }

    /// Stops the server and makes sure it wrote everything: another version may open only data that was closed.
    async fn stop(&self, what: &str, seconds: i32) -> anyhow::Result<()> {
        self.docker.stop_container(&self.container, Some(StopContainerOptionsBuilder::default().t(seconds).build())).await?;
        let code = self.inspect().await?.state.and_then(|s| s.exit_code).unwrap_or(0);
        if code != 0 {
            bail!("{what} did not shut down cleanly (code {code}).");
        }
        Ok(())
    }

    /// Refuses a copy that does not fit on the disk that holds a folder.
    pub async fn check_space(&self, dir: &str, bytes: u64) -> anyhow::Result<()> {
        let free: u64 = self.run(&format!("df -Pk {} | awk 'NR == 2 {{ print $4 }}'", sh(dir))).await?.trim().parse::<u64>().unwrap_or(0) * 1024;
        let needed = bytes + bytes / 5 + 300 * 1024 * 1024;
        if free < needed {
            bail!("The copy needs {} of free disk space, and the server has {}.", size(needed), size(free));
        }
        Ok(())
    }

    /// Cuts it off from its networks: nobody writes any more.
    async fn cut_off(&self, info: &ContainerInspectResponse) -> anyhow::Result<()> {
        for name in info.network_settings.iter().filter_map(|n| n.networks.as_ref()).flat_map(HashMap::keys) {
            let request = NetworkDisconnectRequest { container: self.container.clone(), force: Some(true) };
            docker::done(self.docker.disconnect_network(name, request).await, &[404])?;
        }
        Ok(())
    }
}

/// Sends what one command writes to another one in the other version. The one that said why it failed is the one
/// people read.
async fn pipe(from: &Side, read: &str, to: &Side, write: &str, not_read: &str, not_taken: &str) -> anyhow::Result<()> {
    let (send, got) = mpsc::channel(16);
    let both = async { Ok(tokio::join!(from.exchange(read, None, Some(send)), to.exchange(write, Some(got), None))) };
    let (out, taken) = from.cancel.or(both).await?;
    let mut failed: Vec<anyhow::Error> = Vec::new();
    for (done, what) in [(out, not_read), (taken, not_taken)] {
        if let Err(e) = done {
            if e.is::<CommandError>() {
                bail!("{what}: {e}");
            }
            failed.push(e);
        }
    }
    failed.into_iter().next().map_or(Ok(()), Err)
}

/// The first thing two lists of what is there do not share.
fn difference(before: &str, after: &str) -> Option<String> {
    let only = |a: &str, b: &str| lines(a).find(|l| !lines(b).any(|x| x == *l)).map(str::to_owned);
    let (lost, extra) = (only(before, after), only(after, before));
    let out: Vec<String> = lost.map(|l| format!("before: {l}")).into_iter().chain(extra.map(|l| format!("after: {l}"))).collect();
    (!out.is_empty()).then(|| out.join(", "))
}

/// "1,234 rows".
fn many(n: u64, one: &str) -> String {
    let digits = n.to_string();
    let grouped: String = digits.chars().enumerate().flat_map(|(i, c)| ((digits.len() - i).is_multiple_of(3) && i > 0).then_some(',').into_iter().chain([c])).collect();
    format!("{grouped} {one}{}", if n == 1 { "" } else { "s" })
}

/// Data Serve cannot copy, and a copy while a backup or restore runs.
async fn check_copyable(app: &App, s: &Service) -> anyhow::Result<()> {
    if s.database()["dataVolume"].as_str().is_some_and(|v| v.starts_with('/')) {
        bail!("The data is in a folder of the server. Serve upgrades data in Docker volumes only.");
    }
    let busy = "select exists (select 1 from backup where service_id = $1 and (status = 'running' or restore_status = 'running'))";
    if sqlx::query_scalar(busy).bind(&s.id).fetch_one(&app.db).await? {
        bail!("A backup or restore of this database is running. Deploy again when it is done.");
    }
    Ok(())
}

fn data_volume(s: &Service) -> String {
    s.database()["dataVolume"].as_str().filter(|v| !v.is_empty()).map_or_else(|| volumes::name(&s.slug, "data"), str::to_owned)
}

/* Containers for the copy */

/// How a container on the new volume differs from the new version's own.
#[derive(Default)]
struct Filling<'a> {
    name: Option<String>,
    /// Names the server has to find: a certificate or an account may hold one.
    hosts: Vec<String>,
    read_only_extras: bool,
    /// Another first program, run as root.
    first: Option<Vec<String>>,
    old_names: &'a [String],
}

/// A container on its own volume, without a network: nothing reaches it before the switch.
async fn create_filling(m: &Machine, s: &Service, image: &str, env: &Vars, cmd: Option<Vec<String>>, binds: &[String], volume: &str, f: Filling<'_>) -> anyhow::Result<String> {
    let cfg = s.database();
    let mut extra: Vec<Value> = list(&s.runtime, "volumes").iter().filter(|v| !(v["kind"] == "volume" && v["source"] == "data" && v["external"] != true)).cloned().collect();
    if f.read_only_extras {
        extra.iter_mut().for_each(|v| v["readOnly"] = json!(true));
    }
    let dir = m.path(&format!("services/{}", s.id));
    let mut mounts = vec![format!("{volume}:{}", data_path(cfg))];
    mounts.extend(volumes::binds(&s.slug, &extra, &dir));
    // Its first scripts ran long ago.
    mounts.extend(binds.iter().filter(|b| !b.contains(":/docker-entrypoint-initdb.d")).cloned());
    let mut runtime = s.runtime.clone();
    for (key, v) in [("port", Value::Null), ("command", Value::Null), ("ports", json!([])), ("restartPolicy", json!("no")), ("volumes", json!([]))] {
        runtime[key] = v;
    }
    let name = f.name.unwrap_or_else(|| new_name(s));
    let spec = Spec {
        name: &name,
        image,
        slug: &s.slug,
        service_id: &s.id,
        deployment_id: None,
        kind: "upgrade",
        env,
        runtime: &runtime,
        aliases: Vec::new(),
        network: "none",
        cmd,
        healthcheck: None,
        timing: Default::default(),
        more_binds: mounts,
    };
    let mut body = body(&spec, &dir)?;
    body.networking_config = None;
    body.labels.get_or_insert_default().insert(NAMES.into(), f.old_names.join(","));
    if let Some(first) = f.first {
        (body.entrypoint, body.cmd, body.user) = (Some(first), Some(Vec::new()), Some("0".into()));
    }
    let host = body.host_config.get_or_insert_default();
    host.network_mode = Some("none".into());
    host.extra_hosts = Some(f.hosts.iter().map(|h| format!("{h}:127.0.0.1")).collect());
    (host.dns, host.dns_search, host.dns_options) = (None, None, None);
    docker::remove_now(&m.docker, &name).await?;
    let made = m.docker.create_container(Some(CreateContainerOptionsBuilder::default().name(&name).build()), body).await;
    Ok(made.map_err(|e| anyhow::anyhow!(docker::reason(&e)))?.id)
}

async fn remove_with_volumes(d: &Docker, container: &str) -> anyhow::Result<()> {
    let options = RemoveContainerOptionsBuilder::default().force(true).v(true).build();
    Ok(docker::done(d.remove_container(container, Some(options)).await, &[404, 409])?)
}

/* The switch and the way back */

/// The new version, stopped and with everything in it, takes the old one's place. The old volume becomes kept
/// data.
async fn switch_over(app: &App, m: &Machine, s: &mut Service, old: &ContainerInspectResponse, fresh: &str, volume: &str, files: Vec<String>) -> anyhow::Result<Switched> {
    let d = &m.docker;
    let options = RenameContainerOptionsBuilder::default().name(&old_name(s)).build();
    d.rename_container(id_of(old), options).await?;
    let cfg = s.database().clone();
    let old_volume = data_volume(s);
    let was = version_of(image_of(old), cfg["engine"].as_str().unwrap_or_default());
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let mut tx = app.db.begin().await?;
    sqlx::query(
        "insert into kept_database (id, organization_id, server_id, name, engine, version, image, username, password, database, volume, owned, data_mount_path, pgdata, project_id, environment_id)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
    )
    .bind(new_id())
    .bind(&s.organization_id)
    .bind(&s.server_id)
    .bind(&s.name)
    .bind(text(&cfg["engine"]))
    .bind(text(&was["version"]).or_else(|| text(&cfg["version"])))
    .bind(text(&was["image"]))
    .bind(text(&cfg["username"]))
    .bind(text(&cfg["password"]))
    .bind(text(&cfg["database"]))
    .bind(&old_volume)
    .bind(cfg["dataVolume"].as_str().is_none_or(str::is_empty) || cfg["dataVolumeOwned"] == true)
    .bind(text(&cfg["dataMountPath"]))
    .bind(text(&cfg["pgdata"]))
    .bind(&s.project_id)
    .bind(&s.environment_id)
    .execute(&mut *tx)
    .await?;
    let patch = json!({ "dataVolume": volume, "dataVolumeOwned": true });
    sqlx::query("update service set database = database || $2 where id = $1").bind(&s.id).bind(&patch).execute(&mut *tx).await?;
    tx.commit().await?;
    if let Some(cfg) = &mut s.database {
        cfg["dataVolume"] = json!(volume);
        cfg["dataVolumeOwned"] = json!(true);
    }
    remove_with_volumes(d, fresh).await?;
    Ok(Switched { old_volume, files })
}

/// The version setting back to what the old container runs.
async fn keep_setting(app: &App, s: &Service, image: &str) -> sqlx::Result<()> {
    super::addons::save(app, &s.id, version_of(image, s.database()["engine"].as_str().unwrap_or_default())).await
}

/// A failed upgrade: the old version runs again, and is what the settings say.
async fn give_up(run: &Run, m: &Machine, s: &Service, image: &str, names: &[String]) -> anyhow::Result<()> {
    if let Err(e) = undo(&run.app, &s.id, m, &run.log, Some(names)).await {
        run.log.line(format!("Warning: the old version was not put back: {e:#}. Its data is untouched."));
    }
    keep_setting(&run.app, s, image).await?;
    Ok(())
}

/// Puts the old database back after an upgrade that failed, or that a restart of Serve cut off: from what is on
/// the server, so it needs nothing the stopped process knew. False: there was nothing to put back.
pub async fn undo(app: &App, service_id: &str, m: &Machine, log: &Log, names: Option<&[String]>) -> anyhow::Result<bool> {
    // A start and a deploy may both find it.
    static ONE: Mutex<()> = Mutex::const_new(());
    let _one = ONE.lock().await;
    let d = &m.docker;
    let Some(s) = Service::load(&app.db, service_id).await? else { return Ok(false) };
    let cfg = s.database();
    let kind = cfg["engine"].as_str().unwrap_or_default();
    if !ENGINES.contains(&kind) {
        return Ok(false);
    }
    let (filling, renamed, current) = (ours(d, &s, &new_name(&s)).await?, ours(d, &s, &old_name(&s)).await?, ours(d, &s, &s.slug).await?);
    if filling.is_none() && renamed.is_none() {
        return Ok(false);
    }
    let volume_of = |i: &ContainerInspectResponse| {
        let data = data_path(cfg).trim_end_matches('/').to_owned();
        let data = if kind == "postgres" { env_of(i, "PGDATA").unwrap_or("/").to_owned() } else { data };
        let holds = |at: &str| if kind == "postgres" { data.starts_with(at) } else { at == data };
        let mounts = i.mounts.iter().flatten().filter(|m| m.typ.is_some_and(|t| t.to_string() == "volume") && m.destination.as_deref().is_some_and(holds));
        mounts.max_by_key(|m| m.destination.as_ref().map(String::len)).and_then(|m| m.name.clone())
    };
    let config = engine(kind)
        .and_then(|e| e.config.path.as_deref())
        .map(|p| if matches!(kind, "mysql" | "mariadb") { "my.cnf".to_owned() } else { p.rsplit('/').next().unwrap_or_default().to_owned() });
    let config = config.map(|c| m.path(&format!("services/{}/config/{c}", s.id)));
    // Cut off after the new version was up: it stays.
    if let (Some(old), Some(now)) = (&renamed, &current)
        && runs(now)
        && volume_of(now).as_deref() == cfg["dataVolume"].as_str()
    {
        for _ in 0..60 {
            let state = d.inspect_container(id_of(now), None).await?.state.unwrap_or_default();
            if state.running != Some(true) {
                break;
            }
            if state.health.and_then(|h| h.status).is_some_and(|h| h.to_string() == "healthy") {
                if let Some(f) = &filling {
                    remove_with_volumes(d, id_of(f)).await?;
                }
                docker::remove_now(d, id_of(old)).await?;
                if let Some(c) = &config {
                    m.remove(&kept_file(c)).await?;
                }
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    let Some(old) = renamed.as_ref().or(current.as_ref()) else { return Ok(false) };
    log.line("Putting the old version back");
    let noted =
        filling.as_ref().and_then(|f| f.config.as_ref()?.labels.as_ref()?.get(NAMES)).map(|n| n.split(',').filter(|n| !n.is_empty()).map(str::to_owned).collect::<Vec<_>>());
    let network = networks::name_of(&s.environment_id);
    let of_current = || {
        let now = current.as_ref().filter(|_| renamed.is_some())?;
        now.network_settings.as_ref()?.networks.as_ref()?.get(&network)?.aliases.clone()
    };
    let names = names.map(<[String]>::to_vec).or(noted).or_else(of_current).unwrap_or_default();
    let old_volume = volume_of(old);
    let mut unused: Vec<String> = filling.as_ref().and_then(volume_of).into_iter().collect();
    if renamed.is_some() {
        unused.extend(cfg["dataVolume"].as_str().map(str::to_owned));
    }
    unused.retain(|v| !v.is_empty() && Some(v) != old_volume.as_ref());
    unused.sort();
    unused.dedup();
    if let Some(step) = ours(d, &s, &step_name(&s)).await? {
        remove_with_volumes(d, id_of(&step)).await?;
    }
    if let Some(f) = &filling {
        remove_with_volumes(d, id_of(f)).await?;
    }
    if renamed.is_some() {
        if current.is_some() {
            removed::remove(&app.db, d, &s.slug, 30).await?;
        }
        d.rename_container(id_of(old), RenameContainerOptionsBuilder::default().name(&s.slug).build()).await?;
    }
    let mut patch = version_of(image_of(old), kind);
    let mut tx = app.db.begin().await?;
    if let Some(v) = old_volume.as_ref().filter(|_| renamed.is_some()) {
        let owned: Option<bool> =
            sqlx::query_scalar("delete from kept_database where volume = $1 and server_id = $2 returning owned").bind(v).bind(&s.server_id).fetch_optional(&mut *tx).await?;
        if let Some(owned) = owned {
            let own = *v == volumes::name(&s.slug, "data");
            patch["dataVolume"] = if own { Value::Null } else { json!(v) };
            patch["dataVolumeOwned"] = json!(!own && owned);
        }
    }
    sqlx::query("update service set database = database || $2 where id = $1").bind(&s.id).bind(patch).execute(&mut *tx).await?;
    tx.commit().await?;
    if let Some(c) = config.as_ref().filter(|_| renamed.is_some()) {
        let kept = kept_file(c);
        if m.exists(&kept).await? {
            m.write(c, m.read(&kept).await?, Some(0o644)).await?;
            m.remove(&kept).await?;
        }
    }
    connect(m, &s, id_of(old), &names).await?;
    d.restart_container(id_of(old), Some(bollard::query_parameters::RestartContainerOptionsBuilder::default().t(60).build())).await?;
    for v in unused {
        if let Err(e) = docker::done(d.remove_volume(&v, None::<RemoveVolumeOptions>).await, &[404]) {
            log.line(format!("Warning: the unfinished copy in volume {v} was not removed: {}", docker::reason(&e)));
        }
    }
    log.line("The old version runs again with all its data");
    Ok(true)
}

/// Puts the database in its networks again.
async fn connect(m: &Machine, s: &Service, container: &str, names: &[String]) -> anyhow::Result<()> {
    let mut own = aliases(&s.slug, s.hostname.as_deref());
    own.extend(names.iter().filter(|n| **n != s.slug).cloned());
    let mut all = vec![(networks::ensure(m, &s.environment_id).await?, own)];
    for n in list(&s.runtime, "networks") {
        let names = list(n, "aliases").iter().filter_map(|a| a.as_str().map(str::to_owned)).collect();
        all.push((n["name"].as_str().unwrap_or_default().to_owned(), names));
    }
    let now = m.docker.inspect_container(container, None).await?.network_settings.and_then(|n| n.networks).unwrap_or_default();
    for (network, names) in all.into_iter().filter(|(n, _)| !now.contains_key(n)) {
        docker::done(networks::join_as(m, container, &network, names).await, &[404]).map_err(|e| anyhow::anyhow!(docker::reason(&e)))?;
    }
    Ok(())
}

/// Files that are mounted, which both versions need at once: the new one's have another name until the switch.
fn mounted_files(plan: &Plan) -> Vec<&File> {
    plan.files.iter().filter(|f| plan.binds.iter().any(|b| b.strip_prefix(f.path.as_str()).is_some_and(|r| r.starts_with(':')))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_things() {
        assert_eq!(difference("a\nb\n", "b\na"), None);
        assert_eq!(difference("a\nb", "b\nc").unwrap(), "before: a, after: c");
        assert_eq!((many(1, "row"), many(1_234_567, "row"), many(123, "row")), ("1 row".into(), "1,234,567 rows".into(), "123 rows".into()));
        assert_eq!(version_of("postgres:17-alpine", "postgres"), json!({ "version": "17-alpine", "image": null }));
        assert_eq!(version_of("pgvector/pgvector:pg17", "postgres"), json!({ "image": "pgvector/pgvector:pg17" }));
    }
}
