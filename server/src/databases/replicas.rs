//! Read replicas of MySQL, MariaDB, MongoDB, Redis and Valkey. Each runs the database's own image and settings,
//! copies it once, then follows it: MySQL and MariaDB by GTID, MongoDB as a member of the set that never votes, Redis
//! with `replicaof`.

use std::time::Duration;

use anyhow::bail;
use regex::Regex;
use serde_json::{Value, json};

use super::{
    addons::{Instance, Replica, replica_host, restart},
    commands::Creds,
    container::{self, creds, mongo, mongo_script, my_client, my_sql as sql, my_text},
    own_tls,
    plan::{self, File, MONGO_SET},
    tls::Mounted,
};
use crate::{
    App,
    dashboard::Service,
    databases::engines::{engine, sh},
    deploy::{Run, args},
    machine::Machine,
};

const USER: &str = "serve_replicator";
const MYSQL: &str = include_str!("../../data/databases/replica-mysql.sh");
const MARIADB: &str = include_str!("../../data/databases/replica-mariadb.sh");
const MONGO_PRIMARY: &str = include_str!("../../data/databases/mongo-primary.js");
/// Where a replica keeps why its last copy failed.
const COPY_ERROR: &str = "/var/lib/serve-replica/error";
/// In the data folder once the copy finished. Without it a copy that was cut off starts over.
const COPY_DONE: &str = ".serve-replica-ready";
/// MariaDB: root's rights from before the replica took one away.
const ROOT_RIGHTS: &str = ".serve-root-rights";

/// The name of a member of a MongoDB set.
fn member(host: &str) -> String {
    format!("{host}:27017")
}

/// MySQL takes at most 32 characters.
fn short(password: &str) -> &str {
    &password[..password.len().min(32)]
}

/// The database's side, before its replicas start. Also with none, to repair one that was a replica.
pub async fn prepare(run: &Run, m: &Machine, s: &Service, all: &[Instance], password: &str) -> anyhow::Result<()> {
    let cfg = s.database();
    let kind = cfg["engine"].as_str().unwrap_or_default();
    if matches!(kind, "mariadb" | "mongodb") && !all.is_empty() && cfg["replica"]["primed"] != true {
        bail!("The database must restart once to be ready for replicas: redeploy it.");
    }
    match kind {
        "mysql" | "mariadb" => prepare_mysql(run, m, s, !all.is_empty(), password).await,
        "mongodb" => {
            if cfg["tls"]["enabled"] == true && !all.is_empty() && own_tls::for_clients(m, &s.id, &run.log).await? {
                restart(m, &s.slug).await?;
                for _ in 0..60 {
                    let state = m.docker.inspect_container(&s.slug, None).await?.state.unwrap_or_default();
                    if state.health.and_then(|h| h.status).is_some_and(|h| h.to_string() == "healthy") {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
            let members: Vec<String> = all.iter().map(|r| member(&replica_host(s, Some(&r.id)))).collect();
            let want = json!({ "self": member(&s.slug), "members": members, "set": MONGO_SET });
            let script = format!("const want = {want};\n{MONGO_PRIMARY}");
            let said = mongo(&run.app, &m.docker, s, &script, "Could not set up the replica set", 120).await?;
            if said.contains("initiated") {
                run.log.line("Started the replica set");
            }
            if said.contains("repaired") {
                run.log.line("The replica set has this database as its primary again");
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn prepare_mysql(run: &Run, m: &Machine, s: &Service, with_replicas: bool, password: &str) -> anyhow::Result<()> {
    let (app, d, log) = (&run.app, &m.docker, &run.log);
    let is_mysql = s.database()["engine"] == "mysql";
    if !is_mysql {
        restore_root_rights(app, m, s).await?;
    }
    let ask = async |query: &str, what: &str| sql(app, d, s, query, what, false).await;
    // A replica that was made the database still follows the old one.
    let source = sql(app, d, s, "SHOW REPLICA STATUS", "Could not read the replication state", true).await.unwrap_or_default();
    if source.lines().filter_map(|l| l.trim().split_once(':')).any(|(k, v)| matches!(k, "Source_User" | "Master_User") && v.trim() == USER) {
        log.line("This database followed another one before: it stops following it");
        let stop = if is_mysql {
            "STOP REPLICA; RESET REPLICA ALL; RESET PERSIST IF EXISTS super_read_only; SET GLOBAL super_read_only = OFF; SET GLOBAL read_only = OFF;"
        } else {
            "STOP SLAVE; RESET SLAVE ALL;"
        };
        ask(stop, "Could not stop following the old database").await?;
    }
    if !with_replicas {
        return Ok(());
    }
    if ask("SELECT @@GLOBAL.log_bin", "Could not read the binary log setting").await? != "1" {
        if is_mysql {
            bail!("The database runs without a binary log (skip-log-bin in its configuration?): replicas follow it through the binary log.");
        }
        bail!("The database runs without a binary log: redeploy it once so replicas can follow it.");
    }
    if is_mysql {
        let mode = ask("SELECT @@GLOBAL.gtid_mode", "Could not read the GTID mode").await?;
        if mode != "ON" {
            log.line("Turning on GTIDs for replication (no restart)");
            ask("SET PERSIST enforce_gtid_consistency = ON", "Could not turn on GTID consistency").await?;
            let steps = ["OFF_PERMISSIVE", "ON_PERMISSIVE", "ON"];
            let from = steps.iter().position(|x| *x == mode).map_or(0, |i| i + 1);
            for step in &steps[from..] {
                // Transactions without an id have to end first.
                for _ in 0..if *step == "ON" { 60 } else { 0 } {
                    if ask("SHOW STATUS LIKE 'Ongoing_anonymous_transaction_count'", "Could not read open transactions").await?.ends_with("\t0") {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                ask(&format!("SET PERSIST gtid_mode = {step}"), &format!("Could not set the GTID mode to {step}")).await?;
            }
        }
    }
    let (user, secret) = (format!("'{USER}'@'%'"), my_text(short(password)));
    let make = format!("CREATE USER IF NOT EXISTS {user} IDENTIFIED BY {secret}; ALTER USER {user} IDENTIFIED BY {secret}; GRANT REPLICATION SLAVE ON *.* TO {user};");
    ask(&make, "Could not create the replication login").await.map(drop)
}

/// MariaDB: root gets back what it could do before this was a read-only copy.
async fn restore_root_rights(app: &App, m: &Machine, s: &Service) -> anyhow::Result<()> {
    let d = &m.docker;
    let dir = sql(app, d, s, "SELECT @@datadir", "Could not read the data directory", false).await?;
    let file = sh(&format!("{}/{ROOT_RIGHTS}", dir.trim_end_matches('/')));
    let c = creds(app, s);
    let id = container::of(d, s).await?;
    let saved = container::run(d, &id, &format!("cat {file} 2>/dev/null || true"), "Could not read the data directory", &c.password, 10).await?;
    let rows: Vec<(&str, &str)> = saved.lines().filter_map(|l| l.split_once('\t')).filter(|(_, rights)| rights.trim().starts_with('{') && !rights.contains('\t')).collect();
    if rows.is_empty() {
        return Ok(());
    }
    let set: String =
        rows.iter().map(|(host, rights)| format!("UPDATE mysql.global_priv SET Priv = {} WHERE User = 'root' AND Host = {}; ", my_text(rights.trim()), my_text(host))).collect();
    sql(app, d, s, &format!("{set}FLUSH PRIVILEGES;"), "Could not give root its rights back", false).await?;
    container::run(d, &id, &format!("rm -f {file}"), "Could not tidy the data directory", &c.password, 10).await.map(drop)
}

/// A replica's container: the database's image, settings and TLS, with what makes it a replica, without the
/// database's own first scripts.
pub fn spec(app: &App, s: &Service, id: &str, m: &Machine, password: &str, cert: Option<&Mounted>) -> anyhow::Result<Replica> {
    spec_of(s.database(), &creds(app, s), &s.slug, id, &m.path(&format!("services/{}", s.id)), password, cert)
}

fn spec_of(cfg: &Value, c: &Creds, slug: &str, id: &str, dir: &str, password: &str, cert: Option<&Mounted>) -> anyhow::Result<Replica> {
    let kind = c.engine.as_str();
    let p = plan::plan(cfg, c, dir, cert)?;
    let init = format!("{dir}/initdb");
    let mut files: Vec<File> = p.files.into_iter().filter(|f| !f.path.starts_with(&format!("{init}/"))).collect();
    let mut binds: Vec<String> = p.binds.into_iter().filter(|b| !b.starts_with(&format!("{init}:"))).collect();
    let mut env = p.env;
    let program = match kind {
        "mysql" => Some("mysqld"),
        "mariadb" => Some("mariadbd"),
        "mongodb" => Some("mongod"),
        _ => None,
    };
    let base = p.cmd.unwrap_or_else(|| program.map(str::to_owned).into_iter().collect());
    let number = 1000 + id.parse::<i64>().ok().filter(|n| *n != 0).unwrap_or(1);
    let mut check = p.healthcheck;
    let cmd = match kind {
        "redis" | "valkey" => {
            let port = engine(kind).map_or(6379, |e| e.port).to_string();
            let mut out = base;
            out.extend(args(["--replicaof", slug, &port, "--masterauth", &c.password, "--replica-read-only", "yes"]));
            if p.tls {
                out.extend(args(["--tls-replication", "yes"]));
            }
            out
        }
        "mysql" | "mariadb" => {
            let own = format!("{dir}/replica-{id}-init");
            let script = if kind == "mysql" { MYSQL } else { MARIADB };
            files.push(File { path: format!("{own}/serve-replica.sh"), content: script.replace("/SERVE_DATA", &p.data_path), mode: 0o755 });
            binds.push(format!("{own}:/docker-entrypoint-initdb.d:ro"));
            for (key, value) in [("PRIMARY_HOST", slug), ("REPLICA_PASSWORD", short(password)), ("REPLICA_SSL", if p.tls { "1" } else { "0" })] {
                env.insert(key.into(), value.into());
            }
            let id = format!("--server-id={number}");
            let more = if kind == "mysql" {
                args([&id, "--read-only=ON", "--gtid-mode=ON", "--enforce-gtid-consistency=ON", "--relay-log=relay-bin"])
            } else {
                // Its own health login comes from the database's copy with another password.
                check = args(["CMD-SHELL", &format!("MYSQL_PWD={} mariadb-admin ping -h 127.0.0.1 -uroot --silent", sh(&c.password))]);
                args([&id, "--read-only=ON", "--log-bin=mysql-bin", "--binlog-format=ROW", "--relay-log=relay-bin"])
            };
            retried(&p.data_path, [base, more].concat())
        }
        "mongodb" => {
            // Users come with the copy.
            for key in ["USERNAME", "PASSWORD"] {
                env.shift_remove(&format!("MONGO_INITDB_ROOT_{key}"));
            }
            env.shift_remove("MONGO_INITDB_DATABASE");
            base
        }
        _ => bail!("This database has no read replicas."),
    };
    Ok(Replica { image: p.image, env, cmd, healthcheck: check, binds, files, data_path: p.data_path, public_port: p.public_port })
}

/// Before the image's first program: a data folder whose copy never finished is emptied, so it is filled again.
fn retried(dir: &str, inner: Vec<String>) -> Vec<String> {
    let folder = COPY_ERROR.rsplit_once('/').map_or("", |(d, _)| d);
    let step = [
        format!("mkdir -p {folder} && chmod 777 {folder}"),
        format!("if [ -d {dir}/mysql ] && [ ! -f {dir}/{COPY_DONE} ]; then echo \"The last copy did not finish: starting over\"; find {dir} -mindepth 1 -delete; fi"),
        "exec \"$@\"".into(),
    ]
    .join("\n");
    let mut out = args(["sh", "-c", &step, "sh"]);
    if inner.first().is_none_or(|f| f != "sh") {
        out.push("docker-entrypoint.sh".into());
    }
    out.extend(inner);
    out
}

/// "Name: value" lines, as the MySQL client and Redis write them.
fn field<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines().filter_map(|l| l.trim().split_once(':')).find(|(k, _)| *k == name).map_or("", |(_, v)| v.trim())
}

type Follows = (&'static str, Option<i64>, Option<String>);

/// How a running replica is doing: its state, seconds behind, and what is wrong. MongoDB is asked at the
/// database, `home`.
pub async fn follows(app: &App, s: &Service, m: &Machine, name: &str, id: &str, home: Option<&Machine>) -> Follows {
    const COPYING: Follows = ("copying", None, None);
    let c = creds(app, s);
    let ask = async |d: &bollard::Docker, container: &str, command: String| container::run(d, container, &command, "", &c.password, 20).await.ok();
    match c.engine.as_str() {
        "mysql" | "mariadb" => {
            let said = ask(&m.docker, name, format!("{} -h 127.0.0.1 -e 'SHOW REPLICA STATUS'", my_client(&c, true))).await.unwrap_or_default();
            if said.is_empty() {
                let why = ask(&m.docker, name, format!("cat {COPY_ERROR} 2>/dev/null")).await.filter(|w| !w.is_empty());
                return why.map_or(COPYING, |w| ("failed", None, Some(format!("{w} Trying again."))));
            }
            let either = |a: &str, b: &str| [a, b].iter().map(|n| field(&said, n)).find(|v| !v.is_empty()).unwrap_or_default().to_owned();
            let (io, apply) = (either("Replica_IO_Running", "Slave_IO_Running"), either("Replica_SQL_Running", "Slave_SQL_Running"));
            let error = Some(either("Last_IO_Error", "Last_SQL_Error")).filter(|e| !e.is_empty());
            match (io.as_str(), apply.as_str()) {
                ("Yes", "Yes") => ("following", Some(either("Seconds_Behind_Source", "Seconds_Behind_Master").parse().unwrap_or(0)), None),
                ("Connecting", "Yes") => ("copying", None, error),
                _ => ("failed", None, error.or_else(|| Some("Replication stopped.".into()))),
            }
        }
        "redis" | "valkey" => {
            let tls = Creds { tls: s.database()["tls"]["enabled"] == true, ..c.clone() };
            let Some(said) = ask(&m.docker, name, format!("{} INFO replication", tls.redis())).await else { return COPYING };
            if field(&said, "master_link_status") != "up" || field(&said, "master_sync_in_progress") == "1" {
                return COPYING;
            }
            let same = field(&said, "slave_read_repl_offset") == field(&said, "master_repl_offset");
            ("following", Some(if same { 0 } else { field(&said, "master_last_io_seconds_ago").parse().unwrap_or(0) }), None)
        }
        "mongodb" => {
            let gone: Follows = ("failed", None, Some("The database is not running.".into()));
            let Some(home) = home else { return gone };
            let Ok(database) = container::of(&home.docker, s).await else { return gone };
            let me = json!(member(&replica_host(s, Some(id))));
            let script = format!(
                r#"
let s;
try {{ s = db.adminCommand({{ replSetGetStatus: 1 }}); }} catch (e) {{ s = {{}}; }}
const me = (s.members || []).find((m) => m.name === {me});
const primary = (s.members || []).find((m) => m.stateStr === "PRIMARY");
print(JSON.stringify(me ? {{ state: me.stateStr, lag: primary && me.optimeDate ? Math.max(0, Math.round((primary.optimeDate - me.optimeDate) / 1000)) : null, error: me.lastHeartbeatMessage || null }} : null));"#
            );
            let said = ask(&home.docker, &database, mongo_script(&c, &script)).await.unwrap_or_default();
            let info: Value = said.lines().last().and_then(|l| serde_json::from_str(l).ok()).unwrap_or_default();
            match info["state"].as_str() {
                None | Some("STARTUP" | "STARTUP2" | "RECOVERING") => COPYING,
                Some("SECONDARY") => ("following", Some(info["lag"].as_i64().unwrap_or(0)), None),
                Some(state) => {
                    let why = info["error"].as_str().filter(|e| !e.is_empty()).map_or_else(|| format!("The replica set reports it as {}.", state.to_lowercase()), str::to_owned);
                    ("failed", None, Some(why))
                }
            }
        }
        _ => COPYING,
    }
}

/// MongoDB: takes a replica out of the set. The others keep nothing for theirs.
pub async fn forget(app: &App, m: &Machine, s: &Service, id: &str) -> anyhow::Result<()> {
    if s.database()["engine"] != "mongodb" {
        return Ok(());
    }
    let who = json!(member(&replica_host(s, Some(id))));
    let script = format!(
        "let conf;
try {{ conf = db.adminCommand({{ replSetGetConfig: 1 }}).config; }} catch (e) {{ conf = null; }}
if (conf && conf.members.some((m) => m.host === {who})) {{
  conf.members = conf.members.filter((m) => m.host !== {who});
  conf.version++;
  const res = db.adminCommand({{ replSetReconfig: conf }});
  if (!res.ok) throw new Error(res.errmsg);
}}"
    );
    mongo(app, &m.docker, s, &script, "Could not remove the replica from the replica set", 60).await.map(drop)
}

/// MySQL: a replica that becomes the database stops being read-only for good, while it still runs.
pub async fn release(app: &App, m: &Machine, s: &Service, name: &str) -> anyhow::Result<()> {
    let c = creds(app, s);
    let command = format!("{} -h 127.0.0.1 -e {}", my_client(&c, false), sh("STOP REPLICA; RESET PERSIST IF EXISTS super_read_only;"));
    container::run(&m.docker, name, &command, "Could not stop the replica", &c.password, 60).await.map(drop)
}

/// Whether a text is one of MySQL's settings for the old sign-in plugin.
pub fn native_password_on(config: &str) -> bool {
    static ON: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?im)^\s*(--)?mysql[-_]native[-_]password(\s*=\s*(on|1|true|force|force_plus_permanent))?\s*$").expect("the pattern is valid"));
    ON.is_match(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containers_of_replicas() {
        let get = |cfg: Value| {
            let c = Creds { engine: cfg["engine"].as_str().unwrap().into(), username: "app".into(), password: "pw".into(), database: "app".into(), ..Creds::default() };
            spec_of(&cfg, &c, "db-1", "2", "/s", &"x".repeat(48), None).unwrap()
        };
        let my = get(json!({ "engine": "mysql", "version": "9.7", "dataMountPath": "/d", "initScripts": [{ "name": "a.sql", "content": "" }] }));
        assert!(my.cmd[2].contains("[ -d /d/mysql ] && [ ! -f /d/.serve-replica-ready ]") && my.cmd[4..7] == args(["docker-entrypoint.sh", "mysqld", "--server-id=1002"]));
        assert_eq!((my.env["REPLICA_PASSWORD"].len(), my.binds.len(), my.files.len()), (32, 1, 1));
        assert!(my.files[0].content.contains("touch /d/.serve-replica-ready") && !my.files[0].content.contains("SERVE_DATA"));
        let redis = get(json!({ "engine": "redis", "version": "8", "tls": { "enabled": true } }));
        assert!(redis.cmd.join(" ").ends_with("--replicaof db-1 6379 --masterauth pw --replica-read-only yes --tls-replication yes"));
        let mongo = get(json!({ "engine": "mongodb", "version": "8", "replica": { "primed": true } }));
        assert!(mongo.env.keys().eq(["SERVE_MONGO_KEY"]) && mongo.cmd[0] == "sh");
        assert_eq!(field("  A_B: x: y \nC:1", "A_B"), "x: y");
        assert!(native_password_on("[mysqld]\n mysql-native-password=ON") && !native_password_on("#mysql-native-password=ON"));
    }
}
