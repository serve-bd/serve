//! Updates of a server's own packages: which there are, and installing them.

use std::{sync::LazyLock, time::Duration};

use anyhow::bail;
use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::host::{self, LATE};
use crate::{
    App,
    common::settings,
    instance::now_iso,
    machine::{Machine, sh},
    notify::{Event, To, notify},
    worker::queue::{Job, enqueue},
};

const CHECK: &str = include_str!("../../data/servers/package-updates.sh");
/// Without its `checkupdates`, pacman would have to renew its own list, and a package that is installed after that
/// leaves the system half updated.
const NO_CHECKUPDATES: &str = "Install pacman-contrib on this server: its checkupdates finds updates without touching pacman's database.";
/// Characters of an install's log that are kept.
const LOG: usize = 60_000;

macro_rules! pattern {
    ($text:literal) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("the pattern is valid"));
        &*PATTERN
    }};
}

/// An update of these starts Docker again, and with it every container on the server.
pub fn is_docker(name: &str) -> bool {
    pattern!(r"^(docker(-ce|-ce-cli|-ce-rootless-extras|-buildx-plugin|-compose-plugin|-engine|-cli|-buildx|-compose|\.io)?|containerd(\.io)?|moby-[a-z-]+|runc)$").is_match(name)
}

/// One word for a shell that a package manager takes.
fn is_package(name: &str) -> bool {
    pattern!(r"^[A-Za-z0-9][A-Za-z0-9._+:@-]{0,127}$").is_match(name)
}

/// What a check printed: the package manager, what it can update, and whether the server waits for a restart.
fn parsed(output: &str) -> Value {
    let manager = pattern!(r"__PM__=(\w+)").captures(output).map(|m| m[1].to_owned()).filter(|m| m != "none");
    let mut packages: Vec<Value> = Vec::new();
    for line in output.split("__LIST__").nth(1).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("__")) {
        let part = |m: Option<regex::Captures<'_>>, name: usize, next: usize, now: usize| {
            let get = |m: &regex::Captures<'_>, i: usize| m.get(i).filter(|_| i > 0).map(|v| v.as_str().trim().to_owned());
            m.map(|m| (m[name].to_owned(), get(&m, next), get(&m, now)))
        };
        let found = match manager.as_deref().unwrap_or_default() {
            // openssl/jammy-updates 3.0.2-0ubuntu1.15 amd64 [upgradable from: 3.0.2-0ubuntu1.14]
            "apt" => part(pattern!(r"^([^/\s]+)/\S+\s+(\S+)\s+\S+(?:\s+\[upgradable from:\s*([^\]]+)\])?").captures(line), 1, 2, 3),
            // openssl.x86_64   1:3.0.7-27.el9   baseos
            "dnf" | "yum" if !line.starts_with("Obsoleting") && !line.starts_with("Last metadata") => part(pattern!(r"^(\S+)\.[a-z0-9_]+\s+(\S+)\s+\S+$").captures(line), 1, 2, 0),
            // v | Main | openssl-3 | 3.1.4-1 | 3.1.4-2 | x86_64
            "zypper" => {
                let c: Vec<&str> = line.split('|').map(str::trim).collect();
                (c.len() >= 5 && c[0] == "v").then(|| (c[2].to_owned(), Some(c[4].to_owned()), Some(c[3].to_owned())))
            }
            // openssl 3.3.1-1 -> 3.3.2-1
            "pacman" => part(pattern!(r"^(\S+)\s+(\S+)\s+->\s+(\S+)").captures(line), 1, 3, 2),
            // openssl-3.3.1-r0 < 3.3.2-r0
            "apk" => part(pattern!(r"^(.+)-([^-]+-r\d+)\s+<\s+(\S+)").captures(line), 1, 3, 2),
            _ => None,
        };
        if let Some((name, next, now)) = found.filter(|(n, ..)| is_package(n) && !packages.iter().any(|p| p["name"] == *n)) {
            packages.push(json!({ "name": name, "next": next, "current": now, "docker": is_docker(&name) }));
        }
    }
    json!({ "manager": manager, "packages": packages, "rebootRequired": output.contains("__REBOOT__") })
}

/// The command that updates these packages. Pacman cannot do some: there it is all, without Docker's.
fn command(manager: &str, names: &[String], without: &[String]) -> anyhow::Result<String> {
    if let Some(bad) = names.iter().chain(without).find(|n| !is_package(n)) {
        bail!("\"{bad}\" is not a package name.");
    }
    let quoted = |all: &[String], by: &str| all.iter().map(|n| sh(n)).collect::<Vec<_>>().join(by);
    let list = quoted(names, " ");
    Ok(match manager {
        // It waits for the lock that the system's own updates may hold.
        "apt" => format!(
            "export DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=a; apt-get install -y --only-upgrade -o DPkg::Lock::Timeout=600 -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold {list}"
        ),
        "dnf" | "yum" => format!("{manager} -y upgrade {list}"),
        "zypper" => format!("zypper -n update {list}"),
        "apk" => format!("apk upgrade {list}"),
        "pacman" if without.is_empty() => "pacman -Syu --noconfirm".into(),
        "pacman" => format!("pacman -Syu --noconfirm --ignore {}", quoted(without, ",")),
        other => bail!("\"{other}\" is not a package manager Serve knows."),
    })
}

/// Changes what is known of a server's updates.
async fn change(app: &App, id: &str, f: impl FnOnce(&mut Value)) -> sqlx::Result<()> {
    let mut tx = app.db.begin().await?;
    let saved: Option<Option<Value>> = sqlx::query_scalar("select os_updates from server where id = $1 for update").bind(id).fetch_optional(&mut *tx).await?;
    let Some(saved) = saved else { return Ok(()) };
    let mut now =
        saved.filter(Value::is_object).unwrap_or_else(|| json!({ "checkedAt": null, "manager": null, "packages": [], "rebootRequired": false, "error": null, "run": null }));
    f(&mut now);
    sqlx::query("update server set os_updates = $2 where id = $1").bind(id).bind(now).execute(&mut *tx).await?;
    tx.commit().await
}

fn short(e: &anyhow::Error) -> String {
    format!("{e:#}").chars().take(1000).collect()
}

/// Looks for updates, and installs nothing.
pub async fn check(app: &App, id: &str) -> anyhow::Result<()> {
    let asked = async {
        let m = app.machine(id).await?;
        let out = host::run(&m, CHECK, Duration::from_secs(600), None).await?;
        if !out.stdout.contains("__PM__=") {
            let said = if out.stderr.trim().is_empty() { out.stdout.trim() } else { out.stderr.trim() };
            bail!(if said.is_empty() { "The check did not run. A non-root user needs passwordless sudo.".to_owned() } else { said.chars().take(500).collect() });
        }
        Ok(out.stdout)
    };
    let done = asked.await;
    let now = now_iso();
    match &done {
        Ok(text) => {
            let found = parsed(text);
            let error = if text.contains("__NOCHECKUPDATES__") {
                Some(NO_CHECKUPDATES)
            } else {
                found["manager"].is_null().then_some("No supported package manager (apt, dnf, yum, zypper, pacman or apk) on this server.")
            };
            change(app, id, |s| {
                found.as_object().into_iter().flatten().for_each(|(k, v)| s[k] = v.clone());
                s["checkedAt"] = now.into();
                s["error"] = json!(error);
            })
            .await?;
        }
        Err(e) => {
            let why = short(e);
            change(app, id, |s| {
                s["checkedAt"] = now.into();
                s["error"] = why.into();
            })
            .await?;
        }
    }
    done.map(drop)
}

/// An install that did not come to its end. One that did stays as it is.
pub async fn fail(app: &App, id: &str, why: &str) -> sqlx::Result<()> {
    let why: String = why.chars().take(1000).collect();
    change(app, id, |s| {
        if s["run"]["state"] == "running" {
            s["run"]["state"] = "failed".into();
            s["run"]["finishedAt"] = now_iso().into();
            s["run"]["error"] = why.into();
        }
    })
    .await
}

/// Installs updates: "all", which leaves Docker's packages out, or those named.
pub async fn install(app: &App, id: &str, what: &Value) -> anyhow::Result<()> {
    let done = upgrade(app, id, what).await;
    if let Err(e) = &done {
        // One that was refused before it began leaves what the button marked.
        fail(app, id, &short(e)).await?;
    } else if let Err(e) = check(app, id).await {
        tracing::warn!("The updates of {id} after an install: {e:#}");
    }
    done
}

pub const HOLDS_SERVE: &str = "Docker's packages cannot be updated from here on this server: it would stop Serve itself. Update them in a terminal on the host.";
pub const ALL_OR_NONE: &str = "Arch Linux updates everything at once: use Update all.";

async fn upgrade(app: &App, id: &str, what: &Value) -> anyhow::Result<()> {
    let m = app.machine(id).await?;
    let saved: Option<Value> = sqlx::query_scalar("select os_updates from server where id = $1").bind(id).fetch_one(&app.db).await?;
    let saved = saved.unwrap_or_default();
    let Some(manager) = saved["manager"].as_str() else { bail!("Check for updates first.") };
    let listed: Vec<(String, bool)> = saved["packages"].as_array().into_iter().flatten().filter_map(|p| Some((p["name"].as_str()?.to_owned(), p["docker"] == true))).collect();
    let all = what == "all";
    let named: Vec<&str> = what.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let chosen: Vec<String> = listed.iter().filter(|(n, docker)| if all { !docker } else { named.contains(&n.as_str()) }).map(|(n, _)| n.clone()).collect();
    if m.is_local() && chosen.iter().any(|n| is_docker(n)) {
        bail!(HOLDS_SERVE);
    }
    if manager == "pacman" && !all {
        bail!(ALL_OR_NONE);
    }
    if chosen.is_empty() {
        bail!("Nothing to update.");
    }
    let without: Vec<String> = listed.iter().filter(|(n, docker)| *docker && !chosen.contains(n)).map(|(n, _)| n.clone()).collect();
    let command = command(manager, &chosen, &without)?;
    let (started, first) = (now_iso(), format!("$ {command}\n"));
    change(app, id, |s| s["run"] = json!({ "state": "running", "startedAt": started, "finishedAt": null, "what": what, "error": null, "log": first })).await?;
    let (log, done) = follow(app, id, &m, &command, first).await;
    let error = done.as_ref().err().map(short);
    change(app, id, |s| {
        let state = if error.is_some() { "failed" } else { "success" };
        s["run"] = json!({ "state": state, "startedAt": started, "finishedAt": now_iso(), "what": what, "error": error, "log": log });
    })
    .await?;
    done
}

fn end_of(text: &str) -> &str {
    text.char_indices().rev().nth(LOG - 1).map_or(text, |(i, _)| &text[i..])
}

/// Runs it, and saves its lines about once a second so that the page can follow.
async fn follow(app: &App, id: &str, m: &Machine, command: &str, first: String) -> (String, anyhow::Result<()>) {
    let (lines, mut told) = mpsc::channel::<String>(256);
    let keep = async {
        let (mut log, mut every) = (first, tokio::time::interval(Duration::from_secs(1)));
        let mut saved = true;
        loop {
            tokio::select! {
                line = told.recv() => match line {
                    Some(line) => {
                        log += &line;
                        log.push('\n');
                        saved = false;
                    }
                    None => return end_of(&log).to_owned(),
                },
                _ = every.tick(), if !saved => {
                    saved = true;
                    let text = end_of(&log).to_owned();
                    if let Err(e) = change(app, id, |s| s["run"]["log"] = text.into()).await {
                        tracing::warn!("The log of the updates of {id}: {e}");
                    }
                }
            }
        }
    };
    let (log, out) = tokio::join!(keep, host::run(m, command, Duration::from_secs(3600), Some(lines)));
    let done = out.and_then(|o| match o.code {
        0 => Ok(()),
        LATE => bail!("No result after 60 minutes: Serve stopped waiting. The package manager may still be running on the server; check it there before installing again."),
        code => {
            let said = o.stderr.trim();
            let said: String = said.chars().skip(said.chars().count().saturating_sub(400)).collect();
            bail!("The package manager exited with code {code}.{}", if said.is_empty() { said } else { format!(" {said}") })
        }
    });
    (log, done)
}

pub async fn queue_check(app: &App, id: &str, tell: bool) -> sqlx::Result<()> {
    let payload = if tell { json!({ "serverId": id, "op": "check", "notify": true }) } else { json!({ "serverId": id, "op": "check" }) };
    enqueue(&app.db, Job { kind: "server.os-updates", payload, key: Some(&format!("server-os:{id}")), ..Job::default() }).await.map(drop)
}

/// Servers that were not looked at for a week. Installs nothing.
pub async fn weekly(app: &App) -> sqlx::Result<()> {
    let servers: Vec<(String, Option<String>)> = sqlx::query_as("select id, os_updates->>'checkedAt' from server where is_local or status = 'ready'").fetch_all(&app.db).await?;
    for (id, at) in servers {
        let at = at.and_then(|t| t.parse::<DateTime<Utc>>().ok());
        if at.is_none_or(|t| Utc::now() - t > TimeDelta::days(7)) {
            queue_check(app, &id, true).await?;
        }
    }
    Ok(())
}

/// Tells how many updates a server has, once a week at most.
pub async fn tell(app: &App, id: &str) -> anyhow::Result<()> {
    let row: Option<(String, Option<String>, Option<Value>)> =
        sqlx::query_as("select name, owner_organization_id, os_updates from server where id = $1").bind(id).fetch_optional(&app.db).await?;
    let Some((name, owner, Some(s))) = row else { return Ok(()) };
    let names: Vec<&str> = s["packages"].as_array().into_iter().flatten().filter_map(|p| p["name"].as_str()).collect();
    let told = s["notifiedAt"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok());
    if names.is_empty() || told.is_some_and(|t| Utc::now() - t < TimeDelta::days(6)) {
        return Ok(());
    }
    let (n, more) = (names.len(), if names.len() > 8 { ", …" } else { "" });
    let reboot = if s["rebootRequired"] == true { ". The server also waits for a reboot." } else { "" };
    let e = Event {
        title: format!("{n} package update{} for {name}", if n == 1 { "" } else { "s" }),
        body: format!("{}{more}{reboot}", names.iter().take(8).copied().collect::<Vec<_>>().join(", ")),
        ok: true,
        url: Some(format!("/servers/{id}/updates")),
        server_id: Some(id.to_owned()),
        data: json!({ "count": n, "rebootRequired": s["rebootRequired"] }),
        ..Event::default()
    };
    let organization = match owner {
        Some(o) => o,
        None => settings::root_organization(&app.db).await?.unwrap_or_default(),
    };
    notify(app, &organization, "server.updates", e, To::Followers).await;
    Ok(change(app, id, |s| s["notifiedAt"] = now_iso().into()).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        let all = |manager: &str, list: &str| parsed(&format!("__PM__={manager}\n__LIST__\n{list}\n"))["packages"].clone();
        let one = |name: &str, next: &str, now: Option<&str>, docker: bool| json!([{ "name": name, "next": next, "current": now, "docker": docker }]);
        assert_eq!(
            all("apt", "Listing...\nopenssl/jammy-updates,now 3.0.2-0ubuntu1.15 amd64 [upgradable from: 3.0.2-0ubuntu1.14]"),
            one("openssl", "3.0.2-0ubuntu1.15", Some("3.0.2-0ubuntu1.14"), false)
        );
        assert_eq!(all("dnf", "docker-ce.x86_64   3:27.0-1.el9   docker-ce-stable\nLast metadata check.x y z"), one("docker-ce", "3:27.0-1.el9", None, true));
        assert_eq!(all("zypper", "S | R | Name | Cur | Av | Arch\n--+--\nv | Main | openssl-3 | 3.1.4-1 | 3.1.4-2 | x86_64"), one("openssl-3", "3.1.4-2", Some("3.1.4-1"), false));
        assert_eq!(all("pacman", "runc 1.1-1 -> 1.2-1"), one("runc", "1.2-1", Some("1.1-1"), true));
        assert_eq!(all("apk", "openssl-3.3.1-r0 < 3.3.2-r0"), one("openssl", "3.3.2-r0", Some("3.3.1-r0"), false));
        let none = parsed("__PM__=none\n");
        assert_eq!((none["manager"].clone(), none["rebootRequired"].clone()), (Value::Null, json!(false)));
        assert_eq!(parsed("__PM__=apt\n__LIST__\n__REBOOT__")["rebootRequired"], true);
    }

    #[test]
    fn commands() {
        let n = |all: &[&str]| all.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(command("apt", &n(&["a", "b"]), &[]).unwrap().ends_with("--force-confold 'a' 'b'"));
        assert_eq!(command("pacman", &n(&["a"]), &n(&["docker", "runc"])).unwrap(), "pacman -Syu --noconfirm --ignore 'docker','runc'");
        assert!(command("apt", &n(&["a; rm"]), &[]).is_err() && command("brew", &n(&["a"]), &[]).is_err());
        assert!(is_docker("docker.io") && is_docker("moby-engine") && !is_docker("docker-doc-x"));
    }
}
