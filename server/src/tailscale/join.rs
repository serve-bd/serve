//! How a machine gets into a tailnet.

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    Tailnet,
    api::{self, Device},
    by_key, text, with_device,
};
use crate::{
    App,
    instance::now_iso,
    machine::sh,
    servers::{
        host,
        join::{Refused, USED, hashed, server_of},
    },
    worker::queue::{Job, enqueue},
};

/// A key is made when the command runs, so a short life is enough.
const KEY_SECONDS: i64 = 3600;

/* The scripts */

/// What a machine runs, as root, to connect through the tailnet.
pub fn script(url: &str, user: &str) -> String {
    include_str!("../../data/servers/join-tailscale.sh").replace("'@URL@'", &sh(url)).replace("'@USER@'", &sh(user))
}

const PROBE: &str = include_str!("../../data/servers/tailscale-probe.sh");
const RESUME: &str = include_str!("../../data/servers/tailscale-resume.sh");

fn up(key: &str, hostname: &str, again: bool) -> String {
    include_str!("../../data/servers/tailscale-up.sh")
        .replace("'Joining the tailnet as @HOSTNAME@'", &sh(&format!("Joining the tailnet as {hostname}")))
        .replace("'@KEY@'", &sh(key))
        .replace("'@HOSTNAME@'", &sh(hostname))
        .replace("@REAUTH@", if again { " --force-reauth" } else { "" })
}

/// What Tailscale is on a machine.
#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub state: String,
    pub node_key: Option<String>,
    pub suffix: Option<String>,
}

/// A machine that is not signed in shows no key, or one of zeros.
pub fn real_key(key: &str) -> Option<String> {
    let digits = key.strip_prefix("nodekey:")?;
    let fine = digits.len() >= 16 && digits.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) && digits.bytes().any(|b| b != b'0');
    fine.then(|| key.to_owned())
}

/// KEY=value lines. None: this system has no Tailscale through Serve.
fn read(output: &str) -> Option<Found> {
    let get = |key: &str| output.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    if get("TS_OS").as_deref() == Some("unsupported") {
        return None;
    }
    Some(Found { state: get("TS_STATE").unwrap_or_default(), node_key: get("TS_NODEKEY").and_then(|k| real_key(&k)), suffix: get("TS_SUFFIX") })
}

/* Joining */

#[derive(FromRow)]
struct Server {
    id: String,
    name: String,
    username: String,
    is_local: bool,
    status: String,
    tailscale: Option<Value>,
    in_mesh: bool,
    is_owned: bool,
    key: Option<String>,
}

impl Server {
    async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(
            "select s.id, s.name, s.username, s.is_local, s.status, s.tailscale, coalesce(s.mesh->'enabled' = 'true', false) as in_mesh, s.owner_organization_id is not null as is_owned, k.public_key as key
             from server s left join private_key k on k.id = s.private_key_id where s.id = $1",
        )
        .bind(id)
        .fetch_optional(&app.db)
        .await
    }

    fn ts(&self) -> &Value {
        self.tailscale.as_ref().unwrap_or(&Value::Null)
    }
}

type Answer<T> = Result<T, Refused>;

/// What a machine needs to join: nothing when it is in this tailnet, else a key, made now.
struct Ready {
    hostname: String,
    key: Option<String>,
    /// It is signed in, to another one or with a device that is gone.
    again: bool,
}

/// One in another tailnet is moved only when `force` says so.
async fn prepare(app: &App, s: &Server, t: &Tailnet, found: &Found, force: bool) -> anyhow::Result<Answer<Ready>> {
    let mut c = t.client(app);
    let devices = match t.devices(app, &mut c).await {
        Ok(all) => all,
        Err(e) => return Ok(Err((502, format!("Serve could not read the tailnet: {e:#}")))),
    };
    let signed_in = found.node_key.is_some() && matches!(found.state.as_str(), "Running" | "Stopped" | "Starting");
    let key = found.node_key.as_deref().filter(|_| signed_in);
    if let Some(d) = by_key(&devices, key) {
        return Ok(Ok(Ready { hostname: d.hostname.clone(), key: None, again: false }));
    }
    // In this very tailnet, with a device that was removed or whose key ran out: it just joins again.
    let plain = |v: Option<&String>| v.map(|v| v.trim_end_matches('.').to_lowercase()).filter(|v| !v.is_empty());
    let same = plain(found.suffix.as_ref()).is_some_and(|own| Some(own) == plain(t.dns_suffix.as_ref()));
    if signed_in && !force && !same {
        let which = found.suffix.as_ref().map(|s| format!(" ({s})")).unwrap_or_default();
        return Ok(Err((
            409,
            format!(
                "This machine is already in another tailnet{which}. Joining {} takes it out of that one. To move it, run the command again with SERVE_TAILSCALE_FORCE=1 (curl ... | sudo SERVE_TAILSCALE_FORCE=1 bash), or sign it out first with: sudo tailscale logout",
                t.name
            ),
        )));
    }
    let hostname = api::hostname(&s.name, &devices, found.node_key.as_deref());
    // One of an earlier try that was never used must not stay good.
    if let Some(old) = text(s.ts(), "authKeyId") {
        let _ = c.delete_key(old).await;
    }
    let (id, key) = match c.make_key(&t.tag, &format!("Serve {}", s.name), KEY_SECONDS).await {
        Ok(made) => made,
        Err(e) => {
            t.note(app, Some(&format!("{e:#}")), &[]).await?;
            return Ok(Err((502, format!("Serve could not create a Tailscale auth key: {e:#}"))));
        }
    };
    t.keep(app, &c).await?;
    sqlx::query("update server set tailscale = tailscale || $2 where id = $1").bind(&s.id).bind(json!({ "authKeyId": id, "hostname": hostname })).execute(&app.db).await?;
    Ok(Ok(Ready { hostname, key: Some(key), again: signed_in }))
}

/// It can take a moment to show after it joined.
async fn device(app: &App, t: &Tailnet, key: &str) -> anyhow::Result<Option<Device>> {
    let mut c = t.client(app);
    for last in [false, false, false, false, true] {
        let all = t.devices(app, &mut c).await?;
        if let Some(d) = by_key(&all, Some(key)) {
            return Ok(Some(d.clone()));
        }
        if !last {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    Ok(None)
}

/// It joined: Serve looks for its device, since it trusts Tailscale and not the address that the machine tells, and
/// connects there from now on. `token`: the command that is used up with this.
async fn complete(app: &App, id: &str, key: &str, token: Option<&str>) -> anyhow::Result<Answer<(String, Option<String>)>> {
    let Some(s) = Server::find(app, id).await?.filter(|s| s.tailscale.as_ref().is_some_and(Value::is_object)) else {
        return Ok(Err((404, "This server does not use Tailscale any more.".into())));
    };
    let ts = s.ts();
    let Some(t) = Tailnet::find(app, text(ts, "tailnetId")).await? else {
        return Ok(Err((409, "The Tailscale integration this command was made for was removed. Connect Tailscale again and make a new command.".into())));
    };
    let d = match device(app, &t, key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            let why =
                format!("Serve cannot find this machine in the tailnet {}. Check that it shows in the Tailscale admin console under Machines, then run the command again.", t.name);
            return Ok(Err((409, why)));
        }
        Err(e) => return Ok(Err((502, format!("Serve could not read the tailnet: {e:#}")))),
    };
    let Some(address) = d.address().map(str::to_owned) else {
        return Ok(Err((409, "This machine has no Tailscale IPv4 address. Turn IPv4 on for the tailnet, then run the command again.".into())));
    };
    // Two servers on one machine would fight over its Docker.
    let twin: Option<String> =
        sqlx::query_scalar("select name from server where id <> $1 and tailscale->>'deviceId' = $2 limit 1").bind(id).bind(&d.id).fetch_optional(&app.db).await?;
    if let Some(name) = twin {
        return Ok(Err((409, format!("This machine is already in Serve as the server \"{name}\". Remove that server first, or use it instead."))));
    }
    let mut next = with_device(ts, &d);
    for k in ["tokenHash", "tokenExpiresAt", "authKeyId"] {
        next[k] = Value::Null;
    }
    next["joinedAt"] = now_iso().into();
    if !d.hostname.is_empty() {
        next["hostname"] = json!(d.hostname);
    }
    let host = d.dns_name().map_or_else(|| next["hostname"].as_str().unwrap_or_default().to_owned(), str::to_owned);
    // One that has no other way shows its name there as its address.
    let done = sqlx::query(
        "update server set tailscale = $2, host = case when $3 then $4 else host end, host_key = case when $3 then null else host_key end, status = case when $3 then 'validating' else status end,
           status_message = case when $3 then 'Connecting through Tailscale' else status_message end, updated_at = now() where id = $1 and ($5::text is null or tailscale->>'tokenHash' = $5)",
    )
    .bind(id)
    .bind(&next)
    .bind(ts["only"] == true)
    .bind(host)
    .bind(token.map(hashed))
    .execute(&app.db)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(Err((404, USED.into())));
    }
    // Used up: the tailnet's list stays tidy without it.
    if let Some(old) = text(ts, "authKeyId") {
        let _ = t.client(app).delete_key(old).await;
    }
    app.machines.forget(id).await;
    if !s.is_local {
        // Looked at again over the new way, which also keeps the key that the machine shows there.
        enqueue(&app.db, Job { kind: "server.setup", payload: json!({ "serverId": id }), key: Some(&format!("server:{id}")), ..Job::default() }).await?;
    }
    if s.in_mesh {
        enqueue(&app.db, Job { kind: "mesh.sync", key: Some("mesh"), ..Job::default() }).await?;
    }
    Ok(Ok((address, d.dns_name().map(str::to_owned))))
}

/// The two steps that the join command asks for: "key" gives it what it needs, "done" ends it.
pub async fn step(app: &App, token: &str, get: impl Fn(&str) -> String) -> anyhow::Result<Answer<String>> {
    let Some(id) = server_of(app, "tailscale", token).await? else { return Ok(Err((404, USED.into()))) };
    // The tailnet is the instance's: no organization's server joins it.
    let Some(s) = Server::find(app, &id).await?.filter(|s| !s.is_local && !s.is_owned) else { return Ok(Err((404, USED.into()))) };
    let node_key = real_key(&get("nodeKey"));
    match get("step").as_str() {
        "key" => {
            let Some(t) = Tailnet::find(app, text(s.ts(), "tailnetId")).await? else {
                return Ok(Err((409, "The Tailscale integration this command was made for was removed. Connect Tailscale again and make a new command.".into())));
            };
            let Some(own) = &s.key else { return Ok(Err((409, "This server has no SSH key in the dashboard.".into()))) };
            let found = Found { state: get("state"), node_key, suffix: Some(get("suffix")).filter(|s| !s.is_empty() && s.len() <= 253) };
            let ready = match prepare(app, &s, &t, &found, get("force") == "1").await? {
                Ok(r) => r,
                Err(no) => return Ok(Err(no)),
            };
            let rest = ready.key.map_or_else(|| "ALREADY=1\n".into(), |k| format!("ALREADY=0\nAUTH_KEY={k}\n"));
            Ok(Ok(format!("SERVE_KEY={}\nSSH_USER={}\nTS_HOSTNAME={}\n{rest}", own.trim(), s.username, ready.hostname)))
        }
        "done" => {
            let Some(key) = node_key else { return Ok(Err((400, "Send the machine's Tailscale node key.".into()))) };
            Ok(complete(app, &id, &key, Some(token)).await?.map(|(address, _)| format!("OK {address}\n")))
        }
        _ => Ok(Err((400, "Unknown step.".into()))),
    }
}

/// Puts a server that Serve reaches now into the tailnet: nobody has to copy a command. The answer is its address.
pub async fn by_itself(app: &App, id: &str, force: bool) -> anyhow::Result<Answer<String>> {
    let no = |why: &str| Ok(Err((409, why.to_owned())));
    let Some(s) = Server::find(app, id).await?.filter(|s| s.tailscale.is_some() && (s.is_local || s.status == "ready")) else {
        return no("This server is not set to use Tailscale.");
    };
    let Some(t) = Tailnet::find(app, text(s.ts(), "tailnetId")).await? else { return no("The Tailscale integration was removed.") };
    // The usual way, while it joins.
    let m = app.machine(id).await?;
    let run = async |script: &str, seconds: u64| -> anyhow::Result<Result<String, String>> {
        let out = host::run(&m, script, Duration::from_secs(seconds), None).await?;
        if out.code == 0 {
            return Ok(Ok(out.stdout));
        }
        let said = if out.stderr.trim().is_empty() { out.stdout } else { out.stderr };
        let said = plain(&said);
        let lines: Vec<&str> = said.lines().filter(|l| !l.trim().is_empty()).collect();
        let end = lines[lines.len().saturating_sub(4)..].join(" ");
        Ok(Err(if end.is_empty() { format!("exit code {}", out.code) } else { end }))
    };
    let found = match run(PROBE, 60).await? {
        Ok(said) => read(&said),
        Err(why) => return no(&why),
    };
    let Some(found) = found else { return no("Tailscale through Serve works on Linux only.") };
    let ready = match prepare(app, &s, &t, &found, force).await? {
        Ok(r) => r,
        Err(no) => return Ok(Err(no)),
    };
    let joined = match &ready.key {
        None => run(RESUME, 120).await?,
        Some(key) => run(&up(key, &ready.hostname, ready.again), 360).await?,
    };
    let key = match joined {
        Ok(said) => read(&said).and_then(|f| f.node_key),
        Err(why) => return no(&why),
    };
    let Some(key) = key else { return no("Tailscale came up, but its node key could not be read. Try again.") };
    Ok(complete(app, id, &key, None).await?.map(|(address, _)| address))
}

/// Without the colors of a terminal.
fn plain(text: &str) -> String {
    static COLOR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").expect("the pattern is valid"));
    COLOR.replace_all(text, "").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts() {
        let key = format!("nodekey:{}", "ab".repeat(16));
        let f = read(&format!("x\nTS_STATE=Running\nTS_NODEKEY={key}\nTS_SUFFIX=a.ts.net\n")).unwrap();
        assert_eq!(f, Found { state: "Running".into(), node_key: Some(key), suffix: Some("a.ts.net".into()) });
        assert_eq!((read("TS_OS=unsupported"), read("TS_INSTALLED=0").unwrap(), real_key("nodekey:0000000000000000")), (None, Found::default(), None));
        for s in [up("k'1", "serve-a", true), script("http://x/y", "me"), PROBE.into(), RESUME.into()] {
            assert!(!s.contains("'@") && !s.contains("@REAUTH@"), "{s}");
            assert!(std::process::Command::new("bash").args(["-n", "-c", &s]).status().unwrap().success());
        }
        assert!(up("k", "h", true).contains("--timeout=90s --force-reauth ||") && up("k", "h", false).contains("--timeout=90s ||"));
        assert_eq!(plain("\u{1b}[31mError:\u{1b}[0m x"), "Error: x");
    }
}
