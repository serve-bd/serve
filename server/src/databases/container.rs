//! Commands in a database's own container.

use std::time::Duration;

use anyhow::bail;
use bollard::Docker;
use serde_json::Value;

use super::commands::Creds;
use crate::{
    App,
    dashboard::Service,
    databases::engines::sh,
    docker::{
        self,
        exec::{self, How},
        label,
    },
};

/// The container of a database, known by Serve's label too: a dump, a restore or a password must never reach
/// another one that took the name while the database was made anew.
pub async fn of(d: &Docker, s: &Service) -> anyhow::Result<String> {
    let Some(info) = docker::found(d.inspect_container(&s.slug, None).await)? else { bail!("The container of {} is not there. Deploy it first.", s.name) };
    let owner = info.config.and_then(|c| c.labels).and_then(|mut l| l.remove(label::SERVICE));
    if owner.as_ref() != Some(&s.id) {
        bail!("The container named {} does not belong to {}.", s.slug, s.name);
    }
    Ok(info.id.unwrap_or_default())
}

pub fn creds(app: &App, s: &Service) -> Creds {
    Creds::of(s.database(), &app.cipher)
}

/// The last two lines of what a command said, without the password.
pub fn said(text: &str, password: &str) -> String {
    let text = if password.is_empty() { text.to_owned() } else { text.replace(password, "***") };
    let lines: Vec<&str> = text.trim().lines().collect();
    lines[lines.len().saturating_sub(2)..].join(" ")
}

/// Runs a command in a container: what it printed, or `what` with what it said.
pub async fn run(d: &Docker, container: &str, command: &str, what: &str, password: &str, seconds: u64) -> anyhow::Result<String> {
    let how = How { limit: Some(Duration::from_secs(seconds)), long: command.len() > 100_000, ..How::default() };
    let out = exec::run_with(d, container, command, how).await?;
    if out.code != 0 {
        bail!("{what}: {}", said(&out.text, password));
    }
    Ok(out.text.trim().to_owned())
}

/// SQL in PostgreSQL's own database, as the main user.
pub async fn pg_sql(app: &App, d: &Docker, s: &Service, sql: &str, what: &str) -> anyhow::Result<String> {
    let c = creds(app, s);
    let packed = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, sql);
    let command =
        format!("set -e; export PGPASSWORD={}; printf '%s' '{packed}' | base64 -d | psql -X -v ON_ERROR_STOP=1 -q -At -U {} -d postgres", sh(&c.password), sh(&c.username));
    run(d, &of(d, s).await?, &command, what, &c.password, 60).await
}

/// SQL as root of MySQL or MariaDB. `names`: each value on a line with its name.
pub async fn my_sql(app: &App, d: &Docker, s: &Service, sql: &str, what: &str, names: bool) -> anyhow::Result<String> {
    let c = creds(app, s);
    let command = format!("{} -e {}", my_client(&c, names), sh(sql));
    run(d, &of(d, s).await?, &command, what, &c.password, 60).await
}

pub fn my_client(c: &Creds, names: bool) -> String {
    let bin = if c.engine == "mariadb" { "mariadb" } else { "mysql" };
    format!("MYSQL_PWD={} {bin} -uroot {}", sh(&c.password), if names { "-E" } else { "-N -B" })
}

pub fn mongo_script(c: &Creds, script: &str) -> String {
    format!("mongosh --quiet{} -u {} -p {} --authenticationDatabase admin --eval {}", c.mongosh_tls(), sh(&c.username), sh(&c.password), sh(script))
}

pub async fn mongo(app: &App, d: &Docker, s: &Service, script: &str, what: &str, seconds: u64) -> anyhow::Result<String> {
    let c = creds(app, s);
    run(d, &of(d, s).await?, &mongo_script(&c, script), what, &c.password, seconds).await
}

/// A text for a SQL statement of MySQL, in quotes.
pub fn my_text(v: &str) -> String {
    format!("'{}'", v.replace('\\', r"\\").replace('\'', "''"))
}

/// The command that changes a database's password, run with the current one. None: it is read at each start.
pub fn change_password(cfg: &Value, now: &Creds, next: &str) -> Option<String> {
    use super::commands::{pg_ident, pg_name};
    let user = cfg["username"].as_str().unwrap_or_default();
    let text = |v: &str| format!("'{}'", v.replace('\'', "''"));
    Some(match now.engine.as_str() {
        "postgres" => format!(
            "PGPASSWORD={} psql -X -v ON_ERROR_STOP=1 -h 127.0.0.1 -U {} -d {} -c {}",
            sh(&now.password),
            sh(user),
            sh(&pg_name(&now.database)),
            sh(&format!("ALTER USER {} WITH PASSWORD {}", pg_ident(user), text(next)))
        ),
        engine @ ("mysql" | "mariadb") => {
            let mut all = vec![format!("'root'@'%' IDENTIFIED BY {}", text(next)), format!("'root'@'localhost' IDENTIFIED BY {}", text(next))];
            if user != "root" {
                all.push(format!("{}@'%' IDENTIFIED BY {}", text(user), text(next)));
            }
            let all: Vec<String> = all.into_iter().map(|a| format!("ALTER USER IF EXISTS {a}")).chain(["FLUSH PRIVILEGES".into()]).collect();
            format!("MYSQL_PWD={} {engine} -uroot -e {}", sh(&now.password), sh(&all.join("; ")))
        }
        "mongodb" => format!(
            "mongosh --quiet{} -u {} -p {} --authenticationDatabase admin admin --eval {}",
            now.mongosh_tls(),
            sh(user),
            sh(&now.password),
            sh(&format!("db.changeUserPassword({}, {})", Value::from(user), Value::from(next)))
        ),
        // On standard input: `ps` shows a command line.
        "redis" | "valkey" => format!("printf '%s' {} | {} -x CONFIG SET requirepass | grep -q OK", sh(next), now.redis()),
        "influxdb" => now.influx_password(next),
        _ => return None,
    })
}
