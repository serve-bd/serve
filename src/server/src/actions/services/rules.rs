//! What the settings of a service may say. Each value is checked by its name and comes back as it is saved.

use std::{collections::HashSet, net::IpAddr, sync::LazyLock};

use regex::Regex;
use serde_json::{Map, Value, json};

use super::super::{Failure, Result, given_text, told};
use crate::git::clone;

type Checked = Result<Value>;

/// A pattern used once at its place.
macro_rules! pattern {
    ($text:literal) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("the pattern is valid"));
        &*PATTERN
    }};
}

/// Profiles of AppArmor, seccomp and SELinux, and systempaths=unconfined.
pub static SECURITY_OPTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(apparmor|seccomp|label|systempaths)[=:][^\s,]{1,200}$").expect("the pattern is valid"));

fn wrong(key: &str, why: impl std::fmt::Display) -> Failure {
    told(format!("{key}: {why}"))
}

fn int(key: &str, v: &Value, min: i64, max: i64) -> Checked {
    let n = v.as_i64().or_else(|| v.as_f64().filter(|n| n.fract() == 0.0).map(|n| n as i64));
    n.filter(|n| (min..=max).contains(n)).map(Value::from).ok_or_else(|| wrong(key, format_args!("Use a whole number from {min} to {max}")))
}

fn text(key: &str, v: &Value, most: usize) -> Checked {
    let text = v.as_str().ok_or_else(|| wrong(key, "Use text"))?;
    if text.encode_utf16().count() > most { Err(wrong(key, format_args!("Use at most {most} characters"))) } else { Ok(json!(text)) }
}

fn flag(key: &str, v: &Value) -> Checked {
    v.as_bool().map(Value::from).ok_or_else(|| wrong(key, "Turn it on or off"))
}

fn one_of(key: &str, v: &Value, all: &[&str]) -> Checked {
    v.as_str().filter(|v| all.contains(v)).map(Value::from).ok_or_else(|| wrong(key, format_args!("Choose one of {}", all.join(", "))))
}

/// Text that fits a pattern, without the spaces around it.
fn like(key: &str, v: &Value, most: usize, pattern: &Regex, why: &str) -> Checked {
    let text = given_text(v).trim();
    if text.len() <= most && pattern.is_match(text) { Ok(json!(text)) } else { Err(wrong(key, why)) }
}

fn list(key: &str, v: &Value, most: usize, one: impl Fn(&Value) -> Checked) -> Checked {
    let all = v.as_array().ok_or_else(|| wrong(key, "Use a list"))?;
    if all.len() > most { Err(wrong(key, format_args!("Use at most {most}"))) } else { all.iter().map(one).collect::<Result<Vec<_>>>().map(Value::from) }
}

/// Persistent storage: each path in the container once, and never / itself.
pub fn volumes(key: &str, v: &Value) -> Checked {
    let mut seen = HashSet::new();
    let done = list(key, v, 50, |v| {
        let kind = given_text(&one_of(key, &v["kind"], &["volume", "bind", "file"])?).to_owned();
        let source = given_text(&v["source"]).trim().to_owned();
        let place = given_text(&v["mountPath"]).trim().to_owned();
        if source.is_empty() || source.len() > 500 {
            return Err(wrong(key, "Enter a name or path"));
        }
        if !place.starts_with('/') || place.contains(':') || place.len() > 500 {
            return Err(wrong(key, "Mount paths must be absolute"));
        }
        let mut out = json!({ "source": source, "mountPath": place, "kind": kind });
        for name in ["readOnly", "create", "external"] {
            if !v[name].is_null() {
                out[name] = flag(key, &v[name])?;
            }
        }
        if !v["content"].is_null() {
            if given_text(&v["content"]).encode_utf16().count() > 256_000 {
                return Err(wrong(key, "Files are limited to 250 KB"));
            }
            out["content"] = json!(given_text(&v["content"]));
        }
        if !v["hostType"].is_null() {
            out["hostType"] = one_of(key, &v["hostType"], &["file", "directory"])?;
        }
        if v["external"] == true && kind != "volume" {
            return Err(wrong(key, "Only volumes can be made outside Serve."));
        }
        match kind.as_str() {
            "volume" if !pattern!(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$").is_match(&source) => Err(wrong(key, "Volume names use letters, numbers, dots and dashes.")),
            "bind" if !source.starts_with('/') || source.contains(':') => Err(wrong(key, "Host paths must be absolute.")),
            "file" if !pattern!(r"^[A-Za-z0-9_][A-Za-z0-9_.-]*$").is_match(&source) => Err(wrong(key, "File names use letters, numbers, dots and dashes.")),
            _ => Ok(out),
        }
    })?;
    for v in done.as_array().into_iter().flatten() {
        let place = given_text(&v["mountPath"]);
        let plain = place.trim_end_matches('/').to_owned();
        if plain.is_empty() {
            return Err(wrong(key, "Mount a path inside the container, like /data, not / itself."));
        }
        if !seen.insert(plain.clone()) {
            return Err(wrong(key, format_args!("{plain} is mounted twice. Each container path can have one mount.")));
        }
    }
    Ok(done)
}

fn port_number(key: &str, v: &Value) -> Checked {
    int(key, v, 1, 65_535)
}

fn published(key: &str, v: &Value, stack: bool) -> Checked {
    let mut out = json!({ "host": port_number(key, &v["host"])?, "container": port_number(key, &v["container"])?, "protocol": one_of(key, &v["protocol"], &["tcp", "udp"])? });
    if stack {
        let service = given_text(&v["service"]);
        if service.is_empty() || service.len() > 100 {
            return Err(wrong(key, "Choose a service of the stack"));
        }
        out["service"] = json!(service);
    }
    if !v["bindAddress"].is_null() {
        out["bindAddress"] = one_of(key, &v["bindAddress"], &["0.0.0.0", "127.0.0.1"])?;
    }
    Ok(out)
}

pub const ADD: [&str; 11] = ["NET_ADMIN", "NET_RAW", "NET_BIND_SERVICE", "SYS_ADMIN", "SYS_PTRACE", "SYS_TIME", "SYS_NICE", "SYS_RESOURCE", "IPC_LOCK", "MKNOD", "AUDIT_WRITE"];
/// What Docker gives by itself, or all of it. Taking rights away is for everyone.
pub const DROP: [&str; 15] =
    ["ALL", "AUDIT_WRITE", "CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "KILL", "MKNOD", "NET_BIND_SERVICE", "NET_RAW", "SETFCAP", "SETGID", "SETPCAP", "SETUID", "SYS_CHROOT"];
const ULIMITS: [&str; 15] = ["core", "cpu", "data", "fsize", "locks", "memlock", "msgqueue", "nice", "nofile", "nproc", "rss", "rtprio", "rttime", "sigpending", "stack"];

fn ulimit(key: &str, v: &Value) -> Checked {
    let name = given_text(&v["name"]).trim();
    if !ULIMITS.contains(&name) {
        return Err(wrong(key, format_args!("{name} is not a limit Docker can set. Use one of {}.", ULIMITS.join(", "))));
    }
    // nofile ends at what the kernel allows.
    let most = if name == "nofile" { 1_048_576 } else { i64::from(i32::MAX) };
    let one = |v: &Value| v.as_i64().filter(|n| (-1..=most).contains(n)).ok_or_else(|| wrong(key, format_args!("{name}: use a whole number up to {most}, or -1 for unlimited.")));
    let (soft, hard) = (one(&v["soft"])?, one(&v["hard"])?);
    if name == "nofile" && (soft == -1 || hard == -1) {
        return Err(wrong(key, "nofile cannot be unlimited."));
    }
    let rank = |n: i64| if n == -1 { i64::MAX } else { n };
    if rank(soft) > rank(hard) {
        return Err(wrong(key, format_args!("{name}: the soft limit cannot be above the hard limit.")));
    }
    Ok(json!({ "name": name, "soft": soft, "hard": hard }))
}

/// Kernel parameters. Only those of the container's own namespaces: others would change the whole server.
fn sysctls(key: &str, v: &Value) -> Checked {
    const IPC: [&str; 8] = ["kernel.msgmax", "kernel.msgmnb", "kernel.msgmni", "kernel.sem", "kernel.shmall", "kernel.shmmax", "kernel.shmmni", "kernel.shm_rmid_forced"];
    let all = v.as_object().ok_or_else(|| wrong(key, "Use names with values"))?;
    if all.len() > 50 {
        return Err(wrong(key, "Set at most 50 kernel parameters."));
    }
    for (name, value) in all {
        if !pattern!(r"^[a-z0-9_]+(\.[a-z0-9_-]+)+$").is_match(name) {
            return Err(wrong(key, format_args!("{name} is not a valid kernel parameter name.")));
        }
        if !name.starts_with("net.") && !name.starts_with("fs.mqueue.") && !IPC.contains(&name.as_str()) {
            return Err(wrong(
                key,
                format_args!("{name} applies to the whole server, not only this container. Allowed: net.*, kernel.shm*, kernel.msg*, kernel.sem and fs.mqueue.*."),
            ));
        }
        if !pattern!(r"^[A-Za-z0-9_ .:/,-]{1,256}$").is_match(given_text(value)) {
            return Err(wrong(key, format_args!("{name}: the value can use letters, numbers, spaces and . : / , - only.")));
        }
    }
    Ok(v.clone())
}

fn dns_option(key: &str, v: &Value) -> Checked {
    let option = given_text(v).trim();
    let (name, value) = option.split_once(':').map_or((option, None), |(n, v)| (n, Some(v)));
    match name {
        "ndots" | "timeout" | "attempts" if !value.is_some_and(|v| pattern!("^[0-9]{1,2}$").is_match(v)) => Err(wrong(key, format_args!("{name} needs a number, like {name}:2."))),
        "ndots" | "timeout" | "attempts" => Ok(json!(option)),
        "rotate" | "edns0" | "single-request" | "single-request-reopen" | "no-tld-query" | "use-vc" | "no-reload" | "trust-ad" | "inet6" | "debug" => {
            if value.is_none() {
                Ok(json!(option))
            } else {
                Err(wrong(key, format_args!("{name} takes no value.")))
            }
        }
        _ => Err(wrong(key, format_args!("{option} is not a resolver option. Use options like ndots:2, timeout:1 or rotate."))),
    }
}

fn device(key: &str, v: &Value) -> Checked {
    let host = given_text(&v["host"]).trim();
    if !pattern!("^/dev/[A-Za-z0-9_./:-]+$").is_match(host) || host.split('/').any(|p| p == "..") {
        return Err(wrong(key, "Use a device path under /dev, like /dev/ttyUSB0"));
    }
    let mut out = json!({ "host": host });
    if !v["container"].is_null() {
        out["container"] = like(key, &v["container"], 500, pattern!("^/[A-Za-z0-9_./:-]+$"), "Use an absolute path in the container")?;
    }
    if !v["permissions"].is_null() {
        out["permissions"] = one_of(key, &v["permissions"], &["rwm", "r", "rw"])?;
    }
    Ok(out)
}

fn labels(key: &str, v: &Value, names: usize) -> Checked {
    list(key, v, 100, |v| {
        let name = given_text(&v["key"]).trim();
        if name.encode_utf16().count() > names {
            return Err(wrong(key, format_args!("Use names of at most {names} characters")));
        }
        Ok(json!({ "key": name, "value": text(key, &v["value"], 4000)? }))
    })
}

/// One setting of how a service runs. None: there is no such setting.
fn runtime_setting(key: &str, v: &Value) -> Result<Option<Value>> {
    const EMPTY_TOO: [&str; 26] = [
        "port",
        "command",
        "healthcheckPath",
        "healthcheckTimeout",
        "crashLimit",
        "cpuLimit",
        "memoryLimit",
        "preDeployCommand",
        "postDeployCommand",
        "drainSeconds",
        "restartSchedule",
        "healthcheckPort",
        "healthcheckInterval",
        "healthcheckStartPeriod",
        "healthcheckStatus",
        "healthcheckSuccesses",
        "workingDir",
        "user",
        "stopTimeout",
        "stopSignal",
        "shmSize",
        "logMaxSizeMb",
        "logMaxFiles",
        "memoryReservation",
        "cpuset",
        "cpuWeight",
    ];
    const EMPTY_TOO_2: [&str; 5] = ["swapLimit", "swappiness", "entrypoint", "gpus", "platform"];
    if v.is_null() && (EMPTY_TOO.contains(&key) || EMPTY_TOO_2.contains(&key)) {
        return Ok(Some(Value::Null));
    }
    const MEGABYTES: i64 = 1024 * 1024;
    Ok(Some(match key {
        "port" | "healthcheckPort" => port_number(key, v)?,
        "replicas" => int(key, v, 1, i64::from(i32::MAX))?,
        "command" => text(key, v, usize::MAX)?,
        "healthcheckPath" => like(key, v, 300, pattern!(r"^/?[A-Za-z0-9._~%/?=&+,:@!*()-]*$"), "Use a path like /health")?,
        "healthcheckTimeout" => int(key, v, 10, 1800)?,
        "restartPolicy" => one_of(key, v, &["always", "unless-stopped", "on-failure", "no"])?,
        "crashLimit" => int(key, v, 1, 1000)?,
        "cpuLimit" => {
            let n = v.as_f64().filter(|n| (0.05..=256.0).contains(n));
            n.map(|_| v.clone()).ok_or_else(|| wrong(key, "Use a number from 0.05 to 256"))?
        }
        "memoryLimit" | "memoryReservation" => int(key, v, 16, MEGABYTES)?,
        "volumes" => volumes(key, v)?,
        "ports" => list(key, v, 1000, |v| published(key, v, false))?,
        "preDeployCommand" | "postDeployCommand" => text(key, v, 4000)?,
        "backupBeforeDeploy" => list(key, v, 1000, |v| text(key, v, 64))?,
        "deployStrategy" => one_of(key, v, &["rolling", "recreate"])?,
        "drainSeconds" => int(key, v, 0, 600)?,
        "restartSchedule" => text(key, v, 100)?,
        "healthcheckInterval" => int(key, v, 1, 300)?,
        "healthcheckStartPeriod" => int(key, v, 0, 1800)?,
        "healthcheckStatus" => {
            let good = pattern!(r"^\s*[0-9]{3}(\s*-\s*[0-9]{3})?(\s*,\s*[0-9]{3}(\s*-\s*[0-9]{3})?)*\s*$").is_match(given_text(v));
            if good { v.clone() } else { return Err(wrong(key, "Use a status or range like 200-399")) }
        }
        "healthcheckSuccesses" => int(key, v, 1, 20)?,
        "workingDir" => {
            let path = text(key, v, 500)?;
            if given_text(&path).starts_with('/') { path } else { return Err(wrong(key, "Use an absolute path")) }
        }
        "user" => {
            let good = pattern!("^[A-Za-z0-9_.-]+(:[A-Za-z0-9_.-]+)?$").is_match(given_text(v));
            if good { v.clone() } else { return Err(wrong(key, "Use a user like node or 1000:1000")) }
        }
        "stopTimeout" => int(key, v, 0, 3600)?,
        "stopSignal" => one_of(key, v, &["SIGTERM", "SIGINT", "SIGQUIT", "SIGHUP", "SIGUSR1", "SIGUSR2"])?,
        "init" | "noNewPrivileges" | "privileged" => flag(key, v)?,
        "shmSize" => int(key, v, 1, 65_536)?,
        "extraHosts" => list(key, v, 50, |v| like(key, v, 500, pattern!(r"(?i)^[a-z0-9.-]+:([0-9a-f.:]+|host-gateway)$"), "Use hostname:ip lines"))?,
        "labels" => labels(key, v, 200)?,
        "logMaxSizeMb" => int(key, v, 1, 1024)?,
        "logMaxFiles" => int(key, v, 1, 50)?,
        "cpuset" => like(key, v, 100, pattern!("^[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*$"), "Use CPU cores like 0-3 or 0,2")?,
        "cpuWeight" => int(key, v, 2, 262_144)?,
        "swapLimit" => int(key, v, 0, MEGABYTES)?,
        "swappiness" => int(key, v, 0, 100)?,
        "capDrop" => list(key, v, 20, |v| one_of(key, v, &DROP))?,
        "capAdd" => list(key, v, 20, |v| one_of(key, v, &ADD))?,
        "securityOpt" => list(key, v, 10, |v| like(key, v, 300, &SECURITY_OPTION, "Use options like apparmor=profile or seccomp=unconfined"))?,
        "entrypoint" => list(key, v, 100, |v| text(key, v, 4000))?,
        "gpus" if v == "all" => v.clone(),
        "gpus" => int(key, v, 1, 16)?,
        "devices" => list(key, v, 20, |v| device(key, v))?,
        "ulimits" => {
            let all = list(key, v, 15, |v| ulimit(key, v))?;
            let names: HashSet<&str> = all.as_array().into_iter().flatten().map(|u| given_text(&u["name"])).collect();
            if names.len() == all.as_array().map_or(0, Vec::len) { all } else { return Err(wrong(key, "Set each limit once.")) }
        }
        "sysctls" => sysctls(key, v)?,
        "dns" => list(key, v, 3, |v| {
            let ip = given_text(v).trim();
            if ip.parse::<IpAddr>().is_ok() { Ok(json!(ip)) } else { Err(wrong(key, "DNS servers are IP addresses, like 1.1.1.1.")) }
        })?,
        "dnsSearch" => list(key, v, 6, |v| {
            like(key, v, 253, pattern!(r"(?i)^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$"), "Use domains like example.internal")
        })?,
        "dnsOptions" => list(key, v, 10, |v| dns_option(key, v))?,
        "platform" => one_of(key, v, &["linux/amd64", "linux/arm64", "linux/arm/v7"])?,
        "pullPolicy" => one_of(key, v, &["always", "missing"])?,
        _ => return Ok(None),
    }))
}

/// The settings of an object that are known, each checked.
fn all(v: &Value, one: impl Fn(&str, &Value) -> Result<Option<Value>>) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    for (key, value) in v.as_object().ok_or_else(|| told("Invalid input"))? {
        if let Some(value) = one(key, value)? {
            out.insert(key.clone(), value);
        }
    }
    Ok(out)
}

pub fn runtime(v: &Value) -> Result<Map<String, Value>> {
    all(v, runtime_setting)
}

/// How an app is built.
pub fn build(v: &Value) -> Result<Map<String, Value>> {
    all(v, |key, v| {
        Ok(Some(match key {
            "builder" => one_of(key, v, &["auto", "dockerfile", "nixpacks", "railpack", "buildpacks", "static"])?,
            "rootDir" | "dockerfile" => text(key, v, 4000)?,
            "installCommand" | "buildCommand" | "startCommand" | "publishDir" | "target" | "buildpacksBuilder" | "buildTimeoutMinutes" if v.is_null() => Value::Null,
            "installCommand" | "buildCommand" | "startCommand" | "publishDir" | "target" => text(key, v, 100_000)?,
            "buildpacksBuilder" => like(key, v, 300, pattern!("(?i)^[a-z0-9][a-z0-9._/:@-]*$"), "Enter an image name like heroku/builder:24.")?,
            "buildArgs" => labels(key, v, 200)?,
            "noCache" | "submodules" => flag(key, v)?,
            "buildTimeoutMinutes" => int(key, v, 1, 240)?,
            "watchPaths" => list(key, v, 50, |v| {
                let path = given_text(v).trim();
                if path.is_empty() || path.len() > 300 { Err(wrong(key, "Use paths of 1 to 300 characters")) } else { Ok(json!(path)) }
            })?,
            _ => return Ok(None),
        }))
    })
}

/// The settings of a database that the form changes.
pub fn database(v: &Value) -> Result<Map<String, Value>> {
    all(v, |key, v| {
        let empty = ["publicPort", "publicAllow", "backupSchedule", "backupDatabases", "backupRetentionS3", "backupTimeoutMinutes", "backupPassphrase", "s3DestinationId"];
        if v.is_null() && empty.contains(&key) {
            return Ok(Some(Value::Null));
        }
        Ok(Some(match key {
            "version" | "backupSchedule" | "s3DestinationId" => text(key, v, 200)?,
            "publicPort" if v == "auto" => v.clone(),
            "publicPort" => int(key, v, 1024, 65_535)?,
            "publicBind" => one_of(key, v, &["0.0.0.0", "127.0.0.1"])?,
            "publicAllow" => list(key, v, 200, |v| text(key, v, 100))?,
            "backupDatabases" => {
                let names = list(key, v, 10_000, |v| text(key, v, 128))?;
                let good = names.as_array().is_some_and(|n| !n.is_empty() && !n.iter().any(|n| n == ""));
                if good { names } else { return Err(wrong(key, "Choose at least one database")) }
            }
            "backupRetention" => int(key, v, 1, 365)?,
            "backupRetentionS3" => int(key, v, 1, 3650)?,
            "backupTimeoutMinutes" => int(key, v, 1, 10_080)?,
            "backupLocal" | "backupLowPriority" | "backupVerify" | "backupUsers" => flag(key, v)?,
            "backupPassphrase" => {
                if given_text(v).encode_utf16().count() < 8 {
                    return Err(wrong(key, "Use at least 8 characters for the passphrase"));
                }
                text(key, v, 200)?
            }
            "backupCopyDestinationIds" => list(key, v, 100, |v| text(key, v, 64))?,
            _ => return Ok(None),
        }))
    })
}

/// Ports Serve publishes for services of a stack.
pub fn stack_ports(v: &Value) -> Checked {
    list("ports", v, 20, |v| published("ports", v, true))
}

/* Names and sources */

/// A name for people and references: letters, numbers and dashes. Other text, like the title of a template, is
/// turned into that.
pub fn name(v: &str) -> Result<String> {
    if v.trim().is_empty() {
        return Err(told("name: Enter a name"));
    }
    let dashed = pattern!(r"\s+").replace_all(v.trim(), "-");
    let plain: String = dashed.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let single = pattern!("-+").replace_all(&plain, "-");
    let short: String = single.trim_matches('-').chars().take(60).collect();
    let short = short.trim_end_matches('-');
    Ok(if short.is_empty() { "service".into() } else { short.into() })
}

/// The image a Dockerfile's last stage starts from.
pub fn dockerfile_base(content: &str) -> Option<&str> {
    let last = content.lines().map(str::trim).rfind(|l| l.get(..5).is_some_and(|w| w[..4].eq_ignore_ascii_case("from") && w[4..].starts_with(char::is_whitespace)))?;
    last.split_whitespace().skip(1).find(|p| !p.starts_with("--"))
}

pub fn dockerfile(content: &str) -> Result<()> {
    if content.trim().is_empty() {
        return Err(told("source: Paste a Dockerfile."));
    }
    if content.len() > 64 * 1024 {
        return Err(told("source: The Dockerfile is limited to 64 KB."));
    }
    if dockerfile_base(content).is_none() { Err(told("source: A Dockerfile starts from an image: add a FROM line.")) } else { Ok(()) }
}

/// A repository's address as git gets it.
pub fn repository(v: &str) -> Result<String> {
    let v = v.trim();
    if v.len() < 3 {
        return Err(told("repository: Enter a repository URL"));
    }
    let url = clone::address(v);
    clone::problem(&url).map_or(Ok(url), |why| Err(wrong("repository", why)))
}

/// How a new service runs until someone says otherwise.
pub fn default_runtime(port: Option<i64>) -> Value {
    json!({
        "port": port, "replicas": 1, "command": null, "healthcheckPath": null, "restartPolicy": "unless-stopped", "cpuLimit": null, "memoryLimit": null, "volumes": [], "ports": [],
    })
}

pub fn default_build() -> Value {
    json!({
        "builder": "auto", "rootDir": "/", "dockerfile": "Dockerfile", "installCommand": null, "buildCommand": null, "startCommand": null, "publishDir": null, "target": null,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let n = |v: &str| name(v).unwrap();
        assert_eq!((n(" Uptime  Kuma! ").as_str(), n("é").as_str(), n("--a--b--").as_str()), ("Uptime-Kuma", "service", "a-b"));
        assert!(name("  ").is_err());
    }

    #[test]
    fn dockerfiles() {
        assert_eq!(dockerfile_base("FROM a AS x\nRUN y\nfrom --platform=linux/amd64 node:22 AS app\n"), Some("node:22"));
        assert!(dockerfile("RUN x").is_err() && dockerfile("FROM a").is_ok());
    }

    #[test]
    fn settings() {
        let good = json!({
            "port": null, "replicas": 2, "cpuLimit": 0.5, "extraHosts": [" db:10.0.0.1 "], "ulimits": [{ "name": "nofile", "soft": 1, "hard": 2 }], "gpus": "all",
            "sysctls": { "net.core.somaxconn": "1024" }, "volumes": [{ "source": "data", "mountPath": "/data", "kind": "volume", "other": 1 }], "unknown": 1,
        });
        let done = runtime(&good).unwrap();
        assert_eq!(
            (&done["extraHosts"][0], &done["volumes"][0], done.contains_key("unknown")),
            (&json!("db:10.0.0.1"), &json!({ "source": "data", "mountPath": "/data", "kind": "volume" }), false)
        );
        for bad in [
            json!({ "replicas": 0 }),
            json!({ "port": 1.5 }),
            json!({ "sysctls": { "kernel.panic": "1" } }),
            json!({ "sysctls": { "net.x.y": "a\nb" } }),
            json!({ "devices": [{ "host": "/dev/../etc" }] }),
            json!({ "volumes": [{ "source": "a", "mountPath": "/", "kind": "volume" }] }),
            json!({ "volumes": [{ "source": "a", "mountPath": "/x", "kind": "volume" }, { "source": "b", "mountPath": "/x/", "kind": "volume" }] }),
            json!({ "volumes": [{ "source": "../a", "mountPath": "/x", "kind": "file" }] }),
            json!({ "volumes": [{ "source": "/a:/b", "mountPath": "/x", "kind": "bind" }] }),
            json!({ "ulimits": [{ "name": "nofile", "soft": -1, "hard": -1 }] }),
            json!({ "ulimits": [{ "name": "core", "soft": -1, "hard": 5 }] }),
            json!({ "capAdd": ["ALL"] }),
            json!({ "securityOpt": ["no-new-privileges"] }),
            json!({ "user": "a b" }),
            json!({ "dnsOptions": ["ndots"] }),
            json!({ "restartPolicy": null }),
        ] {
            assert!(runtime(&bad).is_err(), "{bad}");
        }
    }
}
