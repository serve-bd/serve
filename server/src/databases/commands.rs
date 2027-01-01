//! What runs inside a database's container: dumps, restores, and lists of databases.

use std::fmt::Write;

use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    common::crypto::Cipher,
    databases::engines::{needs_tls, sh},
    variables::vars::INFLUX_ORG,
};

/// MySQL's tables with users and their rights.
pub const ACCOUNT_TABLES: [&str; 11] =
    ["user", "global_priv", "db", "tables_priv", "columns_priv", "procs_priv", "proxies_priv", "global_grants", "default_roles", "role_edges", "roles_mapping"];

/// The login of a database, for tools in its container.
#[derive(Debug, Clone, Default)]
pub struct Creds {
    pub engine: String,
    pub username: String,
    pub password: String,
    pub database: String,
    /// Tools have to use TLS as well.
    pub tls: bool,
    /// InfluxDB: may do everything.
    pub token: String,
    /// InfluxDB: whose data it is; Serve's own when it is not said.
    pub org: Option<String>,
}

/// A command and the end of its file's name.
pub type Dump = (String, &'static str);

/// Where a database and its `=` are read as a name, never as options.
pub fn pg_name(database: &str) -> String {
    format!("dbname='{}'", database.replace('\\', r"\\").replace('\'', r"\'"))
}

/// psql's way to another database, with the same user and host.
pub fn pg_connect(database: &str) -> String {
    format!("\\connect -reuse-previous=on \"{}\"", pg_name(database).replace('"', "\"\""))
}

pub fn pg_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn my_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

pub fn ch_ident(name: &str) -> String {
    format!("`{}`", name.replace('\\', r"\\").replace('`', r"\`"))
}

/// ClickHouse's own quoting of a table's name.
const CH_QUOTED: &str = r"concat('`', replaceAll(replaceAll(name, '\\', '\\\\'), '`', '\\`'), '`')";

/// Lines as a script.
fn script(lines: &[String]) -> String {
    lines.join("\n")
}

fn strings<const N: usize>(lines: [&str; N]) -> Vec<String> {
    lines.map(str::to_owned).into()
}

impl Creds {
    pub fn of(cfg: &Value, cipher: &Cipher) -> Self {
        let text = |key: &str| cfg[key].as_str().unwrap_or_default().to_owned();
        let open = |key: &str| cfg[key].as_str().and_then(|v| cipher.decrypt(v)).unwrap_or_default();
        Self { engine: text("engine"), username: text("username"), password: open("password"), database: text("database"), tls: needs_tls(cfg), token: open("token"), org: None }
    }

    fn is(&self, engine: &str) -> bool {
        self.engine == engine
    }

    /// redis-cli or valkey-cli, its password in the environment: `ps` shows a command line.
    pub fn redis(&self) -> String {
        let (secret, bin) = (sh(&self.password), if self.is("valkey") { "valkey-cli" } else { "redis-cli" });
        format!("REDISCLI_AUTH={secret} VALKEYCLI_AUTH={secret} {bin} --no-auth-warning{}", if self.tls { " --tls --insecure" } else { "" })
    }

    pub fn clickhouse(&self, database: &str) -> String {
        format!("CLICKHOUSE_PASSWORD={} clickhouse-client -u {} -d {}", sh(&self.password), sh(&self.username), sh(database))
    }

    pub fn mongosh_tls(&self) -> &'static str {
        if self.tls { " --tls --tlsAllowInvalidCertificates" } else { "" }
    }

    /// mongodump and mongorestore name the same options otherwise.
    pub fn mongo_tools_tls(&self) -> &'static str {
        if self.tls { " --ssl --sslAllowInvalidCertificates --sslAllowInvalidHostnames" } else { "" }
    }

    fn mongo_login(&self) -> String {
        format!("-u {} -p {} --authenticationDatabase admin", sh(&self.username), sh(&self.password))
    }

    fn influx(&self) -> String {
        let (scheme, skip) = if self.tls { ("https", " INFLUX_SKIP_VERIFY=true") } else { ("http", "") };
        format!("INFLUX_HOST={scheme}://127.0.0.1:8086{skip} INFLUX_CONFIGS_PATH=/tmp/.serve-influx INFLUX_TOKEN={}", sh(&self.token))
    }

    fn influx_intro(&self) -> Vec<String> {
        vec!["set -e".into(), "d=$(mktemp -d)".into(), r#"trap 'rm -rf "$d"' EXIT"#.into(), format!("export {}", self.influx())]
    }

    /// Writes a dump to stdout.
    pub fn backup(&self) -> Dump {
        let (user, secret, database) = (sh(&self.username), sh(&self.password), sh(&self.database));
        match self.engine.as_str() {
            "postgres" => (format!("PGPASSWORD={secret} pg_dump -U {user} -d {} -Fc", sh(&pg_name(&self.database))), "dump"),
            "mysql" => (format!("MYSQL_PWD={secret} mysqldump -uroot --single-transaction --set-gtid-purged=OFF --routines --triggers --databases {database}"), "sql.gz"),
            "mariadb" => (format!("MYSQL_PWD={secret} mariadb-dump -uroot --single-transaction --routines --triggers --databases {database}"), "sql.gz"),
            "mongodb" => (format!("mongodump --quiet{} --archive --gzip {}", self.mongo_tools_tls(), self.mongo_login()), "archive.gz"),
            "redis" | "valkey" => {
                let file = "/tmp/serve-backup.rdb";
                (format!("{} --rdb {file} >/dev/null && cat {file} && rm -f {file}", self.redis()), "rdb")
            }
            "influxdb" => (script(&[self.influx_intro(), strings([r#"influx backup "$d" >&2"#, r#"tar -C "$d" -cf - ."#])].concat()), "influx.tar"),
            _ => (self.clickhouse_backup(&self.database), "sql.gz"),
        }
    }

    /// A dump of several databases, each restored as one of its own. `users`: with the server's logins. None: this
    /// engine has one database.
    pub fn backup_databases(&self, databases: &[String], users: bool) -> Option<Dump> {
        let (user, secret) = (sh(&self.username), sh(&self.password));
        let list = || databases.iter().map(|d| sh(d)).collect::<Vec<_>>().join(" ");
        Some(match self.engine.as_str() {
            "postgres" => {
                let roles = if users { format!("pg_dumpall -U {user} -l {} --roles-only; ", sh(&self.database)) } else { String::new() };
                let rights = if users { "" } else { " --no-privileges" };
                let each: Vec<String> = databases
                    .iter()
                    .map(|d| format!("printf '%s\\n' {}; pg_dump -U {user} -d {} --clean --if-exists --no-owner{rights} -Fp", sh(&pg_connect(d)), sh(&pg_name(d))))
                    .collect();
                let lines = [
                    "set -e".into(),
                    "(set -o pipefail) 2>/dev/null && set -o pipefail".into(),
                    format!("export PGPASSWORD={secret}"),
                    format!("{{ {roles}{}; }} | gzip -c", each.join("; ")),
                ];
                (script(&lines), "sql.gz")
            }
            "mysql" => {
                let more = if users { format!(" && {}", my_accounts("mysql", "mysqldump --set-gtid-purged=OFF")) } else { String::new() };
                let dump = "mysqldump -uroot --single-transaction --set-gtid-purged=OFF --routines --triggers --databases";
                (format!("export MYSQL_PWD={secret}; {dump} {}{more}", list()), "sql.gz")
            }
            "mariadb" => {
                let more = if users { format!(" && {}", my_accounts("mariadb", "mariadb-dump")) } else { String::new() };
                (format!("export MYSQL_PWD={secret}; mariadb-dump -uroot --single-transaction --routines --triggers --databases {}{more}", list()), "sql.gz")
            }
            "mongodb" => {
                let dump = format!("mongodump --quiet{} {}", self.mongo_tools_tls(), self.mongo_login());
                let mut lines = strings(["set -e", "D=$(mktemp -d)", r#"trap 'rm -rf "$D"' EXIT"#]);
                lines.extend(databases.iter().map(|d| format!(r#"{dump} --db {} --out "$D" >&2"#, sh(d))));
                lines.push(format!(r#"{dump} --db admin --archive="$D/serve-users.archive.gz" --gzip >&2 || true"#));
                lines.push(r#"tar -C "$D" -czf - ."#.into());
                (script(&lines), "dir.tar.gz")
            }
            "clickhouse" => {
                let mut lines = vec!["set -e".to_owned()];
                for d in databases {
                    let name = ch_ident(d);
                    lines.push(format!("printf '%s\\n' {} {}", sh(&format!("CREATE DATABASE IF NOT EXISTS {name};")), sh(&format!("USE {name};"))));
                    lines.push(format!("( {} )", self.clickhouse_backup(d)));
                }
                (script(&lines), "sql.gz")
            }
            _ => return None,
        })
    }

    /// Reads a dump from stdin.
    pub fn restore(&self) -> String {
        let (user, secret, database) = (sh(&self.username), sh(&self.password), sh(&self.database));
        match self.engine.as_str() {
            "postgres" => format!("PGPASSWORD={secret} pg_restore -U {user} -d {} --clean --if-exists --no-owner --no-privileges", sh(&pg_name(&self.database))),
            "mysql" => format!("MYSQL_PWD={secret} mysql -uroot {database}"),
            "mariadb" => format!("MYSQL_PWD={secret} mariadb -uroot {database}"),
            "mongodb" => format!("mongorestore{} --archive --gzip --drop --nsExclude='admin.system.*' {}", self.mongo_tools_tls(), self.mongo_login()),
            "redis" | "valkey" => self.redis_restore(),
            "influxdb" => self.influx_restore(),
            _ => self.clickhouse_restore(),
        }
    }

    /// MongoDB: a packed folder of dumps, from stdin.
    pub fn restore_folder(&self) -> String {
        script(&[
            "D=$(mktemp -d)".into(),
            r#"trap 'rm -rf "$D"' EXIT"#.into(),
            r#"tar -xzf - -C "$D" || exit 1"#.into(),
            format!(r#"mongorestore{} --drop --nsExclude='admin.system.*' {} --dir "$D""#, self.mongo_tools_tls(), self.mongo_login()),
        ])
    }

    /// MongoDB: the users and roles of a dump, without losing Serve's own account. An admin made for it restores
    /// them (nothing is dropped), sets Serve's account back, and removes itself.
    pub fn restore_users(&self, folder: bool) -> String {
        let shell = |user: &str, secret: &str| format!("mongosh --quiet{} -u {user} -p {secret} --authenticationDatabase admin", self.mongosh_tls());
        let reset = [
            r#"const a = db.getSiblingDB("admin");"#,
            r#"const roles = [{ role: "root", db: "admin" }];"#,
            "if (a.getUser(process.env.SU)) a.updateUser(process.env.SU, { pwd: process.env.SP, roles });",
            "else a.createUser({ user: process.env.SU, pwd: process.env.SP, roles });",
            "a.dropUser(process.env.T);",
        ]
        .join(" ");
        let mut lines = if folder { strings(["D=$(mktemp -d)", r#"trap 'rm -rf "$D"' EXIT"#, r#"tar -xzf - -C "$D" || exit 1"#]) } else { Vec::new() };
        lines.extend([
            format!("export SU={} SP={}", sh(&self.username), sh(&self.password)),
            "export T=serve-restore-$(head -c 8 /dev/urandom | od -An -tx1 | tr -d ' \n') TP=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')".into(),
            format!(
                r#"{} --eval 'db.getSiblingDB("admin").createUser({{ user: process.env.T, pwd: process.env.TP, roles: ["root"] }})' >/dev/null || exit 1"#,
                shell(r#""$SU""#, r#""$SP""#)
            ),
            format!(
                "mongorestore{} {} --nsInclude='admin.system.users' --nsInclude='admin.system.roles' --nsInclude='admin.system.version' -u \"$T\" -p \"$TP\" --authenticationDatabase admin; rc=$?",
                self.mongo_tools_tls(),
                if folder { r#"--archive="$D/serve-users.archive.gz" --gzip"# } else { "--archive --gzip" }
            ),
            format!("{} --eval {} >/dev/null || rc=1", shell(r#""$T""#, r#""$TP""#), sh(&reset)),
            "exit $rc".into(),
        ]);
        script(&lines)
    }

    /// An RDB file for a server that keeps an append-only file. It loads it when it starts again.
    fn redis_restore(&self) -> String {
        let cli = self.redis();
        let user = &self.engine;
        [
            format!("{cli} CONFIG SET appendonly no >/dev/null"),
            format!("{cli} CONFIG SET save \"\" >/dev/null"),
            "rm -rf /data/appendonlydir.serve && mkdir -p /data/appendonlydir.serve".into(),
            "cat > /data/appendonlydir.serve/appendonly.aof.1.base.rdb".into(),
            r"printf 'file appendonly.aof.1.base.rdb seq 1 type b\n' > /data/appendonlydir.serve/appendonly.aof.manifest".into(),
            "cp /data/appendonlydir.serve/appendonly.aof.1.base.rdb /data/dump.rdb".into(),
            "rm -rf /data/appendonlydir /data/appendonly.aof && mv /data/appendonlydir.serve /data/appendonlydir".into(),
            format!("chown -R {user} /data 2>/dev/null; echo \"Restored the dump. The database restarts to load it.\""),
        ]
        .join(" && ")
    }

    /// Drops, then each table with its rows, then views and dictionaries: made last, so that rows do not go
    /// through an old view twice. Tables that store nothing themselves (Kafka, URL) keep only their shape.
    fn clickhouse_backup(&self, database: &str) -> String {
        let of = "database = currentDatabase() AND NOT is_temporary AND name NOT LIKE '.inner%'";
        let late = "(engine = 'Dictionary' OR engine LIKE '%View')";
        let stores = "(engine LIKE '%MergeTree' OR engine IN ('Log', 'TinyLog', 'StripeLog', 'Memory'))";
        let drops = format!(
            "SELECT concat('DROP ', if(engine = 'Dictionary', 'DICTIONARY', 'TABLE'), ' IF EXISTS ', {CH_QUOTED}, ';') FROM system.tables WHERE {of} ORDER BY {late} DESC, name FORMAT TSVRaw"
        );
        let list = format!("SELECT name, {CH_QUOTED}, {stores} AND NOT {late} FROM system.tables WHERE {of} ORDER BY {late}, name FORMAT TSVRaw");
        let create = "SELECT create_table_query FROM system.tables WHERE database = currentDatabase() AND name = {n:String} FORMAT TSVRaw";
        script(&[
            "set -e".into(),
            format!("ch() {{ {} \"$@\"; }}", self.clickhouse(database)),
            format!("ch -q {}", sh(&drops)),
            format!("list=$(ch -q {})", sh(&list)),
            r#"printf '%s\n' "$list" | while IFS="$(printf '\t')" read -r name quoted rows; do"#.into(),
            r#"  [ -n "$name" ] || continue"#.into(),
            format!("  ch -q {} --param_n=\"$name\" </dev/null", sh(create)),
            r#"  echo ";""#.into(),
            format!(
                "  if [ \"$rows\" = 1 ]; then ch -q {} --param_n=\"$name\" --output_format_sql_insert_table_name=\"$quoted\" </dev/null; fi",
                sh("SELECT * FROM {n:Identifier} FORMAT SQLInsert")
            ),
            "done".into(),
        ])
    }

    /// In parts of about 16 MB: the client reads a script to its end before it runs it.
    fn clickhouse_restore(&self) -> String {
        let awk = [
            r#"BEGIN { cmd = ENVIRON["SERVE_CH"] }"#,
            "/^USE / { use = $0 }",
            r#"{ if (n == 0 && use != "" && $0 !~ /^USE /) print use | cmd; print | cmd; n += length($0) + 1 }"#,
            r"/;[ \t\r]*$/ && n >= 16777216 { if (close(cmd)) { failed = 1; exit 1 } n = 0 }",
            "END { if (failed) exit 1; if (n && close(cmd)) exit 1 }",
        ]
        .join("\n");
        format!("SERVE_CH={} awk {}", sh(&format!("{} --multiquery", self.clickhouse(&self.database))), sh(&awk))
    }

    /// Sets the password of InfluxDB's login over its API: every program on the server can read a command line.
    pub fn influx_password(&self, next: &str) -> String {
        script(&[
            format!("export {}", self.influx()),
            format!("id=$(influx user list --name {} --hide-headers | cut -f1)", sh(&self.username)),
            format!("[ -n \"$id\" ] || {{ echo {} >&2; exit 1; }}", sh(&format!("There is no user {}.", self.username))),
            format!(
                r#"printf 'header = "Authorization: Token %s"\nheader = "Content-Type: application/json"\ndata = "{{\\"password\\":\\"%s\\"}}"\n' "$INFLUX_TOKEN" {} | curl -fsS{} -K - "$INFLUX_HOST/api/v2/users/$id/password""#,
                sh(next),
                if self.tls { "k" } else { "" }
            ),
        ])
    }

    /// A backup of this same server holds the token Serve signs in with: everything comes back. One of another
    /// server would lock Serve and the apps out with its tokens, so only its buckets are restored. The buckets of
    /// before are set aside, and put back when it fails.
    fn influx_restore(&self) -> String {
        let hash = URL_SAFE.encode(Sha256::digest(&self.token));
        let mut lines = self.influx_intro();
        lines.extend([
            r#"mkdir "$d/files" && tar -xf - -C "$d/files""#.into(),
            r#"m=$(find "$d/files" -name '*.manifest' | sort | tail -n 1)"#.into(),
            r#"[ -n "$m" ] || { echo "This is not a backup made with influx backup: it has no manifest." >&2; exit 1; }"#.into(),
            r#"b=$(dirname "$m")"#.into(),
            "same=".into(),
            r#"zcat "$b"/*.bolt.gz 2>/dev/null > "$d/bolt" || true"#.into(),
            format!("grep -qaF {} \"$d/bolt\" && same=1", sh(&format!("\"token\":\"{}\"", self.token))),
            format!("if grep -qaF {} \"$d/bolt\" && influx server-config | grep -q '\"use-hashed-tokens\": *true'; then same=1; fi", sh(&format!("$influxdb2-sha256${hash}"))),
            r#"rm -f "$d/bolt""#.into(),
            r#"if [ -n "$same" ]; then"#.into(),
            r#"  influx restore --full "$b" 2>&1"#.into(),
        ]);
        if !self.password.is_empty() {
            lines.push(format!("  ( {}\n  ) || echo \"The login has the password it had when the backup was made.\"", self.influx_password(&self.password)));
        }
        let org = sh(self.org.as_deref().unwrap_or(INFLUX_ORG));
        lines.extend([
            "  exit 0".into(),
            "fi".into(),
            format!(r#"buckets() {{ influx bucket list --org {org} --hide-headers | awk -F'\t+' '$1 != "" && $2 !~ /^_/ {{ print $1 "\t" $2 }}'; }}"#),
            r"t=$(printf '\t')".into(),
            r#"buckets > "$d/old""#.into(),
            "back() {".into(),
            r#"  buckets | while IFS="$t" read -r id name; do case "$name" in "serve-old-$id") ;; *) influx bucket delete --id "$id" </dev/null >/dev/null ;; esac; done"#.into(),
            r#"  while IFS="$t" read -r id name; do influx bucket update --id "$id" --name "$name" </dev/null >/dev/null; done < "$d/old""#.into(),
            r#"  echo "The restore failed. The data of before is in place again." >&2"#.into(),
            "  exit 1".into(),
            "}".into(),
            r#"while IFS="$t" read -r id name; do influx bucket update --id "$id" --name "serve-old-$id" </dev/null >/dev/null; done < "$d/old""#.into(),
            r#"from=$(sed -n 's/^ *"organizationName": "\(.*\)",*$/\1/p' "$m" | sort -u)"#.into(),
            "set --".into(),
            format!(r#"if [ "$(printf '%s\n' "$from" | wc -l)" -eq 1 ] && [ -n "$from" ] && [ "$from" != {org} ]; then set -- --org "$from" --new-org {org}; fi"#),
            r#"influx restore "$b" "$@" 2>&1 || back"#.into(),
            r#"while IFS="$t" read -r id name; do influx bucket delete --id "$id" </dev/null >/dev/null; done < "$d/old""#.into(),
            r#"echo "Restored the buckets and their data. Users, tokens, dashboards and tasks stay as they are here: the backup is of another server.""#.into(),
        ]);
        script(&lines)
    }

    /* The databases of a server */

    fn pg_sql(&self) -> String {
        format!("PGPASSWORD={} psql -X -At -v ON_ERROR_STOP=1 -U {} -d postgres", sh(&self.password), sh(&self.username))
    }

    fn my_sql(&self, sql: &str) -> String {
        format!("MYSQL_PWD={} {} -uroot -N -B -e {}", sh(&self.password), self.engine, sh(sql))
    }

    fn mongo_js(&self, js: &str) -> String {
        format!("mongosh --quiet{} {} --eval {}", self.mongosh_tls(), self.mongo_login(), sh(js))
    }

    fn ch_sql(&self, sql: &str) -> String {
        format!("{} --multiquery -q {}", self.clickhouse("default"), sh(sql))
    }

    /// The engine's own databases, which nothing touches. None: it has no databases to list.
    pub fn system_databases(&self) -> Option<&'static [&'static str]> {
        Some(match self.engine.as_str() {
            "postgres" => &["postgres", "template0", "template1"],
            "mysql" | "mariadb" => &["mysql", "sys", "information_schema", "performance_schema"],
            "mongodb" => &["admin", "local", "config"],
            "clickhouse" => &["system", "INFORMATION_SCHEMA", "information_schema"],
            _ => return None,
        })
    }

    /// Prints the name of each database.
    pub fn list_databases(&self) -> String {
        match self.engine.as_str() {
            "postgres" => format!("{} -c {}", self.pg_sql(), sh("SELECT datname FROM pg_database WHERE NOT datistemplate")),
            "mongodb" => self.mongo_js("db.adminCommand({ listDatabases: 1, nameOnly: true }).databases.forEach((d) => print(d.name))"),
            "clickhouse" => self.ch_sql("SHOW DATABASES"),
            _ => self.my_sql("SHOW DATABASES"),
        }
    }

    pub fn drop_database(&self, name: &str) -> String {
        match self.engine.as_str() {
            "postgres" => format!(
                "{} -c {} -c {}",
                self.pg_sql(),
                sh(&format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}' AND pid <> pg_backend_pid()", name.replace('\'', "''"))),
                sh(&format!("DROP DATABASE IF EXISTS {}", pg_ident(name)))
            ),
            "mongodb" => self.mongo_js(&format!("db.getSiblingDB({}).dropDatabase()", json!(name))),
            // It cannot be removed, so it is emptied. No query at all when it is empty.
            "clickhouse" if name == "default" => format!(
                "Q=\"$({})\" && {{ [ -z \"$Q\" ] || {} --multiquery -q \"$Q\"; }}",
                self.ch_sql(&format!("SELECT concat('DROP TABLE IF EXISTS `default`.', {CH_QUOTED}, ';') FROM system.tables WHERE database = 'default' FORMAT TSVRaw")),
                self.clickhouse("default")
            ),
            "clickhouse" => self.ch_sql(&format!("DROP DATABASE IF EXISTS {}", ch_ident(name))),
            _ => self.my_sql(&format!("DROP DATABASE IF EXISTS {}", my_ident(name))),
        }
    }

    /// ClickHouse needs a database before a restore into it.
    pub fn create_database(&self, name: &str) -> Option<String> {
        self.is("clickhouse").then(|| self.ch_sql(&format!("CREATE DATABASE IF NOT EXISTS {}", ch_ident(name))))
    }
}

/// MySQL's users and rights as a dump of its own database, after the others: a restore takes them only when
/// someone asks for it.
fn my_accounts(client: &str, dump: &str) -> String {
    let names = ACCOUNT_TABLES.iter().fold(String::new(), |mut out, t| {
        let _ = write!(out, "{}'{t}'", if out.is_empty() { "" } else { ", " });
        out
    });
    let sql = format!("SELECT table_name FROM information_schema.tables WHERE table_schema = 'mysql' AND table_type = 'BASE TABLE' AND table_name IN ({names})");
    format!(
        r#"T=$({client} -uroot -N -B -e {}) && [ -n "$T" ] && printf '%s\n' '' '-- Current Database: `mysql`' '' 'USE `mysql`;' && {dump} -uroot --single-transaction --skip-triggers mysql $T"#,
        sh(&sql)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn commands_are_what_node_ran() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/engines.json")).unwrap();
        for c in cases.iter().filter(|c| c["kind"] == "commands") {
            let text = |key: &str| c["creds"][key].as_str().unwrap_or_default().to_owned();
            let creds = Creds {
                engine: c["engine"].as_str().unwrap().into(),
                username: text("username"),
                password: text("password"),
                database: text("database"),
                tls: c["creds"]["tls"] == true,
                token: text("token"),
                org: None,
            };
            let databases = [creds.database.clone(), "se'cond".into()];
            let same = |what: &str, got: Value, wanted: &Value| assert_eq!(&got, wanted, "{} {what}", creds.engine);
            same("backup", json!(creds.backup()), &c["backup"]);
            same("restore", json!(creds.restore()), &c["restore"]);
            let several = creds.backup_databases(&databases, false).map(|one| json!([one, creds.backup_databases(&databases, true)]));
            same("databases", json!(several), &c["databases"]);
            if creds.engine == "mongodb" {
                same("users", json!(creds.restore_users(false)), &c["restoreUsers"]);
                same("folder", json!([creds.restore_folder(), creds.restore_users(true)]), &c["folder"]);
            }
            if let Some(system) = creds.system_databases() {
                let got = json!({
                    "system": system, "list": creds.list_databases(), "drop": creds.drop_database(&creds.database), "dropDefault": creds.drop_database("default"),
                    "create": creds.create_database(&creds.database),
                });
                same("server", got, &c["server"]);
            } else {
                assert!(c["server"].is_null());
            }
            if creds.engine == "influxdb" {
                same("password", json!(creds.influx_password("ne'w")), &c["password"]);
            }
        }
    }
}
