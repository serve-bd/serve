//! Who may connect to a database's public port, kept by the server's own firewall. Docker's ports skip ufw, so a rule
//! there would not help. A connection that Docker forwards passes FORWARD, matched by the port it was sent to; one
//! its own proxy answers passes INPUT. The rules are in chains of Serve's own, written as a whole each time.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context, bail};
use bollard::models::{ContainerCreateBody, HostConfig};
use serde_json::Value;
use tokio::time::timeout;

use super::ports::replica_servers;
use crate::{
    App,
    deploy::args,
    docker::{self, label},
    machine::Machine,
};

const HELPER: &str = "alpine:3.22.6@sha256:5291449c3df73caf6ed85e649dec1b9e818b39a5d8c871e97afc13e9cd5e8fa8";
const FORWARD: &str = "SERVE-DB-ALLOW";
const INPUT: &str = "SERVE-DB-ALLOW-IN";

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub port: u16,
    pub allow: Vec<String>,
}

/// Rules for one kind of address. Replies carry the same port the other way round, so only what comes from the
/// client is matched; what is open already stays open.
fn rules(entries: &[Entry], v6: bool) -> String {
    let mut out = vec!["*filter".to_owned(), format!(":{FORWARD} - [0:0]"), format!(":{INPUT} - [0:0]"), format!("-A {INPUT} -i lo -j RETURN")];
    for e in entries {
        let ranges = || e.allow.iter().filter(|r| r.contains(':') == v6);
        let sent = format!("-p tcp -m conntrack --ctstate DNAT --ctorigdstport {} --ctdir ORIGINAL", e.port);
        out.extend(ranges().map(|r| format!("-A {FORWARD} {sent} -s {r} -j RETURN")));
        out.push(format!("-A {FORWARD} {sent} -j DROP"));
        out.extend(ranges().map(|r| format!("-A {INPUT} -p tcp --dport {} -s {r} -j RETURN", e.port)));
        out.push(format!("-A {INPUT} -p tcp --dport {} -m conntrack --ctstate NEW -j DROP", e.port));
    }
    out.push("COMMIT\n".into());
    out.join("\n")
}

/// Replaces the rules, run on the server itself. It fails unless they are in place afterwards.
fn script(entries: &[Entry]) -> String {
    let missing = if entries.is_empty() { "exit 0" } else { r#"fail "iptables is not installed on this server""# };
    let lines = [
        "set -u".to_owned(),
        r#"fail() { echo "$*" >&2; exit 1; }"#.into(),
        // The one Docker uses here: a server can have both.
        r#"pick() { for b in nft legacy; do if command -v "$1-$b" >/dev/null 2>&1 && { "$1-$b" -w 10 -t filter -S DOCKER-USER >/dev/null 2>&1 || "$1-$b" -w 10 -t nat -S DOCKER >/dev/null 2>&1; }; then echo "$1-$b"; return; fi; done; if command -v "$1-nft" >/dev/null 2>&1; then echo "$1-nft"; elif command -v "$1" >/dev/null 2>&1; then echo "$1"; fi; }"#.into(),
        "apply() {".into(),
        "  HOOK=FORWARD; $T -w 10 -S DOCKER-USER >/dev/null 2>&1 && HOOK=DOCKER-USER".into(),
        r#"  printf "%s" "$1" | $T-restore -w 10 --noflush || fail "$T rejected the rules""#.into(),
        format!(r#"  $T -w 10 -C $HOOK -j {FORWARD} 2>/dev/null || $T -w 10 -I $HOOK 1 -j {FORWARD} || fail "could not hook $HOOK""#),
        format!(r#"  $T -w 10 -C INPUT -j {INPUT} 2>/dev/null || $T -w 10 -I INPUT 1 -j {INPUT} || fail "could not hook INPUT""#),
        format!(r#"  $T -w 10 -C $HOOK -j {FORWARD} 2>/dev/null && $T -w 10 -C INPUT -j {INPUT} 2>/dev/null || fail "the rules are not in place on $T""#),
        "}".into(),
        format!(r#"T=$(pick iptables); [ -n "$T" ] || {{ {missing}; }}"#),
        format!("apply '{}'", rules(entries, false)),
        format!("T=$(pick ip6tables); [ -z \"$T\" ] || apply '{}'", rules(entries, true)),
        "echo applied".into(),
    ];
    lines.join("\n")
}

/// The ports of a server with a list. Only one a database's own container has right now: a saved port must not
/// close one that belongs to something else. `starting`: this one is about to have it.
async fn entries(app: &App, server_id: &str, starting: Option<&str>) -> anyhow::Result<Vec<Entry>> {
    let rows: Vec<(String, String, Value)> =
        sqlx::query_as("select id, server_id, database from service where type = 'database' and jsonb_typeof(database) = 'object'").fetch_all(&app.db).await?;
    let mut wanted: Vec<(String, Entry)> = Vec::new();
    let mut add = |id: &str, port: &Value, bind: &Value, allow: &Value| {
        let allow: Vec<String> = allow.as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect();
        if let Some(port) = port.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0 && bind != "127.0.0.1" && !allow.is_empty()) {
            wanted.push((id.into(), Entry { port, allow }));
        }
    };
    for (id, server, cfg) in &rows {
        let (pooler, replica) = (&cfg["pooler"]["public"], &cfg["replica"]["public"]);
        if server == server_id {
            add(id, &cfg["publicPort"], &cfg["publicBind"], &cfg["publicAllow"]);
            if cfg["pooler"]["enabled"] == true {
                add(id, &pooler["port"], &pooler["bind"], &pooler["allow"]);
            }
        }
        if replica_servers(server, cfg).iter().any(|s| s == server_id) {
            add(id, &replica["port"], &replica["bind"], &replica["allow"]);
        }
    }
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let running = app.machine(server_id).await?.docker.list_containers(None::<bollard::query_parameters::ListContainersOptions>).await?;
    let has = |id: &str, port: u16| {
        let own = |c: &bollard::models::ContainerSummary| c.labels.as_ref().and_then(|l| l.get(label::SERVICE)).is_some_and(|s| s == id);
        starting == Some(id) || running.iter().any(|c| own(c) && c.ports.iter().flatten().any(|p| p.public_port == Some(port)))
    };
    let mut out: Vec<Entry> = wanted.into_iter().filter(|(id, e)| has(id, e.port)).map(|(_, e)| e).collect();
    out.sort_by_key(|e| e.port);
    out.dedup_by_key(|e| e.port);
    Ok(out)
}

/// Runs a script on the server itself: a container for it alone enters the server's own namespaces.
pub async fn on_host(m: &Machine, script: &str) -> anyhow::Result<()> {
    let body = ContainerCreateBody {
        image: Some(HELPER.into()),
        cmd: Some(args(["nsenter", "-t", "1", "-m", "-n", "--", "sh", "-c", script])),
        labels: Some(HashMap::from([(label::KIND.to_owned(), "firewall".to_owned())])),
        host_config: Some(HostConfig { privileged: Some(true), pid_mode: Some("host".into()), network_mode: Some("host".into()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let ran = timeout(Duration::from_secs(60), docker::run_once(&m.docker, body, |_| {})).await;
    let (code, said) = ran.context("the firewall helper did not finish in a minute")??;
    if code != 0 {
        let lines: Vec<&str> = said.trim().lines().collect();
        let end = lines[lines.len().saturating_sub(2)..].join(" ");
        if end.is_empty() { bail!("exit code {code}") } else { bail!("{end}") }
    }
    Ok(())
}

/// What each server last got. One we have not looked at may have rules from before Serve started.
static APPLIED: LazyLock<Mutex<HashMap<String, Vec<Entry>>>> = LazyLock::new(Mutex::default);

fn is_clear(server_id: &str) -> bool {
    APPLIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(server_id).is_some_and(Vec::is_empty)
}

/// Whether a server's firewall needs a run: something is listed, or rules may be left from before.
pub async fn is_pending(app: &App, server_id: &str, starting: Option<&str>) -> anyhow::Result<bool> {
    Ok(!is_clear(server_id) || !entries(app, server_id, starting).await?.is_empty())
}

pub async fn apply(app: &App, server_id: &str, starting: Option<&str>) -> anyhow::Result<()> {
    let list = entries(app, server_id, starting).await?;
    on_host(&*app.machine(server_id).await?, &script(&list)).await?;
    APPLIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(server_id.to_owned(), list);
    Ok(())
}

/// Servers with lists get them again, since a restart of the server takes them away. One whose last list went
/// is cleared once.
pub async fn sync(app: &App) -> anyhow::Result<()> {
    let servers: Vec<String> = sqlx::query_scalar("select id from server where status = 'ready'").fetch_all(&app.db).await?;
    for id in servers {
        let done = async { if is_pending(app, &id, None).await? { apply(app, &id, None).await } else { Ok(()) } };
        if let Err(e) = done.await {
            tracing::error!("[db-allowlist] {id}: {e:#}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn the_script_is_what_node_ran() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/engines.json")).unwrap();
        for c in cases.iter().filter(|c| c["kind"] == "allow") {
            let of = |e: &Value| Entry { port: e["port"].as_u64().unwrap() as u16, allow: e["allow"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().into()).collect() };
            let list: Vec<Entry> = c["entries"].as_array().unwrap().iter().map(of).collect();
            assert_eq!(script(&list), c["script"].as_str().unwrap());
        }
    }
}
