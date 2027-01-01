//! How a database's container starts: its variables, command, files and TLS.

use anyhow::bail;
use serde_json::{Value, json};

use super::{commands::Creds, tls::Mounted};
use crate::{
    common::crypto::sha256_hex,
    databases::engines::{engine, health_command},
    deploy::{args, container::Timing},
    variables::vars::{INFLUX_ORG, Vars},
};

/// Where the TLS files are mounted, and where the first step copies them for the server's user.
const TLS_SOURCE: &str = "/etc/serve-tls";
const TLS: &str = "/run/serve-tls";
const INIT: &str = "/docker-entrypoint-initdb.d";
pub const MONGO_SET: &str = "rs0";
pub const MONGO_KEY: &str = "/run/serve-mongo/key";

#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub path: String,
    pub content: String,
    pub mode: u32,
}

#[derive(Debug)]
pub struct Plan {
    pub image: String,
    pub env: Vars,
    /// None: the image's own.
    pub cmd: Option<Vec<String>>,
    pub binds: Vec<String>,
    /// Written on the server before the container starts.
    pub files: Vec<File>,
    /// Emptied before: a script someone removed goes.
    pub reset: Vec<String>,
    pub data_path: String,
    pub healthcheck: Vec<String>,
    pub timing: Timing,
    pub tls: bool,
    /// Where the public port leads in the container.
    pub public_port: i64,
    /// Clients can check its certificate.
    pub verified: bool,
}

fn text<'a>(cfg: &'a Value, key: &str) -> Option<&'a str> {
    cfg[key].as_str().map(str::trim).filter(|v| !v.is_empty())
}

/// Splits a command line; quotes keep words together.
pub fn split_args(input: &str) -> anyhow::Result<Vec<String>> {
    let (mut out, mut word, mut quote, mut has) = (Vec::new(), String::new(), None, false);
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"') | None, '\\') => match chars.next() {
                Some(next) => word.push(next),
                None => word.push('\\'),
            },
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => (quote, has) = (Some(c), true),
            (None, c) if c.is_whitespace() => {
                if has || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                has = false;
            }
            (None, c) => word.push(c),
        }
    }
    if quote.is_some() {
        bail!("An argument has an unclosed quote.");
    }
    if has || !word.is_empty() {
        out.push(word);
    }
    Ok(out)
}

/// Lines like postgresql.conf's as arguments.
pub fn pg_args(config: &str) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for (i, raw) in config.lines().enumerate() {
        // A `#` at the start or after a space begins a comment.
        let end = raw.char_indices().find(|(i, c)| *c == '#' && raw[..*i].chars().next_back().is_none_or(char::is_whitespace)).map_or(raw.len(), |(i, _)| i);
        let line = raw[..end].trim();
        if line.is_empty() {
            continue;
        }
        let stop = line.find(|c: char| c == '=' || c.is_whitespace()).unwrap_or(line.len());
        let (key, rest) = line.split_at(stop);
        let rest = rest.trim_start();
        let value = rest.strip_prefix('=').unwrap_or(rest).trim();
        let fine = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'));
        if !fine || value.is_empty() {
            bail!("Line {} is not \"setting = value\".", i + 1);
        }
        let value = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')).unwrap_or(value);
        out.extend(["-c".to_owned(), format!("{key}={value}")]);
    }
    Ok(out)
}

/// PostgreSQL with TLS required: clients outside its networks must use it, containers on them need not. Its own
/// rules are copied, each one for any address split in two: with TLS from anywhere, without only from "samenet"
/// and from the environments of other servers (10.241.0.0/16). The gateway is in samenet too, and the public port
/// can come through it, so it goes first, refused without TLS.
fn require_hba(dir: &str) -> String {
    let gateway = r#"function h(s) { return (index("0123456789ABCDEF", substr(s, 1, 1)) - 1) * 16 + index("0123456789ABCDEF", substr(s, 2, 1)) - 1 } NR > 1 && $2 == "00000000" && $3 != "00000000" { printf "hostnossl all all %d.%d.%d.%d/32 reject\n", h(substr($3, 7, 2)), h(substr($3, 5, 2)), h(substr($3, 3, 2)), h(substr($3, 1, 2)); exit }"#;
    let rules = r#"$1 == "host" && ($4 == "all" || $4 == "0.0.0.0/0" || $4 == "::/0") { $1 = "hostssl"; ssl = $0; $1 = "hostnossl"; $4 = "samenet"; print; $4 = "10.241.0.0/16"; print; print ssl; next } { print }"#;
    let method = r#""${POSTGRES_HOST_AUTH_METHOD:-scram-sha-256}""#;
    let first = r"local all all trust\nhost all all 127.0.0.1/32 trust\nhost all all ::1/128 trust\nhostnossl all all samenet %s\nhostnossl all all 10.241.0.0/16 %s\nhostssl all all all %s\n";
    format!(r#"{{ awk '{gateway}' /proc/net/route; awk '{rules}' "$PGDATA/pg_hba.conf" 2>/dev/null || printf '{first}' {method} {method} {method}; }} > {dir}/pg_hba.conf"#)
}

/// The key the members of a MongoDB replica set know each other by: made from the password, so there is no other
/// secret to keep.
pub fn mongo_key(password: &str) -> String {
    sha256_hex(&format!("serve-mongo-replica-set:{password}"))
}

/// What the server's program is called with, before Serve's arguments.
pub fn server(kind: &str, password: &str) -> (Vec<String>, Vec<String>) {
    match kind {
        "postgres" => (Vec::new(), args(["postgres"])),
        "mysql" => (Vec::new(), args(["mysqld"])),
        "mariadb" => (Vec::new(), args(["mariadbd"])),
        "mongodb" => (Vec::new(), args(["mongod"])),
        "influxdb" => (Vec::new(), args(["influxd"])),
        // These always get arguments: the password.
        "redis" => (args(["redis-server", "--requirepass", password, "--appendonly", "yes"]), Vec::new()),
        "valkey" => (args(["valkey-server", "--requirepass", password, "--appendonly", "yes"]), Vec::new()),
        _ => (Vec::new(), Vec::new()),
    }
}

/// The user the server runs as, and the image's own first program.
pub fn runs_as(kind: &str) -> (&str, &'static str) {
    match kind {
        "mysql" | "mariadb" => ("mysql", "docker-entrypoint.sh"),
        "influxdb" | "clickhouse" => (kind, "/entrypoint.sh"),
        kind => (kind, "docker-entrypoint.sh"),
    }
}

/// The server's arguments for TLS.
pub fn tls_args(kind: &str, dir: &str, required: bool) -> Vec<String> {
    let file = |name: &str| format!("{dir}/{name}");
    match kind {
        "postgres" => {
            let mut out = Vec::new();
            for (key, value) in [("ssl", "on".into()), ("ssl_cert_file", file("server.crt")), ("ssl_key_file", file("server.key")), ("ssl_ca_file", file("ca.crt"))] {
                out.extend(["-c".to_owned(), format!("{key}={value}")]);
            }
            if required {
                out.extend(["-c".to_owned(), format!("hba_file={}", file("pg_hba.conf"))]);
            }
            out
        }
        "mysql" | "mariadb" => {
            let mut out = vec![format!("--ssl-ca={}", file("ca.crt")), format!("--ssl-cert={}", file("server.crt")), format!("--ssl-key={}", file("server.key"))];
            if required {
                out.push("--require-secure-transport=ON".into());
            }
            out
        }
        "mongodb" => args([
            "--tlsMode",
            if required { "requireTLS" } else { "preferTLS" },
            "--tlsCertificateKeyFile",
            &file("server.pem"),
            "--tlsCAFile",
            &file("ca.crt"),
            "--tlsAllowConnectionsWithoutCertificates",
        ]),
        // They speak TLS on their one port, or not at all.
        "redis" | "valkey" => args([
            "--port",
            "0",
            "--tls-port",
            "6379",
            "--tls-cert-file",
            &file("server.crt"),
            "--tls-key-file",
            &file("server.key"),
            "--tls-ca-cert-file",
            &file("ca.crt"),
            "--tls-auth-clients",
            "no",
        ]),
        "influxdb" => args(["--tls-cert", &file("server.crt"), "--tls-key", &file("server.key")]),
        _ => Vec::new(),
    }
}

const CLICKHOUSE_TLS: &str = "<clickhouse>
  <https_port>8443</https_port>
  <tcp_port_secure>9440</tcp_port_secure>
  <openSSL>
    <server>
      <certificateFile>/run/serve-tls/server.crt</certificateFile>
      <privateKeyFile>/run/serve-tls/server.key</privateKeyFile>
      <verificationMode>none</verificationMode>
      <loadDefaultCAFile>true</loadDefaultCAFile>
      <cacheSessions>true</cacheSessions>
      <disableProtocols>sslv2,sslv3,tlsv1,tlsv1_1</disableProtocols>
      <preferServerCiphers>true</preferServerCiphers>
    </server>
  </openSSL>
</clickhouse>
";

/// The container's port that takes TLS connections.
pub fn tls_port(kind: &str) -> Option<i64> {
    (kind == "clickhouse").then_some(8443)
}

/// What a first start is told: its accounts and database.
pub fn env(c: &Creds, cfg: &Value) -> Vars {
    let mut out = Vars::new();
    let mut set = |key: &str, value: &str| drop(out.insert(key.into(), value.into()));
    let (user, password, database) = (c.username.as_str(), c.password.as_str(), c.database.as_str());
    match c.engine.as_str() {
        "postgres" => {
            set("POSTGRES_USER", user);
            set("POSTGRES_PASSWORD", password);
            set("POSTGRES_DB", database);
            set("PGDATA", text(cfg, "pgdata").unwrap_or("/var/lib/postgresql/data/pgdata"));
            for (key, name) in [("initdbArgs", "POSTGRES_INITDB_ARGS"), ("hostAuthMethod", "POSTGRES_HOST_AUTH_METHOD")] {
                if let Some(v) = text(cfg, key) {
                    set(name, v);
                }
            }
        }
        kind @ ("mysql" | "mariadb") => {
            let prefix = kind.to_uppercase();
            set(&format!("{prefix}_ROOT_PASSWORD"), password);
            set(&format!("{prefix}_DATABASE"), database);
            if user != "root" {
                set(&format!("{prefix}_USER"), user);
                set(&format!("{prefix}_PASSWORD"), password);
            }
        }
        "mongodb" => {
            set("MONGO_INITDB_ROOT_USERNAME", user);
            set("MONGO_INITDB_ROOT_PASSWORD", password);
            set("MONGO_INITDB_DATABASE", database);
        }
        "influxdb" => {
            set("DOCKER_INFLUXDB_INIT_MODE", "setup");
            set("DOCKER_INFLUXDB_INIT_USERNAME", user);
            set("DOCKER_INFLUXDB_INIT_PASSWORD", password);
            set("DOCKER_INFLUXDB_INIT_ORG", INFLUX_ORG);
            set("DOCKER_INFLUXDB_INIT_BUCKET", database);
            if !c.token.is_empty() {
                set("DOCKER_INFLUXDB_INIT_ADMIN_TOKEN", &c.token);
            }
            // Its files follow a data folder someone chose.
            let data = data_path(cfg).trim_end_matches('/').to_owned();
            set("INFLUXD_BOLT_PATH", &format!("{data}/influxd.bolt"));
            set("INFLUXD_ENGINE_PATH", &format!("{data}/engine"));
        }
        "clickhouse" => {
            set("CLICKHOUSE_USER", user);
            set("CLICKHOUSE_PASSWORD", password);
            set("CLICKHOUSE_DB", database);
            set("CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT", "1");
        }
        _ => {}
    }
    out
}

pub fn data_path(cfg: &Value) -> &str {
    text(cfg, "dataMountPath").unwrap_or_else(|| engine(cfg["engine"].as_str().unwrap_or_default()).map_or("/data", |e| e.data_path.as_str()))
}

pub fn image(cfg: &Value) -> String {
    text(cfg, "image").map_or_else(
        || format!("{}:{}", engine(cfg["engine"].as_str().unwrap_or_default()).map_or("", |e| e.image.as_str()), cfg["version"].as_str().unwrap_or_default()),
        str::to_owned,
    )
}

/// What only a restart turns on, once replicas were turned on the first time.
fn replica_args(cfg: &Value) -> Vec<String> {
    if cfg["replica"]["primed"] != true {
        return Vec::new();
    }
    match cfg["engine"].as_str() {
        // A week of changes: one that was offline for a while catches up on its own.
        Some("mariadb") => args(["--log-bin=mysql-bin", "--server-id=1", "--binlog-format=ROW", "--binlog-expire-logs-seconds=604800"]),
        Some("mongodb") => {
            let mut out = args(["--replSet", MONGO_SET, "--keyFile", MONGO_KEY]);
            if cfg["tls"]["enabled"] == true {
                // Members know each other by names the certificate does not have.
                out.push("--tlsAllowInvalidHostnames".into());
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Settings without a group belong to the server.
fn my_config(content: &str, kind: &str) -> String {
    let first = content.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or_default();
    if first.starts_with('[') { format!("{content}\n") } else { format!("[{}]\n{content}\n", if kind == "mariadb" { "mariadbd" } else { "mysqld" }) }
}

/// The step before the server starts that writes the replica set's key.
pub fn mongo_key_step() -> String {
    let dir = MONGO_KEY.rsplit_once('/').map_or("", |(d, _)| d);
    format!("mkdir -p {dir} && printf %s \"$SERVE_MONGO_KEY\" > {MONGO_KEY} && chown mongodb {MONGO_KEY} && chmod 400 {MONGO_KEY}")
}

/// `dir`: the service's folder on its server. `cert`: its domain's certificate.
pub fn plan(cfg: &Value, c: &Creds, dir: &str, cert: Option<&Mounted>) -> anyhow::Result<Plan> {
    let kind = c.engine.as_str();
    let known = engine(kind).ok_or_else(|| anyhow::anyhow!("Unsupported database."))?;
    let tls = cfg["tls"]["enabled"] == true;
    let required = cfg["tls"]["mode"] == "require";
    let mut env = env(c, cfg);
    let (mut binds, mut files, mut reset, mut more) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut config = None;
    if let Some(own) = text(cfg, "customConfig") {
        if let Some(path) = known.config.path.as_deref() {
            let name = match kind {
                "mysql" | "mariadb" => "my.cnf",
                "influxdb" => "influxdb.toml",
                _ => path.rsplit('/').next().unwrap_or_default(),
            };
            let host = format!("{dir}/config/{name}");
            let content = if matches!(kind, "mysql" | "mariadb") { my_config(own, kind) } else { format!("{own}\n") };
            files.push(File { path: host.clone(), content, mode: 0o644 });
            binds.push(format!("{host}:{path}:ro"));
            if kind == "mongodb" {
                more.extend(args(["--config", path]));
            }
            config = Some(path.to_owned());
        } else {
            more.extend(pg_args(own)?);
        }
    }
    more.extend(replica_args(cfg));
    if matches!(kind, "mysql" | "mariadb") {
        for (key, flag) in [("charset", "character-set-server"), ("collation", "collation-server")] {
            if let Some(v) = text(cfg, key) {
                more.push(format!("--{flag}={v}"));
            }
        }
    }
    if tls {
        binds.push(format!("{dir}/tls:{TLS_SOURCE}:ro"));
        binds.extend(cert.iter().flat_map(|c| c.binds.iter().cloned()));
        more.extend(tls_args(kind, TLS, required));
        if kind == "clickhouse" {
            let host = format!("{dir}/config/serve-tls.xml");
            binds.push(format!("{host}:/etc/clickhouse-server/config.d/serve-tls.xml:ro"));
            files.push(File { path: host, content: CLICKHOUSE_TLS.into(), mode: 0o644 });
        }
    }
    more.extend(split_args(cfg["extraArgs"].as_str().unwrap_or_default())?);
    if known.init_scripts {
        let init = format!("{dir}/initdb");
        let scripts = cfg["initScripts"].as_array().map_or(&[][..], Vec::as_slice);
        for s in scripts {
            let name = s["name"].as_str().unwrap_or_default();
            let mode = if name.ends_with(".sh") { 0o755 } else { 0o644 };
            files.push(File { path: format!("{init}/{name}"), content: s["content"].as_str().unwrap_or_default().into(), mode });
        }
        if !scripts.is_empty() {
            binds.push(format!("{init}:{INIT}:ro"));
        }
        reset.push(init);
    }
    let (with_args, plain) = server(kind, &c.password);
    let mut cmd = if let Some((program, rest)) = with_args.split_first() {
        // The file is the first argument.
        Some([vec![program.clone()], config.into_iter().collect(), rest.to_vec(), more].concat())
    } else if !more.is_empty() && !plain.is_empty() {
        Some([plain, more].concat())
    } else {
        // Its first step has to run for the TLS files.
        (tls && kind == "clickhouse").then(Vec::new)
    };
    let (user, entrypoint) = runs_as(kind);
    let with_key = kind == "mongodb" && cfg["replica"]["primed"] == true && cmd.is_some();
    if with_key {
        env.insert("SERVE_MONGO_KEY".into(), mongo_key(&c.password));
    }
    let wrapped = |script: String, cmd: Vec<String>| [args(["sh", "-c", &script, "sh"]), cmd].concat();
    cmd = match cmd {
        Some(cmd) if tls => {
            let domain = cert.map_or_else(String::new, |c| {
                format!(
                    " && cp -L {} {TLS}/server.crt && cp -L {} {TLS}/server.key && cat {TLS}/server.crt {TLS}/server.key > {TLS}/server.pem && cat {TLS}/server.crt >> {TLS}/ca.crt",
                    c.cert, c.key
                )
            });
            let hba = if kind == "postgres" && required { format!(" && {}", require_hba(TLS)) } else { String::new() };
            let key = if with_key { format!(" && {}", mongo_key_step()) } else { String::new() };
            let first = format!(
                "mkdir -p {TLS} && cp {TLS_SOURCE}/* {TLS}/ && rm -f {TLS}/ca.key{domain}{hba} && chown -R {user} {TLS} && chmod 600 {TLS}/server.key {TLS}/server.pem{key} && exec {entrypoint} \"$@\""
            );
            Some(wrapped(first, cmd))
        }
        Some(cmd) if with_key => Some(wrapped(format!("{} && exec {entrypoint} \"$@\"", mongo_key_step()), cmd)),
        cmd => cmd,
    };
    let health = &cfg["healthcheck"];
    let default = Timing::default();
    let number = |key: &str, default: u64| health[key].as_u64().unwrap_or(default);
    let command = health_command(cfg, &c.password);
    Ok(Plan {
        image: image(cfg),
        env,
        cmd,
        binds,
        files,
        reset,
        data_path: data_path(cfg).to_owned(),
        healthcheck: if kind == "mariadb" { args(["CMD", "healthcheck.sh", "--connect", "--innodb_initialized"]) } else { args(["CMD-SHELL", &command]) },
        timing: Timing {
            interval: number("interval", default.interval),
            timeout: number("timeout", default.timeout),
            retries: number("retries", default.retries),
            start_period: number("startPeriod", default.start_period),
        },
        tls,
        public_port: tls_port(kind).filter(|_| tls).unwrap_or(known.port),
        verified: tls && cert.is_some(),
    })
}

/// Why a configuration does not work, in words. Empty: it is fine.
pub fn problems(cfg: &Value) -> Vec<String> {
    let kind = cfg["engine"].as_str().unwrap_or_default();
    let Some(known) = engine(kind) else { return vec!["Unsupported database.".into()] };
    let mut out = Vec::new();
    let word = |v: &str, most: usize| v.len() <= most && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if let Some(image) = cfg["image"].as_str().filter(|i| !i.is_empty()) {
        let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let fine = image.len() <= 255 && edge(image.chars().next()) && edge(image.chars().last()) && image.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-/:@".contains(&b));
        let name = image.split('@').next().unwrap_or_default();
        let name = name.rsplit_once(':').filter(|(_, tag)| !tag.contains('/')).map_or(name, |(n, _)| n);
        if !fine {
            out.push("The image is not a valid image reference.".into());
        } else if !regex::Regex::new(&format!("(?i){}", known.image_pattern)).is_ok_and(|p| p.is_match(&format!("{name}:"))) {
            out.push(format!("{image} does not look like a {} image.", known.label));
        }
    }
    let custom = cfg["customConfig"].as_str().unwrap_or_default();
    if known.config.path.is_none()
        && let Err(e) = pg_args(custom)
    {
        out.push(format!("Custom configuration: {e}"));
    }
    if custom.encode_utf16().count() > 64_000 {
        out.push("The custom configuration is too long.".into());
    }
    if let Err(e) = split_args(cfg["extraArgs"].as_str().unwrap_or_default()) {
        out.push(format!("Extra arguments: {e}"));
    }
    let scripts = cfg["initScripts"].as_array().map_or(&[][..], Vec::as_slice);
    if !scripts.is_empty() && !known.init_scripts {
        out.push(format!("{} does not run initialization scripts.", known.label));
    }
    let mut names: Vec<&str> = Vec::new();
    for s in scripts {
        let name = s["name"].as_str().unwrap_or_default();
        let shown = if name.is_empty() { "(empty)" } else { name };
        let stem = [".sql.gz", ".sql", ".sh", ".js"].iter().find_map(|end| name.strip_suffix(end)).unwrap_or_default();
        let fine = !stem.is_empty() && stem.len() <= 81 && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) && !stem.starts_with(['.', '-']);
        if !fine {
            out.push(format!("Script name {shown} must end in .sql, .sh or .js and use letters, numbers, dots and dashes."));
        }
        if kind == "influxdb" && !name.ends_with(".sh") {
            out.push(format!("InfluxDB runs .sh scripts only: {shown} would be skipped."));
        }
        if names.contains(&name) {
            out.push(format!("Script {name} is listed twice."));
        }
        names.push(name);
        if s["content"].as_str().is_some_and(|c| c.encode_utf16().count() > 512_000) {
            out.push(format!("Script {name} is larger than 500 KB."));
        }
    }
    if cfg["charset"].as_str().is_some_and(|c| !word(c, 32)) {
        out.push("The character set is not valid.".into());
    }
    if cfg["collation"].as_str().is_some_and(|c| !word(c, 64)) {
        out.push("The collation is not valid.".into());
    }
    if cfg["initdbArgs"].as_str().is_some_and(|a| a.contains(['\n', '\r'])) {
        out.push("Initdb arguments must be on one line.".into());
    }
    if let Some(path) = cfg["dataMountPath"].as_str().filter(|p| !p.is_empty()) {
        if !path.starts_with('/') || !path.bytes().all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b)) {
            out.push("The data mount path must be absolute.".into());
        }
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() || [TLS_SOURCE, TLS, INIT, "/etc/serve"].iter().any(|p| trimmed.starts_with(p)) {
            out.push("The data mount path cannot be / or a directory Serve uses.".into());
        }
    }
    if kind == "clickhouse" && cfg["tls"]["enabled"] == true && cfg["tls"]["mode"] == "require" {
        out.push("ClickHouse keeps plain ports for the private network: TLS can be optional, not required.".into());
    }
    out
}

/// The mount of a database's data: a volume of its own, one that was there before, or a folder.
pub fn data_mount(cfg: &Value) -> Value {
    let path = data_path(cfg);
    match text(cfg, "dataVolume") {
        None => json!({ "kind": "volume", "source": "data", "mountPath": path }),
        Some(folder) if folder.starts_with('/') => json!({ "kind": "bind", "source": folder, "mountPath": path }),
        Some(volume) => json!({ "kind": "volume", "source": volume, "mountPath": path, "external": true }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::crypto::Cipher;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn plans_are_what_node_made() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/engines.json")).unwrap();
        for c in cases.iter().filter(|c| c["kind"] == "plan") {
            let cfg = &c["cfg"];
            let creds = Creds { password: "p'w".into(), ..Creds::of(cfg, &Cipher::new("x")) };
            let cert = c["domain"].as_object().map(|d| Mounted {
                binds: d["binds"].as_array().unwrap().iter().map(|b| b.as_str().unwrap().into()).collect(),
                cert: d["cert"].as_str().unwrap().into(),
                key: d["key"].as_str().unwrap().into(),
            });
            let p = plan(cfg, &creds, "/s", cert.as_ref()).unwrap();
            let mut got = json!({
                "image": p.image, "env": p.env, "cmd": p.cmd, "binds": p.binds, "resetDirs": p.reset, "dataMountPath": p.data_path, "healthcheck": p.healthcheck, "tls": p.tls,
                "files": p.files.iter().map(|f| json!({ "path": f.path, "content": f.content, "mode": f.mode })).collect::<Vec<_>>(),
                "health": { "interval": p.timing.interval, "timeout": p.timing.timeout, "retries": p.timing.retries, "startPeriod": p.timing.start_period },
                "publicTarget": p.public_port, "verified": p.verified,
            });
            if got["cmd"].is_null() {
                got.as_object_mut().unwrap().remove("cmd");
            }
            for (key, value) in got.as_object().unwrap() {
                assert_eq!(value, &c["plan"][key], "{key} of {cfg}");
            }
            assert_eq!(got.as_object().unwrap().len(), c["plan"].as_object().unwrap().len());
        }
    }

    #[test]
    fn says_what_is_wrong() {
        let get = |more: Value| {
            let mut cfg = json!({ "engine": "postgres", "version": "18-alpine" });
            more.as_object().unwrap().iter().for_each(|(k, v)| cfg[k] = v.clone());
            problems(&cfg).join("|")
        };
        assert_eq!(
            get(json!({ "image": "timescale/timescaledb-ha:pg17", "customConfig": "a = 1", "initScripts": [{ "name": "01-a.sql", "content": "" }], "dataMountPath": "/data" })),
            ""
        );
        assert_eq!(get(json!({ "image": "nginx:1" })), "nginx:1 does not look like a PostgreSQL image.");
        assert_eq!(get(json!({ "customConfig": "a\nb = 2" })), "Custom configuration: Line 1 is not \"setting = value\".");
        assert_eq!(get(json!({ "extraArgs": "'a", "dataMountPath": "/etc/serve-tls/x", "charset": "a-b" })).split('|').count(), 3);
        assert_eq!(get(json!({ "initScripts": [{ "name": "../a.sql", "content": "" }, { "name": "a", "content": "" }] })).split('|').count(), 2);
    }
}
