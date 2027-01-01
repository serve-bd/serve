//! How a container made outside Serve becomes a service. All that makes it run as it does is kept: image, variables,
//! command, mounts, ports, networks and the names it answers to.

use std::{collections::BTreeSet, sync::LazyLock};

use indexmap::IndexMap;
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    actions::services::rules::{DROP, SECURITY_OPTION},
    databases::engines::{ENGINES, engine},
};

#[derive(Debug, Clone, Serialize)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Variable {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub container: Container,
    /// Its tag while that still leads to what the container runs, else its id.
    pub image: String,
    pub image_label: String,
    /// Set for this container, so not the image's own.
    pub env: Vec<Variable>,
    /// Entrypoint and command, when they differ from the image's.
    pub entrypoint: Option<Vec<String>>,
    pub working_dir: Option<String>,
    pub user: Option<String>,
    pub init: bool,
    pub port: Option<i64>,
    /// TCP ports the image declares.
    pub exposed: Vec<i64>,
    pub volumes: Vec<Value>,
    pub ports: Vec<Value>,
    pub restart_policy: String,
    pub networks: Vec<Value>,
    /// The private name it answers to in its project.
    pub hostname: Option<String>,
    pub memory_limit: Option<i64>,
    pub cpu_limit: Value,
    pub shm_size: Option<i64>,
    pub privileged: bool,
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    pub no_new_privileges: bool,
    pub security_opt: Vec<String>,
    pub cpuset: Option<String>,
    pub cpu_weight: Option<i64>,
    pub swap_limit: Option<i64>,
    pub extra_hosts: Vec<String>,
    /// What Serve does not carry over, for the person to check.
    pub notes: Vec<String>,
    /// Why it cannot be moved at all.
    pub blockers: Vec<String>,
    /// Where its image came from, as far as the image says.
    pub git: Value,
    /// Set when it can become one of Serve's databases.
    pub database: Option<Database>,
    /// Why it only moves as a container, when it looks like a database.
    pub database_problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Database {
    pub engine: String,
    pub version: String,
    pub username: String,
    pub password: String,
    pub database: String,
    /// The volume or folder with the data, and where it is mounted.
    pub data_volume: String,
    pub data_mount_path: String,
    pub pgdata: Option<String>,
    pub extra_args: Option<String>,
    pub public_port: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_bind: Option<String>,
    /// The other mounts.
    pub volumes: Vec<Value>,
    /// Variables that one of Serve's databases does not keep.
    pub dropped_env: Vec<String>,
}

macro_rules! pattern {
    ($text:literal) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("the pattern is valid"));
        &*PATTERN
    }};
}

fn text(v: &Value) -> Option<&str> {
    v.as_str().filter(|t| !t.is_empty())
}

fn owned(v: &Value) -> Option<String> {
    text(v).map(str::to_owned)
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect()
}

fn entries(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}

fn env_of(v: &Value) -> IndexMap<String, String> {
    texts(v).iter().filter_map(|e| e.split_once('=').filter(|(k, _)| !k.is_empty())).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
}

fn is_short_id(v: &str) -> bool {
    (12..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn megabytes(v: &Value) -> Option<i64> {
    v.as_f64().filter(|b| *b != 0.0).map(|b| (b / 1_048_576.0).round() as i64)
}

fn argv(config: &Value) -> Vec<String> {
    texts(&config["Entrypoint"]).into_iter().chain(texts(&config["Cmd"])).collect()
}

pub fn is_hostname(name: &str) -> bool {
    pattern!(r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$").is_match(name)
}

/// `info` and `image`: what Docker says of them; null for an image that is gone.
pub fn plan(info: &Value, image: &Value) -> Plan {
    let name = info["Name"].as_str().unwrap_or_default().trim_start_matches('/').to_owned();
    let id = info["Id"].as_str().unwrap_or_default().to_owned();
    let image_id = info["Image"].as_str().unwrap_or_default();
    let (config, host, of_image) = (&info["Config"], &info["HostConfig"], &image["Config"]);
    let short: String = image_id.chars().skip(7).take(12).collect();
    let (mut notes, mut blockers) = (Vec::new(), Vec::new());

    let tag = text(&config["Image"]).filter(|t| !is_short_id(t.strip_prefix("sha256:").unwrap_or(t)));
    // A tag that was built again since names other code: then it is the container's own image.
    let is_current = tag.is_some() && image["Id"] == *image_id;
    if let Some(tag) = tag.filter(|_| !is_current) {
        notes.push(format!("The tag {tag} now points at another image. Serve runs the exact image the container runs ({short})."));
    }

    let base = env_of(&of_image["Env"]);
    let own = env_of(&config["Env"]);
    let env = own.iter().filter(|(k, v)| base.get(*k) != Some(v)).map(|(k, v)| Variable { key: k.clone(), value: v.clone() }).collect();
    let (command, of_image_command) = (argv(config), argv(of_image));

    let mode = host["NetworkMode"].as_str().unwrap_or_default();
    if mode == "host" || mode.starts_with("container:") {
        let what = if mode == "host" { "the server's own network" } else { "another container's network" };
        blockers.push(format!("It uses {what}. Serve gives each service its own place on its project network."));
    }

    let mut volumes = Vec::new();
    for m in info["Mounts"].as_array().into_iter().flatten() {
        let mut v = match (m["Type"].as_str(), text(&m["Name"])) {
            (Some("volume"), Some(name)) => json!({ "kind": "volume", "source": name, "mountPath": m["Destination"], "external": true }),
            (Some("bind"), _) => json!({ "kind": "bind", "source": m["Source"], "mountPath": m["Destination"] }),
            (kind, _) => {
                notes.push(format!("{} mount at {} is left out.", kind.unwrap_or_default(), m["Destination"].as_str().unwrap_or_default()));
                continue;
            }
        };
        if m["RW"] == false {
            v["readOnly"] = true.into();
        }
        volumes.push(v);
    }
    notes.extend(entries(&host["Tmpfs"]).map(|(t, _)| format!("tmpfs at {t} is left out.")));

    let ports = ports_of(&host["PortBindings"], &mut notes);
    let mut exposed: Vec<i64> = entries(&config["ExposedPorts"]).filter_map(|(k, _)| k.strip_suffix("/tcp")?.parse().ok()).collect();
    exposed.sort_unstable();

    let mut networks = Vec::new();
    for (net, at) in entries(&info["NetworkSettings"]["Networks"]).filter(|(n, _)| !matches!(n.as_str(), "bridge" | "host" | "none")) {
        let mut aliases: Vec<String> = Vec::new();
        for a in texts(&at["Aliases"]).into_iter().chain(texts(&at["DNSNames"])).chain([name.clone()]) {
            if !a.is_empty() && !is_short_id(&a) && !aliases.contains(&a) {
                aliases.push(a);
            }
        }
        networks.push(json!({ "name": net, "aliases": aliases }));
    }
    if networks.is_empty() && mode != "host" {
        notes.push("It is on Docker's default network only: containers there reached it by IP address, which changes.".into());
    }
    let hostname = Some(name.to_lowercase()).filter(|n| is_hostname(n));
    if hostname.is_none() {
        notes.push(format!("{name} is not a valid private name; the service answers to its own name only."));
    }

    if config["Healthcheck"]["Test"].as_array().is_some_and(|t| !t.is_empty()) && config["Healthcheck"] != of_image["Healthcheck"] {
        notes.push("Its own health check is left out; the image's health check, if any, still runs.".into());
    }
    if host["Devices"].as_array().is_some_and(|d| !d.is_empty()) {
        notes.push("Host devices are left out.".into());
    }
    if entries(&host["Sysctls"]).next().is_some() {
        notes.push("Kernel settings (sysctls) are left out.".into());
    }
    // One that ran with fewer rights goes on with fewer.
    let (mut security_opt, mut cap_drop, mut no_new_privileges) = (Vec::new(), Vec::new(), false);
    for o in texts(&host["SecurityOpt"]) {
        if pattern!(r"^no-new-privileges([:=]true)?$").is_match(&o) {
            no_new_privileges = true;
        } else if SECURITY_OPTION.is_match(&o) {
            security_opt.push(o);
        } else {
            notes.push(format!("Security option {o} is left out."));
        }
    }
    for c in texts(&host["CapDrop"]) {
        let known = c.strip_prefix("CAP_").unwrap_or(&c).to_uppercase();
        if DROP.contains(&known.as_str()) {
            cap_drop.push(known);
        } else {
            notes.push(format!("Dropped capability {c} is left out."));
        }
    }
    let (memory, swap) = (host["Memory"].as_i64().unwrap_or(0), host["MemorySwap"].as_i64().unwrap_or(0));
    if entries(&config["Labels"]).any(|(l, _)| pattern!("(?i)traefik|caddy").is_match(l)) {
        notes.push("Proxy labels are left out: add its domains in Serve after the move.".into());
    }
    let differs = |key: &str| owned(&config[key]).filter(|v| v != of_image[key].as_str().unwrap_or_default());

    let mut out = Plan {
        container: Container { id, name, running: info["State"]["Running"] == true },
        image: tag.filter(|_| is_current).unwrap_or(image_id).to_owned(),
        image_label: tag.map_or(short, str::to_owned),
        env,
        // As the entrypoint the whole command runs as it is, with the image's own command off.
        entrypoint: Some(command.clone()).filter(|c| !c.is_empty() && (image.is_null() || *c != of_image_command)),
        working_dir: differs("WorkingDir"),
        user: differs("User"),
        init: host["Init"] == true,
        port: exposed.first().copied(),
        exposed,
        volumes,
        ports,
        restart_policy: match host["RestartPolicy"]["Name"].as_str() {
            Some(known @ ("always" | "unless-stopped" | "on-failure")) => known,
            None | Some("no" | "") => "no",
            Some(_) => "unless-stopped",
        }
        .into(),
        networks,
        hostname,
        memory_limit: megabytes(&host["Memory"]).map(|m| m.max(16)),
        cpu_limit: host["NanoCpus"].as_f64().filter(|n| *n != 0.0).map_or(Value::Null, |n| crate::dashboard::number(n / 1e9)),
        shm_size: megabytes(&host["ShmSize"]).filter(|_| host["ShmSize"] != 64 * 1024 * 1024),
        privileged: host["Privileged"] == true,
        cap_add: texts(&host["CapAdd"]),
        cap_drop,
        no_new_privileges,
        security_opt,
        cpuset: owned(&host["CpusetCpus"]),
        cpu_weight: host["CpuShares"].as_i64().filter(|n| *n != 0 && *n != 1024),
        swap_limit: (memory != 0 && swap >= memory).then(|| ((swap - memory) as f64 / 1_048_576.0).round() as i64),
        extra_hosts: texts(&host["ExtraHosts"]).into_iter().filter(|h| !h.starts_with("host.docker.internal:")).collect(),
        notes,
        blockers,
        git: origin(image, tag),
        database: None,
        database_problems: Vec::new(),
    };
    let named = tag.or(config["Image"].as_str()).unwrap_or_default();
    if let Some(e) = ENGINES.iter().find(|e| Regex::new(&format!("(?i){}", e.image_pattern)).is_ok_and(|p| p.is_match(named))) {
        match database(&out, &e.engine, &own, &of_image_command) {
            Ok(d) => out.database = Some(d),
            Err(problems) => out.database_problems = problems,
        }
    }
    out
}

fn ports_of(bindings: &Value, notes: &mut Vec<String>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for (key, binds) in entries(bindings) {
        let (port, protocol) = key.split_once('/').unwrap_or((key, "tcp"));
        for b in binds.as_array().into_iter().flatten() {
            let Some(host) = b["HostPort"].as_str().and_then(|p| p.parse::<i64>().ok()).filter(|p| *p != 0) else {
                notes.push(format!("Port {key} is published on a random host port; Serve leaves it out."));
                continue;
            };
            let ip = b["HostIp"].as_str().unwrap_or_default();
            if !matches!(ip, "127.0.0.1" | "" | "0.0.0.0" | "::") {
                notes.push(format!("Port {host} was published on {ip} only; Serve publishes it on every interface."));
            }
            if out.iter().any(|x| x["host"] == host && x["protocol"] == protocol) {
                continue;
            }
            let mut p = json!({ "host": host, "container": port.parse::<i64>().unwrap_or_default(), "protocol": if protocol == "udp" { "udp" } else { "tcp" } });
            if ip == "127.0.0.1" {
                p["bindAddress"] = ip.into();
            }
            out.push(p);
        }
    }
    out
}

fn quoted(args: &[String]) -> Option<String> {
    let one = |a: &String| if pattern!(r"^[\w./:=,@%+-]+$").is_match(a) { a.clone() } else { format!("'{}'", a.replace('\'', r#"'"'"'"#)) };
    Some(args.iter().map(one).collect::<Vec<_>>().join(" ")).filter(|a| !a.is_empty())
}

/// What comes before a word, when the word is there.
fn before<'a>(all: &'a [String], word: &str) -> Option<&'a [String]> {
    all.iter().position(|a| a == word).map(|i| &all[..i])
}

/// The same data and login as one of Serve's databases, or why not.
fn database(plan: &Plan, kind: &str, env: &IndexMap<String, String>, of_image: &[String]) -> Result<Database, Vec<String>> {
    let about = engine(kind).expect("it was found in the list");
    let is_key_value = matches!(kind, "redis" | "valkey");
    let server = match kind {
        "postgres" => "postgres",
        "mysql" => "mysqld",
        "mariadb" => "mariadbd",
        "mongodb" => "mongod",
        "redis" => "redis-server",
        "valkey" => "valkey-server",
        _ => return Err(vec![format!("Serve keeps the start command and password of {} as they are.", about.label)]),
    };
    let mut problems: Vec<String> = Vec::new();
    if !plan.container.running {
        problems.push("It is stopped: Serve signs in to a running database to check its password.".into());
    }
    let get = |keys: &[&str]| keys.iter().find_map(|k| env.get(*k).filter(|v| !v.is_empty())).cloned();
    let file = env.keys().find(|k| k.ends_with("_PASSWORD_FILE"));
    if let Some(file) = file {
        problems.push(format!("Its password is read from a file ({file})."));
    }
    let own_command = |command: &[String]| format!("It starts with its own command ({}).", command.join(" ").chars().take(80).collect::<String>());
    // Before its server the image's own command has these.
    let first = before(of_image, server).unwrap_or_default();

    let (username, name);
    let (mut password, mut pgdata, mut extra_args) = (String::new(), None, None);
    match kind {
        // Serve starts it as "<server> --requirepass <password> --appendonly yes" with extra flags: one that started
        // so keeps its data and its clients. A file with settings, no password (Serve would add one) or no
        // append-only file (Serve would turn it on) keep it a container.
        "redis" | "valkey" => {
            let command: &[String] = plan.entrypoint.as_deref().unwrap_or(of_image);
            let flags = match before(command, server) {
                Some(b) if b == first => &command[b.len() + 1..],
                _ => {
                    problems.push(own_command(command));
                    &[]
                }
            };
            if let Some(f) = flags.first().filter(|f| !f.starts_with("--")) {
                problems.push(format!("It reads its settings from a file ({f})."));
            }
            let (mut rest, mut appends, mut i) = (Vec::new(), false, 0);
            while i < flags.len() {
                let (flag, inline) = flags[i].split_once('=').map_or((flags[i].as_str(), None), |(f, v)| (f, Some(v)));
                let value = inline.or(flags.get(i + 1).map(String::as_str)).unwrap_or_default();
                match flag {
                    "--requirepass" => password = value.into(),
                    "--appendonly" => appends = value == "yes",
                    _ => {
                        rest.push(flags[i].clone());
                        i += 1;
                        continue;
                    }
                }
                i += if inline.is_some() { 1 } else { 2 };
            }
            if password.is_empty() {
                problems.push("It has no password (--requirepass). Serve would add one, and its clients would stop working.".into());
            }
            if !appends {
                problems.push("Its append-only file is off (--appendonly yes). Serve turns it on, which could start it empty.".into());
            }
            (username, name, extra_args) = ("default".into(), "0".into(), quoted(&rest));
        }
        "postgres" => {
            username = get(&["POSTGRES_USER"]).unwrap_or_else(|| "postgres".into());
            password = get(&["POSTGRES_PASSWORD"]).unwrap_or_default();
            name = get(&["POSTGRES_DB"]).unwrap_or_else(|| username.clone());
            pgdata = Some(get(&["PGDATA"]).unwrap_or_else(|| "/var/lib/postgresql/data".into()));
        }
        "mongodb" => {
            username = get(&["MONGO_INITDB_ROOT_USERNAME"]).unwrap_or_default();
            password = get(&["MONGO_INITDB_ROOT_PASSWORD"]).unwrap_or_default();
            name = get(&["MONGO_INITDB_DATABASE"]).unwrap_or_else(|| "admin".into());
            if username.is_empty() {
                problems.push("It has no root user (MONGO_INITDB_ROOT_USERNAME).".into());
            }
        }
        _ => {
            // Serve signs in as root for backups and the page with the data.
            password = get(&["MARIADB_ROOT_PASSWORD", "MYSQL_ROOT_PASSWORD"]).unwrap_or_default();
            let same = get(&["MARIADB_PASSWORD", "MYSQL_PASSWORD"]).is_some_and(|p| p == password);
            username = get(&["MARIADB_USER", "MYSQL_USER"]).filter(|_| same).unwrap_or_else(|| "root".into());
            name = get(&["MARIADB_DATABASE", "MYSQL_DATABASE"]).unwrap_or_default();
            if name.is_empty() {
                problems.push("No database name is set (MYSQL_DATABASE).".into());
            }
        }
    }
    if password.is_empty() && file.is_none() && !is_key_value {
        problems.push("No password is set in its variables.".into());
    }

    // The mount that holds the data folder, and the deepest of them.
    let folder = pgdata.as_deref().unwrap_or(&about.data_path);
    let path = |v: &Value| v["mountPath"].as_str().unwrap_or_default().to_owned();
    let holds = |v: &&Value| {
        let mount = path(v);
        folder == mount || folder.strip_prefix(mount.trim_end_matches('/')).is_some_and(|rest| rest.starts_with('/'))
    };
    let mut data: Option<&Value> = None;
    for v in plan.volumes.iter().filter(holds) {
        if data.is_none_or(|d| path(d).len() < path(v).len()) {
            data = Some(v);
        }
    }
    if data.is_none() {
        problems.push(format!("No volume holds its data directory ({folder}); its data would not move."));
    }
    // The image's own server command with extra flags: the flags stay. Any other command does not.
    if let Some(command) = plan.entrypoint.as_deref().filter(|_| !is_key_value) {
        match before(command, server) {
            Some(b) if b == first => extra_args = quoted(&command[b.len() + 1..]),
            _ => problems.push(own_command(command)),
        }
    }
    let own: Vec<&Value> = plan.ports.iter().filter(|p| p["container"] == about.port && p["protocol"] == "tcp").collect();
    if plan.ports.len() > own.len() || own.len() > 1 {
        problems.push("It publishes ports other than its database port.".into());
    }
    let Some(data) = data.filter(|_| problems.is_empty()) else { return Err(problems) };
    const KNOWN: [&str; 17] = [
        "POSTGRES_USER",
        "POSTGRES_PASSWORD",
        "POSTGRES_DB",
        "PGDATA",
        "POSTGRES_INITDB_ARGS",
        "POSTGRES_HOST_AUTH_METHOD",
        "MYSQL_ROOT_PASSWORD",
        "MYSQL_USER",
        "MYSQL_PASSWORD",
        "MYSQL_DATABASE",
        "MARIADB_ROOT_PASSWORD",
        "MARIADB_USER",
        "MARIADB_PASSWORD",
        "MARIADB_DATABASE",
        "MONGO_INITDB_ROOT_USERNAME",
        "MONGO_INITDB_ROOT_PASSWORD",
        "MONGO_INITDB_DATABASE",
    ];
    Ok(Database {
        engine: kind.into(),
        version: plan.image_label.rsplit_once(':').map_or("latest", |(_, tag)| tag).into(),
        username,
        password,
        database: name,
        data_volume: data["source"].as_str().unwrap_or_default().into(),
        data_mount_path: path(data),
        pgdata,
        extra_args,
        public_port: own.first().and_then(|p| p["host"].as_i64()),
        public_bind: own.first().and_then(|p| owned(&p["bindAddress"])),
        volumes: plan.volumes.iter().filter(|v| !std::ptr::eq(*v, data)).cloned().collect(),
        dropped_env: plan.env.iter().map(|e| e.key.clone()).filter(|k| !KNOWN.contains(&k.as_str())).collect(),
    })
}

/// The repository, branch and commit an image was built from: the usual labels, else a commit used as its tag.
fn origin(image: &Value, tag: Option<&str>) -> Value {
    let label = |key: &str| owned(&image["Config"]["Labels"][key]);
    let commit = tag.and_then(|t| pattern!(":([a-f0-9]{7,40})$").captures(t)).map(|m| m[1].to_owned());
    json!({
        "repository": label("org.opencontainers.image.source").filter(|s| pattern!(r"^(https?://|[\w.-]+@[\w.-]+:)").is_match(s)),
        "branch": label("serve.branch"),
        "revision": label("org.opencontainers.image.revision").or(commit),
    })
}

/// TCP ports a container listens on, from /proc/net/tcp and tcp6. Those only for itself are left out: other
/// containers do not reach them, and Docker's own DNS is one.
pub fn listening(proc: &str) -> Vec<i64> {
    let mut out = BTreeSet::new();
    for line in proc.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(&"0A"), Some((addr, port))) = (f.get(3), f.get(1).and_then(|a| a.split_once(':'))) else { continue };
        let v4 = match addr.len() {
            8 => Some(addr),
            32 => addr.strip_prefix("0000000000000000FFFF0000"),
            _ => None,
        };
        if v4.is_some_and(|a| a.ends_with("7F")) || addr == "00000000000000000000000001000000" {
            continue;
        }
        out.extend(i64::from_str_radix(port, 16));
    }
    out.into_iter().collect()
}

/// The port the app serves on: one it listens on, and one its image declares before others.
pub fn port(exposed: Option<i64>, listening: &[i64], declared: &[i64]) -> Option<i64> {
    exposed.into_iter().chain(declared.iter().copied()).find(|p| listening.contains(p)).or(listening.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn the_same_plans_as_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/adopt.json")).unwrap();
        assert!(cases.len() > 25);
        for c in cases {
            assert_eq!(json!(plan(&c["info"], &c["image"])), c["plan"], "{}", c["info"]);
        }
    }

    #[test]
    fn ports() {
        let proc = "  sl  local_address rem_address   st\n   0: 00000000:1538 00000000:0000 0A x\n   1: 0100007F:1F90 00000000:0000 0A x\n   2: 0B00A8C0:1538 0C00A8C0:D2F0 01 x\n   3: 0000000000000000FFFF00000100007F:0050 0 0A\n   4: 00000000000000000000000000000000:0051 0 0A";
        assert_eq!(listening(proc), [81, 5432]);
        assert_eq!((port(Some(5432), &[5432, 9000], &[5432]), port(Some(5432), &[], &[5432]), port(Some(80), &[8080], &[80, 8080])), (Some(5432), None, Some(8080)));
    }
}
