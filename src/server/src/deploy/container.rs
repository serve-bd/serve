//! Containers of apps and databases.

use std::{collections::BTreeMap, sync::LazyLock, time::Duration};

use anyhow::bail;
use bollard::{
    Docker,
    models::{ContainerCreateBody, ContainerInspectResponse, HealthStatusEnum},
    query_parameters::{CreateContainerOptionsBuilder, RemoveContainerOptionsBuilder},
};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::time::{Instant, timeout};

use super::{
    Run,
    volumes::{binds, list},
};
use crate::{docker, docker::networks, machine::Machine, variables::vars::Vars};

/// How Docker checks a container, in seconds.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub interval: u64,
    pub timeout: u64,
    pub retries: u64,
    pub start_period: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Self { interval: 5, timeout: 5, retries: 10, start_period: 10 }
    }
}

pub struct Spec<'a> {
    pub name: &'a str,
    pub image: &'a str,
    pub slug: &'a str,
    pub service_id: &'a str,
    pub deployment_id: Option<&'a str>,
    pub kind: &'a str,
    pub env: &'a Vars,
    pub runtime: &'a Value,
    /// Its names on the network. None: it answers to no name.
    pub aliases: Vec<String>,
    pub network: &'a str,
    pub cmd: Option<Vec<String>>,
    pub healthcheck: Option<Vec<String>>,
    pub timing: Timing,
    pub more_binds: Vec<String>,
}

/// The names other services use: always the slug, and the private hostname someone chose.
pub fn aliases(slug: &str, hostname: Option<&str>) -> Vec<String> {
    let own = hostname.filter(|h| !h.is_empty() && *h != slug);
    std::iter::once(slug).chain(own).map(str::to_owned).collect()
}

/// A setting that is there and says something.
fn set(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::Bool(true) => true,
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

pub fn restart_policy(policy: &str) -> Value {
    if policy == "on-failure" { json!({ "Name": policy, "MaximumRetryCount": 5 }) } else { json!({ "Name": policy }) }
}

/// Labels people may set: Serve's and Docker's own stay theirs.
fn own_labels(r: &Value) -> Map<String, Value> {
    let fine = |k: &str| !k.is_empty() && !k.starts_with("serve.") && !k.starts_with("com.docker.") && k.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b));
    list(r, "labels").iter().map(|l| (text(&l["key"]).trim().to_owned(), l["value"].clone())).filter(|(k, _)| fine(k)).collect()
}

fn extra_hosts(r: &Value) -> Vec<String> {
    static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z0-9.-]+:([0-9a-f.:]+|host-gateway)$").expect("the pattern is valid"));
    let own = list(r, "extraHosts").iter().map(|l| text(l).trim()).filter(|l| HOST.is_match(l));
    std::iter::once("host.docker.internal:host-gateway").chain(own).map(str::to_owned).collect()
}

/// What Docker is asked for. `service_dir`: where the service's files are on the server.
pub fn body(s: &Spec<'_>, service_dir: &str) -> anyhow::Result<ContainerCreateBody> {
    const MB: i64 = 1024 * 1024;
    let r = s.runtime;
    // Left out when it is not set, so Docker decides.
    let maybe = |key: &str| Some(r[key].clone()).filter(set);
    let bytes = |key: &str| r[key].as_i64().filter(|n| *n > 0).map(|n| n * MB);
    let mut exposed = Map::new();
    let mut bindings: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    if let Some(port) = r["port"].as_i64().filter(|p| *p != 0) {
        exposed.insert(format!("{port}/tcp"), json!({}));
    }
    for p in list(r, "ports") {
        let key = format!("{}/{}", p["container"], text(&p["protocol"]));
        exposed.insert(key.clone(), json!({}));
        let mut to = json!({ "HostPort": p["host"].to_string() });
        if let Some(ip) = p["bindAddress"].as_str().filter(|ip| !ip.is_empty() && *ip != "0.0.0.0") {
            to["HostIp"] = json!(ip);
        }
        bindings.entry(key).or_default().push(to);
    }
    let mut labels = own_labels(r);
    let own = [(docker::label::MANAGED, "true"), (docker::label::SERVICE, s.service_id), (docker::label::SLUG, s.slug), (docker::label::KIND, s.kind)];
    for (key, value) in own.into_iter().chain(s.deployment_id.map(|d| (docker::label::DEPLOYMENT, d))) {
        labels.insert(key.into(), json!(value));
    }
    let command = r["command"].as_str().filter(|c| !c.is_empty()).map(|c| super::args(["sh", "-c", c]));
    let seconds = |n: u64| n * 1_000_000_000;
    let health = s.healthcheck.as_ref().map(|test| {
        let t = s.timing;
        json!({ "Test": test, "Interval": seconds(t.interval), "Timeout": seconds(t.timeout), "Retries": t.retries, "StartPeriod": seconds(t.start_period) })
    });
    let mut security: Vec<Value> = if r["noNewPrivileges"] == true { vec![json!("no-new-privileges")] } else { Vec::new() };
    security.extend_from_slice(list(r, "securityOpt"));
    let mut mounts = binds(s.slug, list(r, "volumes"), service_dir);
    mounts.extend(s.more_binds.iter().cloned());
    let devices: Vec<Value> = list(r, "devices")
        .iter()
        .map(|d| json!({ "PathOnHost": d["host"], "PathInContainer": if set(&d["container"]) { &d["container"] } else { &d["host"] }, "CgroupPermissions": d["permissions"].as_str().unwrap_or("rwm") }))
        .collect();
    let gpus = maybe("gpus").map(|n| json!([{ "Driver": "nvidia", "Count": if n == "all" { json!(-1) } else { n }, "Capabilities": [["gpu"]] }]));
    let limits: Vec<Value> = list(r, "ulimits").iter().map(|u| json!({ "Name": u["name"], "Soft": u["soft"], "Hard": u["hard"] })).collect();
    let swap = bytes("memoryLimit").zip(r["swapLimit"].as_i64()).map(|(memory, swap)| memory + swap * MB);
    let mut whole = json!({
        "Image": s.image,
        "Entrypoint": maybe("entrypoint"),
        "Env": s.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
        "Cmd": s.cmd.clone().or(command),
        "WorkingDir": maybe("workingDir"),
        "User": maybe("user"),
        "StopSignal": maybe("stopSignal"),
        "StopTimeout": r["stopTimeout"],
        "Labels": labels,
        "ExposedPorts": exposed,
        "Healthcheck": health,
        "HostConfig": {
            "Binds": mounts,
            "PortBindings": bindings,
            "RestartPolicy": restart_policy(r["restartPolicy"].as_str().unwrap_or("unless-stopped")),
            "NanoCpus": r["cpuLimit"].as_f64().filter(|c| *c > 0.0).map(|c| (c * 1e9).round() as i64),
            "Memory": bytes("memoryLimit"),
            "MemoryReservation": bytes("memoryReservation"),
            "MemorySwap": swap,
            "MemorySwappiness": r["swappiness"],
            "CpusetCpus": maybe("cpuset"),
            "CpuShares": r["cpuWeight"],
            "LogConfig": {
                "Type": "json-file",
                "Config": { "max-size": format!("{}m", r["logMaxSizeMb"].as_i64().unwrap_or(20)), "max-file": r["logMaxFiles"].as_i64().unwrap_or(5).to_string() },
            },
            "ExtraHosts": extra_hosts(r),
            "Init": r["init"].as_bool().unwrap_or(true),
            "ShmSize": bytes("shmSize"),
            "Privileged": maybe("privileged"),
            "CapAdd": maybe("capAdd"),
            "CapDrop": maybe("capDrop"),
            "SecurityOpt": Some(security).filter(|s| !s.is_empty()),
            "Devices": Some(devices).filter(|d| !d.is_empty()),
            "DeviceRequests": gpus,
            "Ulimits": Some(limits).filter(|l| !l.is_empty()),
            "Sysctls": maybe("sysctls"),
            "Dns": maybe("dns"),
            "DnsSearch": maybe("dnsSearch"),
            "DnsOptions": maybe("dnsOptions"),
        },
        "NetworkingConfig": { "EndpointsConfig": { s.network: { "Aliases": s.aliases } } },
    });
    for part in ["", "/HostConfig"] {
        if let Some(o) = whole.pointer_mut(part).and_then(Value::as_object_mut) {
            o.retain(|_, v| !v.is_null());
        }
    }
    Ok(serde_json::from_value(whole)?)
}

/// A clear error when GPUs were asked for and the server has none to give.
fn gpu_error(why: String, r: &Value) -> anyhow::Error {
    let lower = why.to_lowercase();
    if set(&r["gpus"]) && (lower.contains("could not select device driver") || lower.contains("nvidia")) {
        let why = why.trim();
        return anyhow::anyhow!(
            "This server cannot give containers GPUs: the NVIDIA driver or the NVIDIA Container Toolkit is missing ({why}). Install them on the server, or turn off GPUs in Advanced settings."
        );
    }
    anyhow::anyhow!(why)
}

/// Makes a container and starts it. One that does not start is removed again.
pub async fn start(m: &Machine, s: &Spec<'_>) -> anyhow::Result<String> {
    let mut options = CreateContainerOptionsBuilder::default().name(s.name);
    if let Some(p) = s.runtime["platform"].as_str().filter(|p| !p.is_empty()) {
        options = options.platform(p);
    }
    let body = body(s, &m.path(&format!("services/{}", s.service_id)))?;
    let id = m.docker.create_container(Some(options.build()), body).await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))?.id;
    let ready = async {
        // Networks made outside Serve. One that is gone is no reason to stay down.
        for n in list(s.runtime, "networks").iter().filter(|_| !s.aliases.is_empty()) {
            let names = list(n, "aliases").iter().map(|a| text(a).to_owned()).collect();
            if let Err(e) = networks::join_as(m, &id, text(&n["name"]), names).await
                && docker::status(&e) != Some(404)
            {
                bail!("Could not join the network {}: {}", text(&n["name"]), docker::reason(&e));
            }
        }
        m.docker.start_container(&id, None).await.map_err(|e| gpu_error(docker::reason(&e), s.runtime))
    }
    .await;
    if let Err(e) = ready {
        let _ = m.docker.remove_container(&id, Some(RemoveContainerOptionsBuilder::default().force(true).build())).await;
        return Err(e);
    }
    Ok(id)
}

/* Health */

/// "200-399", "200,204" or both. Anything else takes every answer below 500.
pub fn accepts(spec: &str, status: u16) -> bool {
    let part = |p: &str| {
        let number = |n: &str| Some(n.trim()).filter(|n| n.len() == 3).and_then(|n| n.parse::<u16>().ok());
        match p.split_once('-') {
            Some((from, to)) => Some((number(from)?, number(to)?)),
            None => number(p).map(|n| (n, n)),
        }
    };
    let parts: Option<Vec<(u16, u16)>> = spec.split(',').map(str::trim).filter(|p| !p.is_empty()).map(part).collect();
    match parts.filter(|p| !p.is_empty()) {
        Some(parts) => parts.iter().any(|(from, to)| (*from..=*to).contains(&status)),
        None => status > 0 && status < 500,
    }
}

/// Asks from inside the proxy's container, which is in every network. None when there is no proxy yet.
async fn through_proxy(m: &Machine, ip: &str, port: i64, path: Option<&str>, spec: &str) -> Option<bool> {
    static STATUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"HTTP/[\d.]+\s+(\d{3})").expect("the pattern is valid"));
    let port_text = port.to_string();
    let address = path.map(|p| format!("http://{ip}:{port}{p}"));
    let command = match &address {
        Some(url) => vec!["wget", "-S", "-q", "-T", "4", "-O", "/dev/null", url],
        None => vec!["nc", "-z", "-w", "2", ip, &port_text],
    };
    match docker::exec(&m.docker, &m.proxy_container(), &command, &[]).await {
        Ok((code, _)) if path.is_none() => Some(code == 0),
        // The last answer: the ones before it are redirects.
        Ok((_, said)) => Some(STATUS.captures_iter(&said).last().and_then(|c| c[1].parse().ok()).is_some_and(|s| accepts(spec, s))),
        Err(e) if e.downcast_ref().and_then(docker::status).is_some_and(|s| matches!(s, 404 | 409)) => None,
        Err(_) => Some(false),
    }
}

async fn directly(ip: &str, port: i64, path: Option<&str>, spec: &str) -> bool {
    static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().timeout(Duration::from_secs(4)).build().expect("the client has no odd settings")
    });
    match path {
        Some(path) => HTTP.get(format!("http://{ip}:{port}{path}")).send().await.is_ok_and(|a| accepts(spec, a.status().as_u16())),
        None => matches!(timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(format!("{ip}:{port}"))).await, Ok(Ok(_))),
    }
}

async fn logs_end(d: &Docker, container: &str) -> String {
    let said = docker::last_lines(d, container, 30).await.unwrap_or_default();
    let said = said.trim();
    if said.is_empty() { String::new() } else { format!("\n--- last logs ---\n{said}") }
}

/// Waits until a container is healthy: it runs, passes Docker's own check, and answers on its port and path.
pub async fn wait_healthy(run: &Run, m: &Machine, id: &str, r: &Value, network: &str) -> anyhow::Result<()> {
    let number = |key: &str| r[key].as_i64().filter(|n| *n > 0);
    let port = number("healthcheckPort").or_else(|| number("port"));
    let path = r["healthcheckPath"].as_str().filter(|p| !p.is_empty()).map(|p| if p.starts_with('/') { p.to_owned() } else { format!("/{p}") });
    let spec = r["healthcheckStatus"].as_str().unwrap_or_default();
    let limit = r["healthcheckTimeout"].as_u64().unwrap_or(120);
    let interval = Duration::from_secs(r["healthcheckInterval"].as_u64().unwrap_or(1).max(1));
    let needed = r["healthcheckSuccesses"].as_u64().unwrap_or(1).max(1);
    // Serve in a container cannot reach the other networks itself.
    let direct = m.is_local() && !std::path::Path::new("/.dockerenv").exists();
    if let Some(wait) = number("healthcheckStartPeriod") {
        run.log.line(format!("Waiting {wait}s before the first health check"));
        run.cancel.sleep(Duration::from_secs(wait.unsigned_abs())).await?;
    }
    let mut last = String::new();
    let mut note = |text: String| {
        if text != last {
            run.log.line(&text);
            last = text;
        }
    };
    let (started, mut stable, mut passed, mut no_proxy) = (Instant::now(), None, 0, false);
    while started.elapsed() < Duration::from_secs(limit) {
        let ContainerInspectResponse { state, restart_count, network_settings, .. } = m.docker.inspect_container(id, None).await?;
        let state = state.unwrap_or_default();
        if state.running != Some(true) || state.restarting == Some(true) {
            let ended = state.status.is_some_and(|s| s.to_string() == "exited");
            if ended || state.restarting == Some(true) || restart_count.unwrap_or(0) > 0 {
                bail!("Container exited with code {}.{}", state.exit_code.unwrap_or(0), logs_end(&m.docker, id).await);
            }
            run.cancel.sleep(Duration::from_millis(500)).await?;
            continue;
        }
        if let Some(now) = state.health.and_then(|h| h.status).filter(|h| !matches!(h, HealthStatusEnum::HEALTHY | HealthStatusEnum::NONE | HealthStatusEnum::EMPTY)) {
            note(format!("Waiting for container healthcheck ({now})"));
            run.cancel.sleep(Duration::from_secs(1)).await?;
            continue;
        }
        let ip = network_settings.and_then(|n| n.networks?.remove(network)?.ip_address).filter(|ip| !ip.is_empty());
        if let (Some(port), Some(ip)) = (port, ip) {
            let answer = async { Ok(if direct { Some(directly(&ip, port, path.as_deref(), spec).await) } else { through_proxy(m, &ip, port, path.as_deref(), spec).await }) };
            let answer = run.cancel.or(answer).await?;
            if answer.is_none() && !no_proxy {
                run.log.line("Proxy not running on this server yet, skipping the port check");
                no_proxy = true;
            }
            if answer == Some(false) {
                (stable, passed) = (None, 0);
                note(match &path {
                    Some(path) => format!("Waiting for {path} to respond on port {port}{}", if spec.is_empty() { String::new() } else { format!(" with {spec}") }),
                    None => format!("Waiting for the app to listen on port {port}"),
                });
                run.cancel.sleep(interval).await?;
                continue;
            }
            passed += 1;
            if passed < needed {
                note(format!("Health check passed {passed} of {needed} times"));
                run.cancel.sleep(interval).await?;
                continue;
            }
        }
        let since = *stable.get_or_insert_with(Instant::now);
        if since.elapsed() >= Duration::from_millis(if port.is_some() { 1500 } else { 5000 }) {
            return Ok(());
        }
        run.cancel.sleep(Duration::from_millis(500)).await?;
    }
    let hint = number("port").map(|p| format!(" Make sure the app listens on 0.0.0.0:{p}.")).unwrap_or_default();
    bail!("Healthcheck timed out after {limit}s.{hint}{}", logs_end(&m.docker, id).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses() {
        assert!(accepts("", 404) && !accepts("", 500) && accepts("200-299, 304", 304) && !accepts("200-299,304", 302) && accepts("nope", 499) && accepts("20", 404));
    }

    #[test]
    fn asks_docker_for() {
        let env = Vars::from_iter([("A".to_owned(), "1".to_owned())]);
        let runtime = json!({
            "port": 80, "ports": [{ "host": 8081, "container": 80, "protocol": "tcp", "bindAddress": "127.0.0.1" }, { "host": 53, "container": 53, "protocol": "udp" }],
            "volumes": [], "command": "npm start", "restartPolicy": "on-failure", "cpuLimit": 0.5, "memoryLimit": 256, "swapLimit": 0, "swappiness": null, "privileged": false,
            "labels": [{ "key": "serve.x", "value": "no" }, { "key": "a.b", "value": "c" }], "gpus": "all", "extraHosts": ["db:10.0.0.1", "bad"], "sysctls": { "net.core.somaxconn": "9" },
            "ulimits": [{ "name": "nofile", "soft": 1, "hard": 2 }], "noNewPrivileges": true, "entrypoint": [], "init": false,
        });
        let spec = Spec {
            name: "web-1",
            image: "x",
            slug: "web",
            service_id: "s",
            deployment_id: Some("d"),
            kind: "app",
            env: &env,
            runtime: &runtime,
            aliases: aliases("web", Some("front")),
            network: "n",
            cmd: None,
            healthcheck: Some(super::super::args(["CMD", "true"])),
            timing: Timing::default(),
            more_binds: vec!["/a:/b".into()],
        };
        let got = serde_json::to_value(body(&spec, "/s").unwrap()).unwrap();
        let host = &got["HostConfig"];
        assert_eq!(got["Cmd"], json!(["sh", "-c", "npm start"]));
        assert_eq!((&got["Labels"]["a.b"], &got["Labels"]["serve.x"], &got["Labels"]["serve.kind"]), (&json!("c"), &Value::Null, &json!("app")));
        assert_eq!(host["PortBindings"]["80/tcp"], json!([{ "HostIp": "127.0.0.1", "HostPort": "8081" }]));
        assert_eq!(host["RestartPolicy"], json!({ "Name": "on-failure", "MaximumRetryCount": 5 }));
        assert_eq!((&host["NanoCpus"], &host["Memory"], &host["MemorySwap"]), (&json!(500_000_000), &json!(268_435_456), &json!(268_435_456)));
        assert_eq!(
            (&host["Init"], &host["DeviceRequests"][0]["Count"], &host["ExtraHosts"][1], &host["Binds"][0]),
            (&json!(false), &json!(-1), &json!("db:10.0.0.1"), &json!("/a:/b"))
        );
        assert_eq!(got["NetworkingConfig"]["EndpointsConfig"]["n"]["Aliases"], json!(["web", "front"]));
        assert_eq!((&host["SecurityOpt"], &host["Ulimits"][0]["Hard"], &got["Healthcheck"]["Interval"]), (&json!(["no-new-privileges"]), &json!(2), &json!(5_000_000_000_u64)));
        assert!(got.get("Entrypoint").is_none() && host.get("Privileged").is_none());
    }
}
