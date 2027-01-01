//! Logins of a database server beside the main one.

use std::collections::BTreeSet;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Serialize;
use serde_json::json;

use super::{
    commands::{Creds, ch_ident, my_ident, pg_ident, pg_name},
    container,
};
use crate::{App, dashboard::Service, databases::engines::sh};

/// Engines with logins to manage.
pub fn has_users(engine: &str) -> bool {
    matches!(engine, "postgres" | "mysql" | "mariadb" | "mongodb" | "clickhouse")
}

/// Safe as a name everywhere, and short enough for MySQL.
pub fn is_name(name: &str) -> bool {
    name.len() <= 32 && name.starts_with(|c: char| c.is_ascii_lowercase()) && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A login of the engine itself, or of Serve.
pub fn is_system(engine: &str, name: &str) -> bool {
    match engine {
        "postgres" => name.starts_with("pg_") || matches!(name, "postgres" | "serve_pooler" | "serve_replicator"),
        "mysql" => name.starts_with("mysql.") || matches!(name, "root" | "healthcheck"),
        "mariadb" => name.starts_with("mysql.") || matches!(name, "root" | "mariadb.sys" | "healthcheck"),
        "mongodb" => name == "__system",
        "clickhouse" => name == "default",
        _ => false,
    }
}

/// Databases of the engine itself. PostgreSQL's "postgres" is one, its templates are never listed.
fn is_system_database(engine: &str, name: &str) -> bool {
    match engine {
        "postgres" => name == "postgres",
        "mysql" | "mariadb" => matches!(name, "information_schema" | "mysql" | "performance_schema" | "sys"),
        "mongodb" => matches!(name, "admin" | "local" | "config"),
        _ => matches!(name, "system" | "INFORMATION_SCHEMA" | "information_schema"),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Listing {
    pub users: Vec<String>,
    pub databases: Vec<String>,
}

pub fn parsed(engine: &str, output: &str) -> Listing {
    let (mut users, mut databases) = (BTreeSet::new(), BTreeSet::new());
    for line in output.lines() {
        match line.split_once('\t').filter(|(_, v)| !v.is_empty()) {
            Some(("SERVE_USER", name)) => drop(users.insert(name.to_owned())),
            Some(("SERVE_DB", name)) if !is_system_database(engine, name) => drop(databases.insert(name.to_owned())),
            _ => {}
        }
    }
    Listing { users: users.into_iter().collect(), databases: databases.into_iter().collect() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Owner,
}

impl Access {
    pub fn of(name: &str) -> Option<Self> {
        match name {
            "read" => Some(Self::Read),
            "readwrite" => Some(Self::Write),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }

    fn pick<T>(self, read: T, write: T, owner: T) -> T {
        match self {
            Self::Read => read,
            Self::Write => write,
            Self::Owner => owner,
        }
    }
}

const SAFE: &str = "set -e\n(set -o pipefail) 2>/dev/null && set -o pipefail";

fn text(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

/// SQL on a pipe, packed: a here-document could be ended by a line of it.
fn piped(sql: &str) -> String {
    format!("printf '%s' '{}' | base64 -d", STANDARD.encode(sql))
}

/// The commands for the logins of a server, run in its container. A name was looked at with `is_name`.
pub struct Users<'a>(pub &'a Creds);

impl Users<'_> {
    fn engine(&self) -> &str {
        &self.0.engine
    }

    fn pg_head(&self) -> String {
        format!("{SAFE}\nexport PGPASSWORD={}", sh(&self.0.password))
    }

    fn pg(&self, database: &str, sql: &str) -> String {
        format!("{} | psql -X -v ON_ERROR_STOP=1 -q -o /dev/null -U {} -d {}", piped(sql), sh(&self.0.username), sh(&pg_name(database)))
    }

    /// Takes all a login may do in every database.
    fn pg_revoke(&self, name: &str) -> String {
        let (user, main) = (sh(&self.0.username), sh(&pg_name(&self.0.database)));
        let sql = format!("REASSIGN OWNED BY {0} TO {1};\nDROP OWNED BY {0};", pg_ident(name), pg_ident(&self.0.username));
        // Names in quotes for the connection: one may hold a space, a quote or a backslash.
        format!(
            r#"psql -X -At -U {user} -d {main} -c "SELECT datname FROM pg_database WHERE datallowconn AND NOT datistemplate" | while IFS= read -r d; do c=$(printf '%s' "$d" | sed {}); {} | psql -X -v ON_ERROR_STOP=1 -q -o /dev/null -U {user} -d "dbname='$c'"; done"#,
            sh(r"s/[\\']/\\&/g"),
            piped(&sql)
        )
    }

    fn pg_grant(&self, name: &str, access: Access, database: &str) -> String {
        let (tables, sequences, schema, whole) = access.pick(
            ("SELECT", "SELECT", "USAGE", "CONNECT"),
            ("SELECT, INSERT, UPDATE, DELETE", "USAGE, SELECT, UPDATE", "USAGE", "CONNECT, TEMPORARY"),
            ("ALL", "ALL", "USAGE, CREATE", "ALL"),
        );
        let (role, owner) = (text(name), text(&self.0.username));
        let routines = if access == Access::Read { String::new() } else { format!("EXECUTE format('GRANT EXECUTE ON ALL ROUTINES IN SCHEMA %I TO %I', s, {role});") };
        self.pg(
            database,
            &format!(
                r"GRANT {whole} ON DATABASE {} TO {};
DO $serve$
DECLARE s text;
BEGIN
  FOR s IN SELECT nspname FROM pg_namespace WHERE nspname NOT LIKE 'pg\_%' AND nspname <> 'information_schema' LOOP
    EXECUTE format('GRANT {schema} ON SCHEMA %I TO %I', s, {role});
    EXECUTE format('GRANT {tables} ON ALL TABLES IN SCHEMA %I TO %I', s, {role});
    EXECUTE format('GRANT {sequences} ON ALL SEQUENCES IN SCHEMA %I TO %I', s, {role});
    {routines}
    -- Tables the main user makes later are covered too.
    EXECUTE format('ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA %I GRANT {tables} ON TABLES TO %I', {owner}, s, {role});
    EXECUTE format('ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA %I GRANT {sequences} ON SEQUENCES TO %I', {owner}, s, {role});
  END LOOP;
END
$serve$;",
                pg_ident(database),
                pg_ident(name)
            ),
        )
    }

    fn my(&self, sql: &str) -> String {
        format!("{SAFE}\nexport MYSQL_PWD={}\n{} | {} -uroot", sh(&self.0.password), piped(sql), self.engine())
    }

    fn my_grants(name: &str, access: Access, databases: &[String]) -> String {
        let rights = access.pick("SELECT, SHOW VIEW", "SELECT, INSERT, UPDATE, DELETE, SHOW VIEW, EXECUTE, CREATE TEMPORARY TABLES, LOCK TABLES", "ALL PRIVILEGES");
        databases.iter().map(|d| format!("GRANT {rights} ON {}.* TO '{name}'@'%';\n", my_ident(d))).collect()
    }

    fn mongo(&self, script: &str) -> String {
        let c = self.0;
        let script = format!("const a = db.getSiblingDB(\"admin\"); {script}");
        format!("mongosh --quiet{} -u {} -p {} --authenticationDatabase admin admin --eval {}", c.mongosh_tls(), sh(&c.username), sh(&c.password), sh(&script))
    }

    fn mongo_roles(access: Access, databases: &[String]) -> String {
        // In the order of the server's own documentation.
        databases.iter().map(|d| format!("{{\"role\":\"{}\",\"db\":{}}}", access.pick("read", "readWrite", "dbOwner"), json!(d))).collect::<Vec<_>>().join(",")
    }

    fn ch(&self, sql: &str) -> String {
        format!("{SAFE}\n{} | {} --multiquery", piped(sql), self.0.clickhouse("default"))
    }

    fn ch_text(v: &str) -> String {
        format!("'{}'", v.replace('\\', r"\\").replace('\'', r"\'"))
    }

    fn ch_grants(name: &str, access: Access, databases: &[String]) -> String {
        let rights = access.pick("SELECT, SHOW, dictGet", "SELECT, INSERT, ALTER UPDATE, ALTER DELETE, SHOW, dictGet", "ALL");
        databases.iter().map(|d| format!("\nGRANT {rights} ON {}.* TO {name};", ch_ident(d))).collect()
    }

    /// Prints a line for each login and database.
    pub fn list(&self) -> String {
        match self.engine() {
            "postgres" => format!(
                "{}\npsql -X -At -U {} -d {} -c \"SELECT 'SERVE_DB' || chr(9) || datname FROM pg_database WHERE datallowconn AND NOT datistemplate UNION ALL SELECT 'SERVE_USER' || chr(9) || rolname FROM pg_roles WHERE rolcanlogin\"",
                self.pg_head(),
                sh(&self.0.username),
                sh(&pg_name(&self.0.database))
            ),
            "mongodb" => self.mongo(r#"db.adminCommand({ listDatabases: 1, nameOnly: true }).databases.forEach((d) => print("SERVE_DB\t" + d.name)); a.runCommand({ usersInfo: 1 }).users.forEach((u) => print("SERVE_USER\t" + u.user));"#),
            "clickhouse" => format!(
                "{SAFE}\n{} -q {}",
                self.0.clickhouse("default"),
                sh("SELECT concat('SERVE_DB', char(9), name) FROM system.databases UNION ALL SELECT concat('SERVE_USER', char(9), name) FROM system.users FORMAT TSVRaw")
            ),
            cli => format!(
                "{SAFE}\nexport MYSQL_PWD={}\n{cli} -uroot -N -B -r -e \"SELECT CONCAT('SERVE_DB', CHAR(9), schema_name) FROM information_schema.schemata UNION ALL SELECT CONCAT('SERVE_USER', CHAR(9), user) FROM mysql.user WHERE host = '%'\"",
                sh(&self.0.password)
            ),
        }
    }

    fn pg_grants(&self, name: &str, access: Access, databases: &[String]) -> String {
        databases.iter().map(|d| format!("\n{}", self.pg_grant(name, access, d))).collect()
    }

    pub fn create(&self, name: &str, password: &str, access: Access, databases: &[String]) -> String {
        match self.engine() {
            "postgres" => format!(
                "{}\n{}{}",
                self.pg_head(),
                self.pg(&self.0.database, &format!("CREATE ROLE {} LOGIN PASSWORD {};", pg_ident(name), text(password))),
                self.pg_grants(name, access, databases)
            ),
            "mongodb" => self.mongo(&format!("a.createUser({{ user: {}, pwd: {}, roles: [{}] }});", json!(name), json!(password), Self::mongo_roles(access, databases))),
            "clickhouse" => self.ch(&format!("CREATE USER {name} IDENTIFIED WITH sha256_password BY {};{}", Self::ch_text(password), Self::ch_grants(name, access, databases))),
            _ => self.my(&format!("CREATE USER '{name}'@'%' IDENTIFIED BY {};\n{}FLUSH PRIVILEGES;", text(password), Self::my_grants(name, access, databases))),
        }
    }

    pub fn set_password(&self, name: &str, password: &str) -> String {
        match self.engine() {
            "postgres" => format!("{}\n{}", self.pg_head(), self.pg(&self.0.database, &format!("ALTER ROLE {} PASSWORD {};", pg_ident(name), text(password)))),
            "mongodb" => self.mongo(&format!("a.changeUserPassword({}, {});", json!(name), json!(password))),
            "clickhouse" => self.ch(&format!("ALTER USER {name} IDENTIFIED WITH sha256_password BY {};", Self::ch_text(password))),
            _ => self.my(&format!("ALTER USER '{name}'@'%' IDENTIFIED BY {};\nFLUSH PRIVILEGES;", text(password))),
        }
    }

    pub fn set_access(&self, name: &str, access: Access, databases: &[String]) -> String {
        match self.engine() {
            "postgres" => format!("{}\n{}{}", self.pg_head(), self.pg_revoke(name), self.pg_grants(name, access, databases)),
            "mongodb" => self.mongo(&format!("a.updateUser({}, {{ roles: [{}] }});", json!(name), Self::mongo_roles(access, databases))),
            "clickhouse" => self.ch(&format!("REVOKE ALL ON *.* FROM {name};{}", Self::ch_grants(name, access, databases))),
            _ => self.my(&format!("REVOKE ALL PRIVILEGES, GRANT OPTION FROM '{name}'@'%';\n{}FLUSH PRIVILEGES;", Self::my_grants(name, access, databases))),
        }
    }

    pub fn remove(&self, name: &str) -> String {
        match self.engine() {
            "postgres" => format!(
                "{}\n{}\n{}\n{}",
                self.pg_head(),
                self.pg(&self.0.database, &format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = {};", text(name))),
                self.pg_revoke(name),
                self.pg(&self.0.database, &format!("DROP ROLE IF EXISTS {};", pg_ident(name)))
            ),
            "mongodb" => self.mongo(&format!("a.dropUser({});", json!(name))),
            "clickhouse" => self.ch(&format!("DROP USER IF EXISTS {name};")),
            _ => self.my(&format!("DROP USER IF EXISTS '{name}'@'%';\nFLUSH PRIVILEGES;")),
        }
    }
}

/// The logins and databases of the server in a container.
pub async fn listed(d: &bollard::Docker, id: &str, c: &Creds, what: &str) -> anyhow::Result<Listing> {
    let out = container::run(d, id, &Users(c).list(), what, &c.password, 60).await?;
    Ok(parsed(&c.engine, &out))
}

/// The databases of a service's server, without the engine's own. Empty where it has none to list.
pub async fn databases(app: &App, s: &Service) -> anyhow::Result<Vec<String>> {
    let c = container::creds(app, s);
    if !has_users(&c.engine) {
        return Ok(Vec::new());
    }
    let m = app.machine(&s.server_id).await?;
    Ok(listed(&m.docker, &container::of(&m.docker, s).await?, &c, "Could not list the databases").await?.databases)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn the_same_commands_as_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/sql-filter.json")).unwrap();
        for c in cases.iter().filter(|c| c["kind"] == "users") {
            let engine = c["engine"].as_str().unwrap();
            let creds = Creds { engine: engine.into(), username: "app".into(), password: "pa'ss".into(), database: "sh'op".into(), tls: c["tls"] == true, ..Creds::default() };
            let u = Users(&creds);
            assert_eq!(u.list(), c["list"].as_str().unwrap(), "{engine}");
            for (i, access) in [Access::Read, Access::Write, Access::Owner].into_iter().enumerate() {
                assert_eq!(u.create("joe", "p'w\\x", access, &["sh'op".into(), "o`t\"her".into()]), c["create"][i].as_str().unwrap(), "{engine}");
                assert_eq!(u.set_access("joe", access, &["one".into()]), c["access"][i].as_str().unwrap(), "{engine}");
            }
            assert_eq!(u.set_password("joe", "p'w\\x"), c["password"].as_str().unwrap());
            assert_eq!(u.remove("joe"), c["remove"].as_str().unwrap());
        }
        let l = parsed("postgres", "SERVE_DB\tb\nSERVE_DB\tpostgres\nSERVE_USER\tx\nother\nSERVE_DB\ta\r\n");
        assert_eq!((l.users, l.databases), (vec!["x".to_owned()], vec!["a".to_owned(), "b".to_owned()]));
        assert!(is_name("a_1") && !is_name("1a") && !is_name("a-b") && !is_name(""));
    }
}
