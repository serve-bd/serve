//! Databases in containers of a compose stack: how their images are signed in to, and dumped.

use std::collections::HashMap;

use regex::Regex;

use crate::{
    compose::engine_of_image,
    databases::{
        commands::{Creds, Dump, pg_name},
        engines::sh,
    },
};

/// What a container's environment says of its login.
#[derive(Debug, Clone, Default)]
pub struct Login {
    pub creds: Creds,
    /// The account that may do everything.
    pub root: bool,
}

/// The engine of an image Serve can back up. Only InfluxDB 2 has the tools for it.
pub fn engine(image: &str) -> Option<&'static str> {
    engine_of_image(image)
}

/// `files`: what is in the files the `*_FILE` variables name. Err: what is missing, for people.
pub fn login(engine: &str, env: &HashMap<String, String>, files: &HashMap<String, String>) -> Result<Login, String> {
    let get = |keys: &[&str]| {
        keys.iter().find_map(|k| env.get(*k).filter(|v| !v.is_empty()).cloned().or_else(|| files.get(&format!("{k}_FILE")).map(|v| v.trim().to_owned()))).unwrap_or_default()
    };
    let or = |v: String, other: &str| if v.is_empty() { other.to_owned() } else { v };
    let made =
        |username: String, password: String, database: String, root| Ok(Login { creds: Creds { engine: engine.into(), username, password, database, ..Creds::default() }, root });
    match engine {
        "postgres" => {
            let user = or(get(&["POSTGRES_USER", "POSTGRESQL_USERNAME", "POSTGRESQL_USER"]), "postgres");
            let database = or(get(&["POSTGRES_DB", "POSTGRESQL_DATABASE"]), &user);
            let root = user == "postgres";
            made(user, get(&["POSTGRES_PASSWORD", "POSTGRESQL_PASSWORD"]), database, root)
        }
        "mysql" | "mariadb" => {
            let p = engine.to_uppercase();
            let of = |key: &str| get(&[&format!("{p}_{key}"), &format!("MYSQL_{key}")]);
            let (secret, database) = (of("ROOT_PASSWORD"), of("DATABASE"));
            if database.is_empty() {
                return Err(format!("Set {p}_DATABASE on this container so Serve knows which database to back up."));
            }
            if !secret.is_empty() {
                return made("root".into(), secret, database, true);
            }
            let user = of("USER");
            if user.is_empty() {
                return Err(format!("Set {p}_ROOT_PASSWORD or {p}_USER and {p}_PASSWORD on this container."));
            }
            made(user, of("PASSWORD"), database, false)
        }
        "mongodb" => {
            made(get(&["MONGO_INITDB_ROOT_USERNAME", "MONGODB_ROOT_USER"]), get(&["MONGO_INITDB_ROOT_PASSWORD", "MONGODB_ROOT_PASSWORD"]), get(&["MONGO_INITDB_DATABASE"]), true)
        }
        "redis" | "valkey" => made(String::new(), get(&["REDIS_PASSWORD", "VALKEY_PASSWORD"]), String::new(), true),
        "influxdb" => {
            let token = get(&["DOCKER_INFLUXDB_INIT_ADMIN_TOKEN", "INFLUXDB_ADMIN_USER_TOKEN", "INFLUX_TOKEN"]);
            if token.is_empty() {
                return Err("Set DOCKER_INFLUXDB_INIT_ADMIN_TOKEN on this container to the token of its first user, so Serve can sign in.".into());
            }
            let org = get(&["DOCKER_INFLUXDB_INIT_ORG", "INFLUXDB_ADMIN_USER_ORG"]);
            let user = get(&["DOCKER_INFLUXDB_INIT_USERNAME", "INFLUXDB_ADMIN_USER"]);
            let mut out = made(user, String::new(), get(&["DOCKER_INFLUXDB_INIT_BUCKET"]), true)?;
            (out.creds.token, out.creds.org) = (token, Some(org).filter(|o| !o.is_empty()));
            Ok(out)
        }
        _ => made(
            or(get(&["CLICKHOUSE_USER", "CLICKHOUSE_ADMIN_USER"]), "default"),
            get(&["CLICKHOUSE_PASSWORD", "CLICKHOUSE_ADMIN_PASSWORD"]),
            or(get(&["CLICKHOUSE_DB"]), "default"),
            true,
        ),
    }
}

/// The commands that dump, restore, and take plain SQL (PostgreSQL). They connect the way the image's own tools
/// do.
pub struct Commands {
    pub backup: Dump,
    pub restore: String,
    pub plain: Option<String>,
}

pub fn commands(l: &Login) -> Commands {
    let c = &l.creds;
    let with = |name: &str| if c.password.is_empty() { String::new() } else { format!("{name}={} ", sh(&c.password)) };
    let (user, database) = (sh(&c.username), sh(&c.database));
    match c.engine.as_str() {
        "postgres" => {
            let (auth, name) = (with("PGPASSWORD"), sh(&pg_name(&c.database)));
            Commands {
                backup: (format!("{auth}pg_dump -U {user} -d {name} -Fc"), "dump"),
                restore: format!("{auth}pg_restore -U {user} -d {name} --clean --if-exists --no-owner --no-privileges"),
                plain: Some(format!("{auth}psql -X -v ON_ERROR_STOP=1 -q -o /dev/null -U {user} -d {name}")),
            }
        }
        kind @ ("mysql" | "mariadb") => {
            // Older MariaDB images have the names of MySQL.
            let (dump, client, gtid) = if kind == "mariadb" {
                ("$(command -v mariadb-dump || command -v mysqldump)", "$(command -v mariadb || command -v mysql)", "")
            } else {
                ("mysqldump", "mysql", " --set-gtid-purged=OFF")
            };
            let (auth, space) = (with("MYSQL_PWD"), if l.root { "" } else { " --no-tablespaces" });
            Commands {
                backup: (format!("{auth}{dump} -u{user} --single-transaction{gtid} --routines --triggers{space} --databases {database}"), "sql.gz"),
                restore: format!("{auth}{client} -u{user}{}", if c.database.is_empty() { String::new() } else { format!(" {database}") }),
                plain: None,
            }
        }
        "mongodb" => {
            let auth = if c.username.is_empty() { String::new() } else { format!(" -u {user} -p {} --authenticationDatabase admin", sh(&c.password)) };
            Commands {
                backup: (format!("mongodump --quiet --archive --gzip{auth}"), "archive.gz"),
                restore: format!("mongorestore --archive --gzip --drop --nsExclude='admin.system.*'{auth}"),
                plain: None,
            }
        }
        kind @ ("redis" | "valkey") => {
            let cli = format!("{}{kind}-cli", with("REDISCLI_AUTH"));
            let file = "/tmp/serve-backup.rdb";
            let restore = [
                format!("d=$({cli} CONFIG GET dir | tail -n1) && f=$({cli} CONFIG GET dbfilename | tail -n1)"),
                format!("{cli} CONFIG SET appendonly no >/dev/null"),
                format!("{cli} CONFIG SET save \"\" >/dev/null"),
                r#"rm -rf "$d/appendonlydir.serve" && mkdir -p "$d/appendonlydir.serve""#.into(),
                r#"cat > "$d/appendonlydir.serve/appendonly.aof.1.base.rdb""#.into(),
                r#"printf 'file appendonly.aof.1.base.rdb seq 1 type b\n' > "$d/appendonlydir.serve/appendonly.aof.manifest""#.into(),
                r#"cp "$d/appendonlydir.serve/appendonly.aof.1.base.rdb" "$d/$f""#.into(),
                r#"rm -rf "$d/appendonlydir" "$d/appendonly.aof" && mv "$d/appendonlydir.serve" "$d/appendonlydir""#.into(),
                r#"echo "Restored the dump. The container restarts to load it.""#.into(),
            ];
            Commands { backup: (format!("{cli} --rdb {file} >/dev/null && cat {file} && rm -f {file}"), "rdb"), restore: restore.join(" && "), plain: None }
        }
        _ => Commands { backup: c.backup(), restore: c.restore(), plain: None },
    }
}

/// The password on a redis-server command line, split or in one string of a shell.
pub fn redis_password(args: &[String]) -> String {
    let word = Regex::new(r"\S+").expect("the pattern is valid");
    let words: Vec<&str> = args.iter().flat_map(|a| word.find_iter(a).map(|m| m.as_str())).collect();
    let bare = |v: &str| v.strip_prefix(['"', '\'']).unwrap_or(v).trim_end_matches(['"', '\'']).to_owned();
    words
        .iter()
        .enumerate()
        .find_map(|(i, w)| match *w {
            "--requirepass" => Some(bare(words.get(i + 1).unwrap_or(&""))),
            w => w.strip_prefix("--requirepass=").map(bare),
        })
        .unwrap_or_default()
}

/// A part of a stack: db:postgres, volume:app_data or dir:/srv/media.
pub fn parse_key(key: &str) -> Option<(&str, &str)> {
    key.split_once(':').filter(|(kind, name)| matches!(*kind, "db" | "volume" | "dir") && !name.is_empty())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn logins_and_commands_are_what_node_had() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/sql-filter.json")).unwrap();
        let map = |v: &Value| v.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned())).collect::<HashMap<_, _>>();
        for c in &cases {
            if c["kind"] == "requirepass" {
                let args: Vec<String> = c["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().into()).collect();
                assert_eq!(redis_password(&args), c["password"].as_str().unwrap());
            }
            if c["kind"] != "creds" {
                continue;
            }
            let got = login(c["engine"].as_str().unwrap(), &map(&c["env"]), &map(&c["files"]));
            let Ok(l) = got else {
                assert_eq!(json!(got.unwrap_err()), c["creds"]);
                continue;
            };
            assert_eq!(
                (json!(l.creds.username), json!(l.creds.password), json!(l.creds.database), json!(l.root)),
                (c["creds"]["username"].clone(), c["creds"]["password"].clone(), c["creds"]["database"].clone(), c["creds"]["root"].clone())
            );
            let made = commands(&l);
            assert_eq!((json!(made.backup.0), json!(made.restore)), (c["commands"]["backup"].clone(), c["commands"]["restore"].clone()), "{}", c["engine"]);
            assert_eq!(json!(made.plain), c["commands"]["restorePlain"]);
        }
    }
}
