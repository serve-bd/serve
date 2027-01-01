//! The database engines Serve runs: engines.json says what each is.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Engine {
    pub engine: String,
    pub label: String,
    pub versions: Vec<String>,
    pub default_version: String,
    pub has_user: bool,
    pub has_database: bool,
    pub default_user: String,
    pub default_database: String,
    /// Images that are this engine, as a pattern for the browser.
    pub image_pattern: String,
    pub port: i64,
    pub data_path: String,
    pub init_scripts: bool,
    pub tls: bool,
    /// Without a version.
    pub image: String,
    /// How a custom configuration reaches it.
    pub config: Config,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Config {
    pub kind: String,
    pub placeholder: String,
    pub path: Option<String>,
}

pub static ENGINES: LazyLock<Vec<Engine>> = LazyLock::new(|| serde_json::from_str(include_str!("engines.json")).expect("engines.json has every field"));

pub fn engine(id: &str) -> Option<&'static Engine> {
    ENGINES.iter().find(|e| e.engine == id)
}

/// One word for a shell.
pub fn sh(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Whether tools inside the container must use TLS too.
pub fn needs_tls(cfg: &Value) -> bool {
    let tls = &cfg["tls"];
    tls["enabled"] == true && (matches!(cfg["engine"].as_str(), Some("redis" | "valkey" | "influxdb")) || (cfg["engine"] == "mongodb" && tls["mode"] == "require"))
}

/// The command that says whether the database answers, as Docker's CMD-SHELL runs it.
pub fn health_command(cfg: &Value, password: &str) -> String {
    let text = |key: &str| cfg[key].as_str().unwrap_or_default();
    let secret = sh(password);
    let cli = |bin: &str| {
        let tls = if needs_tls(cfg) { " --tls --insecure" } else { "" };
        format!("REDISCLI_AUTH={secret} VALKEYCLI_AUTH={secret} {bin} --no-auth-warning{tls} ping | grep -q PONG")
    };
    match text("engine") {
        "postgres" => format!("pg_isready -U {} -d {}", sh(text("username")), sh(text("database"))),
        "mysql" => format!("MYSQL_PWD={secret} mysqladmin ping -h 127.0.0.1 -uroot --silent"),
        "mariadb" => "healthcheck.sh --connect --innodb_initialized".into(),
        "mongodb" => format!("mongosh --quiet{} --eval \"db.adminCommand('ping').ok\" | grep -q 1", if needs_tls(cfg) { " --tls --tlsAllowInvalidCertificates" } else { "" }),
        "redis" => cli("redis-cli"),
        "valkey" => cli("valkey-cli"),
        "influxdb" => format!("{} influx ping", influx_env(cfg, "")),
        _ => "wget -qO- http://127.0.0.1:8123/ping | grep -q Ok".into(),
    }
}

/// What the influx tool reads its server and token from.
pub fn influx_env(cfg: &Value, token: &str) -> String {
    let (scheme, skip) = if needs_tls(cfg) { ("https", " INFLUX_SKIP_VERIFY=true") } else { ("http", "") };
    format!("INFLUX_HOST={scheme}://127.0.0.1:8086{skip} INFLUX_CONFIGS_PATH=/tmp/.serve-influx INFLUX_TOKEN={}", sh(token))
}
