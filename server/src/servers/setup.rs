//! Making a server ready: its SSH login, Docker, the data directory, the network and the proxy.

use std::{sync::Mutex, time::Duration};

use anyhow::{anyhow, bail};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};

use super::host;
use crate::{
    App, docker,
    machine::{
        self, KEY_CHANGED, LOCAL, Pool, Row, Target,
        process::{Options, Output},
        sh,
    },
    monitoring::agent,
    proxy, tailscale,
};

const DAEMON_JSON: &str = r#"{
  "default-address-pools": [{ "base": "10.200.0.0/12", "size": 24 }],
  "log-driver": "json-file",
  "log-opts": { "max-size": "20m", "max-file": "5" }
}"#;

/// Lines of a setup, saved about once a second so that the page can follow.
struct Log<'a> {
    app: &'a App,
    id: &'a str,
    waiting: Mutex<String>,
}

impl Log<'_> {
    fn say(&self, line: impl AsRef<str>) {
        let mut all = self.waiting.lock().expect("nothing panics while it is held");
        all.push_str(line.as_ref());
        all.push('\n');
    }

    async fn save(&self) {
        let text = std::mem::take(&mut *self.waiting.lock().expect("nothing panics while it is held"));
        if text.is_empty() {
            return;
        }
        if let Err(e) = sqlx::query("update server set setup_log = right(setup_log || $2, 200000) where id = $1").bind(self.id).bind(text).execute(&self.app.db).await {
            tracing::warn!("The log of the setup of {}: {e}", self.id);
        }
    }
}

async fn set_status(app: &App, id: &str, status: &str, message: Option<&str>) -> sqlx::Result<()> {
    sqlx::query("update server set status = $2, status_message = $3, last_seen_at = case when $2 = 'ready' then now() else last_seen_at end where id = $1")
        .bind(id)
        .bind(status)
        .bind(message)
        .execute(&app.db)
        .await
        .map(drop)
}

/// Checks the SSH login and prepares the server. `install`: Docker too, when it has none.
pub async fn run(app: &App, id: &str, install: bool) -> anyhow::Result<()> {
    let row = Row::load(&app.db, id).await?;
    if row.is_local {
        return Ok(());
    }
    sqlx::query("update server set setup_log = '', status = 'validating', status_message = 'Connecting' where id = $1").bind(id).execute(&app.db).await?;
    app.machines.forget(id).await;
    let log = Log { app, id, waiting: Mutex::default() };
    let work = prepare(app, &row, install, &log);
    tokio::pin!(work);
    let mut every = tokio::time::interval(Duration::from_millis(800));
    let done = loop {
        tokio::select! {
            done = &mut work => break done,
            _ = every.tick() => log.save().await,
        }
    };
    let done = match done {
        Ok(warning) => {
            set_status(app, id, "ready", warning.as_deref()).await?;
            log.say("==> Server is ready");
            Ok(())
        }
        Err(e) => {
            let changed = format!("{e:#}").contains(KEY_CHANGED);
            let why = tailscale::explained(app, id, format!("{e:#}")).await?;
            log.say(format!("==> {why}"));
            set_status(app, id, if changed { "error" } else { "unreachable" }, Some(&why)).await?;
            Err(anyhow!(why))
        }
    };
    log.save().await;
    done
}

/// One command on it, as root when asked and the user is not. Its lines go to the log unless it is quiet.
struct Shell<'a> {
    app: &'a App,
    id: &'a str,
    log: &'a Log<'a>,
    is_root: bool,
}

impl Shell<'_> {
    async fn run(&self, command: &str, root: bool, seconds: u64, quiet: bool) -> anyhow::Result<Output> {
        let m = self.app.machine(self.id).await?;
        let command = if root && !self.is_root { format!("sudo -n sh -c {}", sh(command)) } else { command.to_owned() };
        let (lines, mut told) = mpsc::channel::<String>(256);
        let options = Options { limit: Some(Duration::from_secs(seconds)), lines: (!quiet).then_some(lines), ..Options::default() };
        let follow = async {
            while let Some(line) = told.recv().await {
                self.log.say(format!("  {line}"));
            }
        };
        tokio::join!(m.run_with(&command, options), follow).0
    }

    async fn ask(&self, command: &str) -> anyhow::Result<Output> {
        self.run(command, false, 120, true).await
    }
}

const VERSION: &str = "docker version --format '{{.Server.Version}}'";

/// The steps. The answer is what is not right but keeps nobody from using the server.
async fn prepare(app: &App, row: &Row, install: bool, log: &Log<'_>) -> anyhow::Result<Option<String>> {
    let id = row.id.as_str();
    let target = machine::target(app, row, None).await?;
    log.say(format!("==> Connecting to {}@{}:{}", target.username, target.host, target.port));
    let shown = Pool::check(&target).await?;
    if row.host_key.is_none() {
        sqlx::query("update server set host_key = $2 where id = $1").bind(id).bind(&shown).execute(&app.db).await?;
        log.say(format!("Pinned host key {}", shown.split(' ').next().unwrap_or_default()));
    }
    log.say("Connected");

    let mut s = Shell { app, id, log, is_root: false };
    s.is_root = s.ask("id -u").await?.stdout.trim() == "0";
    let can_sudo = s.is_root || s.ask("sudo -n true").await?.code == 0;
    if !can_sudo {
        log.say(format!("The user {} is not root and has no passwordless sudo. Docker must already be usable by this user.", row.username));
    }
    let version = docker_on(row, &s, can_sudo, install).await?;
    log.say(format!("Docker {version}"));
    let docker_id = own_engine(app, row, &s).await?;
    let compose = s.ask("docker compose version --short").await?;
    let compose = (compose.code == 0).then(|| compose.stdout.trim().to_owned());
    log.say(compose.as_ref().map_or_else(|| "Docker Compose v2 is missing. Compose services will not deploy on this server.".into(), |v| format!("Compose {v}")));

    log.say("==> Preparing the data directory");
    let dir = sh(&row.data_dir);
    let own = if s.is_root { String::new() } else { format!(" && chown {} {dir}", sh(&row.username)) };
    if s.run(&format!("mkdir -p {dir} && chmod 700 {dir}{own}"), true, 120, false).await?.code != 0 {
        bail!("Could not create {}.", row.data_dir);
    }

    log.say("==> Reading system information");
    let facts = s.ask(r#". /etc/os-release 2>/dev/null; echo "$PRETTY_NAME"; uname -r; uname -m; nproc; awk '/MemTotal/ {print $2*1024}' /proc/meminfo"#).await?.stdout;
    let facts: Vec<&str> = facts.trim().split('\n').collect();
    let fact = |i: usize| facts.get(i).copied().unwrap_or_default();
    let mut info = json!({ "os": fact(0), "kernel": fact(1), "arch": fact(2), "docker": version, "compose": compose, "dockerId": docker_id });
    for (k, v) in [("cpus", fact(3)), ("memory", fact(4))] {
        // awk writes large numbers as 1.6e+10 on some systems.
        if let Some(n) = v.parse::<f64>().ok().filter(|n| *n > 0.0) {
            info[k] = json!(n as i64);
        }
    }
    sqlx::query("update server set info = $2 where id = $1").bind(id).bind(info).execute(&app.db).await?;
    log.say(format!("{} · {} · {} CPU", fact(0), fact(2), fact(3)));

    log.say("==> Starting the network and proxy");
    let m = app.machine(id).await?;
    docker::ensure_network(&m.docker, &m.network()).await?;
    // A proxy that cannot start (another program has its port) only keeps the domains from answering: apps still run.
    let problem = match proxy::ensure(app, &m).await {
        Ok(()) => {
            log.say("Proxy running");
            None
        }
        Err(e) if e.is::<proxy::Refused>() => {
            let why = format!("The proxy is not running: {e} Apps run, but their domains answer only once the proxy has free ports (Proxy settings of this server).");
            log.say(format!("Warning: {why}"));
            Some(why)
        }
        Err(e) => bail!(proxy::explain(&e)),
    };
    // Without the agent, metrics are read over SSH.
    if let Err(e) = agent::ensure(app, &m, &|line| log.say(line)).await {
        log.say(format!("Warning: the metrics agent could not start ({e:#})."));
    }
    Ok(problem)
}

/// Docker's version there. It is installed when asked, and the user is let in.
async fn docker_on(row: &Row, s: &Shell<'_>, can_sudo: bool, install: bool) -> anyhow::Result<String> {
    let log = s.log;
    let refused = |o: &Output| o.stderr.to_lowercase().contains("permission denied");
    // Groups count from the next login: the connections are opened again.
    let let_in = async || -> anyhow::Result<bool> {
        if s.is_root || !can_sudo {
            return Ok(false);
        }
        log.say(format!("Adding {} to the docker group so it can use Docker", row.username));
        let add = format!("getent group docker >/dev/null || groupadd docker; usermod -aG docker {}", sh(&row.username));
        let added = s.run(&add, true, 120, false).await?.code == 0;
        if added {
            s.app.machines.forget(s.id).await;
        }
        Ok(added)
    };
    log.say("==> Checking Docker");
    let mut found = s.ask(VERSION).await?;
    if found.code != 0 && refused(&found) && let_in().await? {
        found = s.ask(VERSION).await?;
    }
    if found.code == 0 {
        return Ok(found.stdout.trim().to_owned());
    }
    if !install {
        if found.stderr.to_lowercase().contains("not found") {
            bail!("Docker is not installed. Use Install Docker to set it up automatically.");
        }
        bail!("Docker is installed but not usable: {}", found.stderr.trim().lines().last().unwrap_or_default());
    }
    log.say("==> Installing Docker (this takes a few minutes)");
    // First the settings: the installer starts Docker, which reads them only then.
    let settings = format!("mkdir -p /etc/docker && {{ [ -f /etc/docker/daemon.json ] || printf '%s\\n' {} > /etc/docker/daemon.json; }}", sh(DAEMON_JSON));
    s.run(&settings, true, 120, false).await?;
    if s.run("curl -fsSL https://get.docker.com | sh", true, 20 * 60, false).await?.code != 0 {
        bail!("Installing Docker failed. See the log above.");
    }
    s.run("systemctl enable --now docker >/dev/null 2>&1 || service docker start", true, 120, false).await?;
    // One that was just started needs a moment.
    let mut asked = false;
    for _ in 0..15 {
        found = s.ask(VERSION).await?;
        if found.code == 0 {
            return Ok(found.stdout.trim().to_owned());
        }
        if !asked && refused(&found) {
            asked = true;
            if let_in().await? {
                continue;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let said = found.stderr.trim();
    bail!("Docker was installed but does not answer: {}", if said.is_empty() { format!("exit code {}", found.code) } else { said.to_owned() })
}

/// Two servers with one Docker would fight over the same proxy and ports. The answer is its id.
async fn own_engine(app: &App, row: &Row, s: &Shell<'_>) -> anyhow::Result<String> {
    let found = s.ask("docker info --format '{{.ID}}'").await?.stdout.trim().to_owned();
    if !found.is_empty() {
        let local = match app.machine(LOCAL).await {
            Ok(m) => m.docker.info().await.ok().and_then(|i| i.id),
            Err(_) => None,
        };
        if local.as_deref() == Some(&found) {
            bail!("This is the Docker engine the dashboard itself runs on. Use the built-in \"This server\" entry instead of adding it again.");
        }
        // Looked at and taken under one lock: of two at the same moment only one gets it.
        let mut tx = app.db.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(hashtext('serve:server-docker-id'))").execute(&mut *tx).await?;
        let twin: Option<(String, Option<String>)> = sqlx::query_as("select name, owner_organization_id from server where id <> $1 and info->>'dockerId' = $2 limit 1")
            .bind(&row.id)
            .bind(&found)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some((name, owner)) = twin {
            // Who else uses the machine is not told to another organization.
            if owner == row.owner_organization_id {
                bail!("This is the same Docker engine as the server {name}. Each server needs its own Docker engine.");
            }
            bail!(
                "This machine's Docker engine is already added to this dashboard, by another organization or the instance. Each machine can be added once; ask a Root admin to share it instead."
            );
        }
        sqlx::query("update server set info = coalesce(info, '{}'::jsonb) || jsonb_build_object('dockerId', $2::text) where id = $1")
            .bind(&row.id)
            .bind(&found)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    // Another Serve lives there: its proxy and networks have the names that this server would use.
    let own = s.ask("docker ps -a --filter name=^serve-worker$ --format '{{.Names}} {{.Status}}'").await?;
    if own.code == 0 && !own.stdout.trim().is_empty() {
        bail!(
            "This machine runs its own Serve installation (the serve-worker container), so it cannot also be a server of this dashboard. Use it from its own dashboard, or uninstall that Serve first (cd /data/serve && docker compose down)."
        );
    }
    Ok(found)
}

/// Whether it answers now. What changed is saved.
pub async fn probe(app: &App, id: &str) -> anyhow::Result<bool> {
    let row = Row::load(&app.db, id).await?;
    if row.is_local {
        return Ok(true);
    }
    let asked = async {
        let m = app.machine(id).await?;
        // A connection that hangs counts as none, and does not hold the others up.
        timeout(Duration::from_secs(20), m.docker.ping()).await.map_err(|_| anyhow!("No answer within 20 seconds"))?.map_err(|e| anyhow!(docker::reason(&e)))
    };
    match asked.await {
        Ok(_) => {
            sqlx::query(
                "update server set last_seen_at = now(), status_message = case when status = 'unreachable' then null else status_message end,
                   status = case when status = 'unreachable' then 'ready' else status end where id = $1",
            )
            .bind(id)
            .execute(&app.db)
            .await?;
            Ok(true)
        }
        Err(e) => {
            if row.status == "ready" {
                let why = tailscale::explained(app, id, format!("{e:#}")).await?;
                sqlx::query("update server set status = 'unreachable', status_message = $2 where id = $1 and status = 'ready'").bind(id).bind(why).execute(&app.db).await?;
            }
            Ok(false)
        }
    }
}

/* Its keys */

/// Whether it lets this key in. An error: it cannot be reached.
pub async fn accepts(target: &Target, private_key: &str) -> anyhow::Result<bool> {
    match Pool::check(&Target { private_key: private_key.into(), ..target.clone() }).await {
        Ok(_) => Ok(true),
        Err(e) if e.to_string().starts_with("SSH rejected the key") => Ok(false),
        Err(e) => Err(e),
    }
}

/// Queues it. One at a time for each server.
pub async fn queue(app: &App, id: &str, install: bool) -> sqlx::Result<()> {
    let payload: Value = if install { json!({ "serverId": id, "installDocker": true }) } else { json!({ "serverId": id }) };
    crate::worker::queue::enqueue(&app.db, crate::worker::queue::Job { kind: "server.setup", payload, key: Some(&format!("server:{id}")), ..Default::default() }).await.map(drop)
}

/// Serve's own containers on a server that is removed.
pub async fn remove_own(m: &machine::Machine) {
    if let Err(e) = proxy::remove(m).await {
        tracing::warn!("The proxy of {}: {e:#}", m.row.name);
    }
    let _ = docker::remove_now(&m.docker, "serve-log-drain").await;
}

/// Deletes folders in `dir` there. The proxy ran as root, so a user that is not root may need Docker for it.
pub async fn clear(m: &machine::Machine, dir: &str, names: &[&str]) -> anyhow::Result<()> {
    let all = names.iter().map(|n| sh(&format!("{dir}/{n}"))).collect::<Vec<_>>().join(" ");
    let out = host::run(m, &format!("rm -rf -- {all}"), Duration::from_secs(60), None).await;
    if out.is_ok_and(|o| o.code == 0) {
        return Ok(());
    }
    let body = bollard::models::ContainerCreateBody {
        image: Some(host::HELPER.into()),
        cmd: Some(["rm", "-rf", "--"].into_iter().map(str::to_owned).chain(names.iter().map(|n| format!("/mnt/dir/{n}"))).collect()),
        host_config: Some(bollard::models::HostConfig { binds: Some(vec![format!("{dir}:/mnt/dir")]), network_mode: Some("none".into()), ..Default::default() }),
        ..Default::default()
    };
    if docker::run_once(&m.docker, body, |_| {}).await?.0 != 0 {
        bail!("Could not delete the old proxy data in {dir}.");
    }
    Ok(())
}
