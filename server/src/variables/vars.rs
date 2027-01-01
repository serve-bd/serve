//! What a service offers other services through `${{service.VAR}}`.

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use sqlx::FromRow;

use crate::{common::crypto::Cipher, compose, databases::engines::engine};

pub type Vars = IndexMap<String, String>;

/// The organization of an InfluxDB that Serve runs.
pub const INFLUX_ORG: &str = "main";

/// What encodeURIComponent() leaves as it is.
const PART: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');

pub fn encoded(value: &str) -> String {
    utf8_percent_encode(value, PART).to_string()
}

#[derive(Debug, Clone, FromRow)]
pub struct Domain {
    pub id: String,
    pub service_id: String,
    pub hostname: String,
    pub https: bool,
    pub port: Option<i32>,
    pub compose_service: Option<String>,
    pub redirect_to: Option<String>,
    pub generated: bool,
    pub is_primary: bool,
    pub tunnel_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl Domain {
    pub const COLUMNS: &str = "d.id, d.service_id, d.hostname, d.https, d.port, d.compose_service, d.redirect_to, d.generated, d.is_primary, d.tunnel_id, d.created_at";

    pub fn is_redirect(&self) -> bool {
        self.redirect_to.as_ref().is_some_and(|to| !to.is_empty())
    }

    /// Tunnel domains are HTTPS at Cloudflare even though the proxy serves them over HTTP.
    pub fn is_secure(&self) -> bool {
        self.https || self.tunnel_id.is_some()
    }

    fn url(&self) -> String {
        format!("{}://{}", if self.is_secure() { "https" } else { "http" }, self.hostname)
    }
}

/// The domain that stands for a service: the one marked primary, else its oldest own one, else the oldest generated one.
pub fn primary<'a>(domains: impl IntoIterator<Item = &'a Domain>) -> Option<&'a Domain> {
    domains.into_iter().filter(|d| !d.is_redirect()).min_by_key(|d| (!d.is_primary, d.generated, d.created_at))
}

/// The address part of a compose service's variables: SERVE_PUBLIC_URL_<SUFFIX>.
pub fn suffix(compose_service: &str) -> String {
    let mut out = String::new();
    for c in compose_service.to_uppercase().chars() {
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out
}

/// The name a compose service has on the environment's network.
pub fn compose_alias(slug: &str, compose_service: &str) -> String {
    format!("{slug}-{compose_service}").to_lowercase().chars().map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() { c } else { '-' }).collect()
}

/// The login and database an address is for.
#[derive(Clone, Copy)]
pub struct Login<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub database: &'a str,
}

#[derive(Clone, Copy, Default)]
pub struct Reach {
    /// Through the public port.
    pub public: bool,
    /// With a certificate clients can check.
    pub verified: bool,
    pub replica: bool,
}

/// The address of a database, for its configuration `cfg`.
pub fn database_url(cfg: &Value, login: Login, host: &str, port: i64, reach: Reach) -> String {
    let kind = cfg["engine"].as_str().unwrap_or_default();
    let (username, password, database) = (encoded(login.username), encoded(login.password), encoded(login.database));
    let with_login = |scheme: &str| format!("{scheme}://{username}:{password}@{host}:{port}/{database}");
    let mut url = match kind {
        "postgres" => with_login("postgresql"),
        "mysql" | "mariadb" => with_login("mysql"),
        "clickhouse" => with_login("clickhouse"),
        "mongodb" => with_login("mongodb") + "?authSource=admin",
        "influxdb" => format!("http://{host}:{port}"),
        _ => format!("redis://default:{password}@{host}:{port}"),
    };
    // A MongoDB replica set: clients talk to the host they were given, not to the members' names
    // (which only the private network knows); a replica takes reads.
    if kind == "mongodb" && cfg["replica"]["primed"] == true {
        url += "&directConnection=true";
        if reach.replica {
            url += "&readPreference=secondaryPreferred";
        }
    }
    if cfg["tls"]["enabled"] != true {
        return url;
    }
    // Redis, Valkey and InfluxDB speak TLS only, once it is on.
    let via_tls = reach.public || cfg["tls"]["mode"] == "require";
    match kind {
        // The private network takes plain connections in either mode, so its addresses ask nothing: many
        // clients read any sslmode as "check the certificate", which names the domain, not the private name.
        "postgres" if reach.public => url + "?sslmode=require",
        "mongodb" if via_tls => url + "&tls=true" + if reach.verified { "" } else { "&tlsAllowInvalidCertificates=true" },
        "redis" | "valkey" => url.replacen("redis:", "rediss:", 1),
        "influxdb" => url.replacen("http:", "https:", 1),
        // Only the public port leads to a TLS port.
        "clickhouse" if reach.public => url + "?secure=true",
        _ => url,
    }
}

/// What the values of a service are made from.
pub struct Source<'a> {
    pub name: &'a str,
    pub slug: &'a str,
    pub hostname: Option<&'a str>,
    pub kind: &'a str,
    pub runtime: &'a Value,
    pub database: Option<&'a Value>,
    pub compose: Option<&'a Value>,
}

impl Source<'_> {
    /// The name other services use to reach it on the private network.
    pub fn private_host(&self) -> &str {
        self.hostname.filter(|h| !h.is_empty()).unwrap_or(self.slug)
    }

    /// The ids of its read replicas: none unless its engine has them and they are on.
    pub fn replicas(&self) -> Vec<&str> {
        let Some(cfg) = self.database else { return Vec::new() };
        let on = cfg["replica"]["enabled"] == true && matches!(cfg["engine"].as_str(), Some("postgres" | "mysql" | "mariadb" | "mongodb" | "redis" | "valkey"));
        match cfg["replica"]["instances"].as_array().filter(|a| !a.is_empty()) {
            _ if !on => Vec::new(),
            Some(all) => all.iter().filter_map(|r| r["id"].as_str()).collect(),
            None => vec!["1"],
        }
    }

    /// The variables every service offers to others.
    pub fn provided(&self, domains: &[&Domain], cipher: &Cipher) -> Vars {
        let host = self.private_host();
        let mut vars = Vars::new();
        let mut set = |key: String, value: String| {
            vars.insert(key, value);
        };
        set("SERVE_SERVICE_NAME".into(), self.name.into());
        let isolated = self.compose.is_some_and(|c| c["isolated"] == true);
        // An isolated stack does not answer on the environment's network.
        if !(self.kind == "compose" && isolated) {
            set("SERVE_PRIVATE_DOMAIN".into(), host.into());
        }
        if let Some(main) = primary(domains.iter().copied()) {
            set("SERVE_PUBLIC_DOMAIN".into(), main.hostname.clone());
            set("SERVE_PUBLIC_URL".into(), main.url());
        }
        if self.kind == "compose" {
            // Its containers answer as <slug>-<service>; its own name leads to the main one.
            for name in self.compose.filter(|_| !isolated).and_then(|c| c["content"].as_str()).map(compose::service_names).unwrap_or_default() {
                set(format!("SERVE_PRIVATE_DOMAIN_{}", suffix(&name)), compose_alias(self.slug, &name));
            }
            // Services with domains of their own (an API next to the web app).
            let mut of_service: IndexMap<&str, Vec<&Domain>> = IndexMap::new();
            for d in domains {
                if let Some(name) = d.compose_service.as_deref().filter(|n| !n.is_empty()) {
                    of_service.entry(name).or_default().push(d);
                }
            }
            for (name, list) in of_service {
                if let Some(main) = primary(list) {
                    set(format!("SERVE_PUBLIC_DOMAIN_{}", suffix(name)), main.hostname.clone());
                    set(format!("SERVE_PUBLIC_URL_{}", suffix(name)), main.url());
                }
            }
        }
        if self.kind == "app"
            && let Some(port) = self.runtime["port"].as_i64().filter(|p| *p != 0)
        {
            set("PORT".into(), port.to_string());
        }
        if let Some(cfg) = self.database.filter(|_| self.kind == "database") {
            let text = |key: &str| cfg[key].as_str().unwrap_or_default();
            let kind = text("engine");
            let port = engine(kind).map_or(0, |e| e.port);
            let password = cipher.decrypt(text("password")).unwrap_or_default();
            let login = Login { username: text("username"), password: &password, database: text("database") };
            let url = database_url(cfg, login, host, port, Reach::default());
            for (key, value) in
                [("HOST", host), ("PORT", &port.to_string()), ("USERNAME", login.username), ("PASSWORD", login.password), ("DATABASE", login.database), ("DATABASE_URL", &url)]
            {
                set(key.into(), value.into());
            }
            if let Some(alias) = url_alias(kind) {
                set(alias.into(), url.clone());
            }
            if kind == "influxdb" {
                set("INFLUXDB_URL".into(), url);
                set("INFLUXDB_TOKEN".into(), cipher.decrypt(text("token")).unwrap_or_default());
                set("INFLUXDB_ORG".into(), INFLUX_ORG.into());
                set("INFLUXDB_BUCKET".into(), login.database.into());
            }
            if let Some(port) = cfg["publicPort"].as_i64().filter(|p| *p != 0) {
                set("DATABASE_PUBLIC_PORT".into(), port.to_string());
            }
            // Add-ons: the same login and database, another host.
            if kind == "postgres" && cfg["pooler"]["enabled"] == true {
                let pooler = format!("{host}-pooler");
                set("POOLER_HOST".into(), pooler.clone());
                set("POOLED_DATABASE_URL".into(), database_url(cfg, login, &pooler, port, Reach::default()));
            }
            // Read replicas: one name over all of them, and each one's own.
            let replicas = self.replicas();
            if !replicas.is_empty() {
                let reach = Reach { replica: true, ..Reach::default() };
                let all = format!("{host}-replica");
                set("READ_HOST".into(), all.clone());
                set("READ_DATABASE_URL".into(), database_url(cfg, login, &all, port, reach));
                for id in replicas {
                    set(format!("READ_DATABASE_URL_{id}"), database_url(cfg, login, &format!("{all}-{id}"), port, reach));
                }
            }
        }
        vars
    }
}

/// The name an engine's address also has.
pub fn url_alias(engine: &str) -> Option<&'static str> {
    Some(match engine {
        "postgres" => "POSTGRES_URL",
        "mysql" | "mariadb" => "MYSQL_URL",
        "mongodb" => "MONGO_URL",
        "redis" | "valkey" => "REDIS_URL",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn addresses() {
        let login = Login { username: "a b", password: "p@s/s'", database: "x" };
        let url = |cfg: Value, reach| database_url(&cfg, login, "h", 1, reach);
        let public = Reach { public: true, ..Reach::default() };
        assert_eq!(url(json!({ "engine": "postgres" }), public), "postgresql://a%20b:p%40s%2Fs'@h:1/x");
        assert_eq!(url(json!({ "engine": "postgres", "tls": { "enabled": true } }), public), "postgresql://a%20b:p%40s%2Fs'@h:1/x?sslmode=require");
        assert_eq!(url(json!({ "engine": "valkey", "tls": { "enabled": true } }), Reach::default()), "rediss://default:p%40s%2Fs'@h:1");
        assert_eq!(
            url(json!({ "engine": "mongodb", "tls": { "enabled": true, "mode": "require" }, "replica": { "primed": true } }), Reach { replica: true, ..Reach::default() }),
            "mongodb://a%20b:p%40s%2Fs'@h:1/x?authSource=admin&directConnection=true&readPreference=secondaryPreferred&tls=true&tlsAllowInvalidCertificates=true"
        );
        assert_eq!(url(json!({ "engine": "influxdb", "tls": { "enabled": true } }), Reach::default()), "https://h:1");
    }

    #[test]
    fn names() {
        assert_eq!(suffix("my-api.v2"), "MY_API_V2");
        assert_eq!(compose_alias("Stack", "my_api.v2"), "stack-my-api-v2");
    }
}
