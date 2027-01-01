//! The commands that make and remove a branch inside a database's container.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;

use super::commands::{Creds, pg_name};
use crate::databases::engines::sh;

/// A branch's own login. Its names are made of small letters, digits and underscores (`copy_name`), so plain
/// quotes hold them.
pub struct Branch<'a> {
    pub database: &'a str,
    pub username: &'a str,
    pub password: &'a str,
}

const SAFE: &str = "set -e\n(set -o pipefail) 2>/dev/null && set -o pipefail";

fn text(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

/// SQL a person wrote, packed: a here-document could be ended by a line of it, and the rest would run as
/// commands.
fn piped(sql: &str) -> String {
    format!("printf '%s' '{}' | base64 -d", STANDARD.encode(sql))
}

/// Engines that can run clean-up SQL on a copy.
pub fn can_clean(engine: &str) -> bool {
    matches!(engine, "postgres" | "mysql" | "mariadb" | "clickhouse")
}

/// Gives all of a branch to its login, so that it can change the tables. Objects of extensions are left alone.
fn pg_own(role: &str) -> String {
    let role = text(role);
    format!(
        r"DO $serve$
DECLARE r record;
BEGIN
  FOR r IN
    SELECT format('ALTER SCHEMA %I OWNER TO %I', nspname, {role}) AS stmt FROM pg_namespace
      WHERE nspname NOT LIKE 'pg\_%' AND nspname <> 'information_schema'
    UNION ALL
    SELECT format('ALTER %s %s OWNER TO %I',
        CASE c.relkind WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW' WHEN 'S' THEN 'SEQUENCE' WHEN 'f' THEN 'FOREIGN TABLE' ELSE 'TABLE' END,
        c.oid::regclass, {role})
      FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
      WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema' AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
    UNION ALL
    SELECT format('ALTER ROUTINE %s OWNER TO %I', p.oid::regprocedure, {role})
      FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
      WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION ALL
    SELECT format('ALTER TYPE %s OWNER TO %I', t.oid::regtype, {role})
      FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
      WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema' AND t.typtype IN ('d', 'e', 'r')
  LOOP
    BEGIN
      EXECUTE r.stmt;
    EXCEPTION WHEN others THEN NULL;
    END;
  END LOOP;
END
$serve$;"
    )
}

/// The database and what is connected to it, for PostgreSQL.
fn pg_drop(database: &str) -> String {
    format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = {} AND pid <> pg_backend_pid();\nDROP DATABASE IF EXISTS \"{database}\";", text(database))
}

/// Commands for the server `c` signs in to; `c.database` is what a branch copies.
pub struct Scripts<'a>(pub &'a Creds);

impl Scripts<'_> {
    fn psql(&self, database: &str, quiet: bool) -> String {
        format!("psql -X -v ON_ERROR_STOP=1 -q{} -U {} -d {}", if quiet { " -o /dev/null" } else { "" }, sh(&self.0.username), sh(&pg_name(database)))
    }

    fn mongo_auth(&self) -> String {
        format!("-u {} -p {} --authenticationDatabase admin", sh(&self.0.username), sh(&self.0.password))
    }

    fn mongo(&self, script: &str) -> String {
        format!("mongosh --quiet{} {} --eval {}", self.0.mongosh_tls(), self.mongo_auth(), sh(script))
    }

    fn ch(&self) -> String {
        format!("clickhouse-client -u {} --password {}", sh(&self.0.username), sh(&self.0.password))
    }

    /// Makes the branch, or empties it and copies again. `clean`: SQL that runs on the copy as its own login. It
    /// prints the size of the copy.
    pub fn create(&self, b: &Branch<'_>, clean: Option<&str>) -> String {
        let clean = clean.filter(|c| !c.trim().is_empty());
        let c = self.0;
        match c.engine.as_str() {
            "postgres" => {
                let (role, own) = (format!("\"{}\"", b.username), text(b.username));
                let mut out = format!(
                    r#"{SAFE}
export PGPASSWORD={}
{} <<'SERVE_SQL'
{}
DO $serve$ BEGIN
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = {own}) THEN
    CREATE ROLE {role} LOGIN PASSWORD {};
  ELSE
    ALTER ROLE {role} LOGIN PASSWORD {};
  END IF;
END $serve$;
CREATE DATABASE "{}" OWNER {role};
REVOKE CONNECT ON DATABASE "{}" FROM PUBLIC;
SERVE_SQL
"#,
                    sh(&c.password),
                    self.psql(&c.database, true),
                    pg_drop(b.database),
                    text(b.password),
                    text(b.password),
                    b.database,
                    b.database
                );
                let (user, from, to) = (sh(&c.username), sh(&pg_name(&c.database)), sh(&pg_name(b.database)));
                out += &format!(
                    "pg_dump -U {user} -d {from} -Fc --no-owner --no-privileges | pg_restore -U {user} -d {to} --no-owner --no-privileges --exit-on-error\n{} <<'SERVE_SQL'\n{}\nSERVE_SQL\n",
                    self.psql(b.database, true),
                    pg_own(b.username)
                );
                if let Some(sql) = clean {
                    out += &format!("{} | PGPASSWORD={} psql -X -v ON_ERROR_STOP=1 -q -o /dev/null -U {} -d {to}\n", piped(sql), sh(b.password), sh(b.username));
                }
                out + &format!("echo \"SERVE_SIZE=$({} -At -c \"SELECT pg_database_size({})\")\"", self.psql(&c.database, false), text(b.database))
            }
            cli @ ("mysql" | "mariadb") => {
                let dump = if cli == "mysql" { "mysqldump --set-gtid-purged=OFF" } else { "mariadb-dump" };
                let (user, password, to) = (format!("{}@'%'", text(b.username)), text(b.password), b.database);
                let mut out = format!(
                    "{SAFE}
export MYSQL_PWD={}
{cli} -uroot <<'SERVE_SQL'
DROP DATABASE IF EXISTS `{to}`;
CREATE DATABASE `{to}`;
CREATE USER IF NOT EXISTS {user} IDENTIFIED BY {password};
ALTER USER {user} IDENTIFIED BY {password};
GRANT ALL PRIVILEGES ON `{to}`.* TO {user};
FLUSH PRIVILEGES;
SERVE_SQL
{dump} -uroot --single-transaction --routines --triggers --events {} | sed -e 's/DEFINER=`[^`]*`@`[^`]*`//g' | {cli} -uroot {}
",
                    sh(&c.password),
                    sh(&c.database),
                    sh(to)
                );
                if let Some(sql) = clean {
                    out += &format!("{} | MYSQL_PWD={} {cli} -u{} {}\n", piped(sql), sh(b.password), sh(b.username), sh(to));
                }
                out + &format!(
                    "echo \"SERVE_SIZE=$({cli} -uroot -N -B -e \"SELECT COALESCE(SUM(data_length + index_length), 0) FROM information_schema.tables WHERE table_schema = {}\")\"",
                    text(to)
                )
            }
            "mongodb" => {
                let (auth, tls, to) = (self.mongo_auth(), c.mongo_tools_tls(), json!(b.database));
                let (user, password) = (json!(b.username), json!(b.password));
                let script = format!(
                    "const d = db.getSiblingDB({to});
const roles = [{{ role: \"dbOwner\", db: {to} }}];
if (d.getUser({user})) d.updateUser({user}, {{ pwd: {password}, roles }});
else d.createUser({{ user: {user}, pwd: {password}, roles }});
print(\"SERVE_SIZE=\" + d.stats().totalSize);"
                );
                format!(
                    "{SAFE}\n{} >/dev/null\nmongodump --quiet{tls} {auth} --db {} --archive | mongorestore --quiet{tls} {auth} --archive --nsFrom {} --nsTo {}\n{}",
                    self.mongo(&format!("db.getSiblingDB({to}).dropDatabase()")),
                    sh(&c.database),
                    sh(&format!("{}.*", c.database)),
                    sh(&format!("{}.*", b.database)),
                    self.mongo(&script)
                )
            }
            "clickhouse" => {
                let from = c.database.replace('`', "");
                let (name, to, user, password) = (text(&from), b.database, b.username, text(b.password));
                let ask = |sql: &str| format!("ch -q {}", sh(sql));
                let mut lines = vec![
                    SAFE.to_owned(),
                    format!("ch() {{ {} \"$@\"; }}", self.ch()),
                    ask(&format!("DROP DATABASE IF EXISTS `{to}` SYNC")),
                    ask(&format!("CREATE DATABASE `{to}`")),
                    // Tables with data of their own; views follow.
                    format!(
                        r#"{} | while IFS= read -r t; do
  # A backquoted name ends at a backquote: escape it (and backslashes) in the table's name.
  t=$(printf '%s' "$t" | sed 's/[\\`]/\\&/g')
  ch -q "CREATE TABLE \`{to}\`.\`$t\` AS \`{from}\`.\`$t\`"
  ch -q "INSERT INTO \`{to}\`.\`$t\` SELECT * FROM \`{from}\`.\`$t\`"
done"#,
                        ask(&format!(
                            "SELECT name FROM system.tables WHERE database = {name} AND NOT is_temporary AND name NOT LIKE '.inner%' AND (engine LIKE '%MergeTree' OR engine IN ('Log', 'TinyLog', 'StripeLog', 'Memory')) ORDER BY name FORMAT TSVRaw"
                        ))
                    ),
                    format!(
                        "{} | while IFS= read -r v; do ch -q \"$v\"; done",
                        ask(&format!(
                            r"SELECT replaceRegexpAll(create_table_query, '\\b{from}\\.', '{to}.') FROM system.tables WHERE database = {name} AND engine = 'View' ORDER BY name FORMAT TSVRaw"
                        ))
                    ),
                    ask(&format!("CREATE USER IF NOT EXISTS `{user}` IDENTIFIED WITH sha256_password BY {password}")),
                    ask(&format!("ALTER USER `{user}` IDENTIFIED WITH sha256_password BY {password}")),
                    ask(&format!("GRANT ALL ON `{to}`.* TO `{user}`")),
                ];
                if let Some(sql) = clean {
                    lines.push(format!("{} | clickhouse-client -u {} --password {} -d {} --multiquery", piped(sql), sh(user), sh(b.password), sh(to)));
                }
                lines.push(format!("echo \"SERVE_SIZE=$({})\"", ask(&format!("SELECT sum(bytes_on_disk) FROM system.parts WHERE database = {} AND active", text(to)))));
                lines.join("\n")
            }
            _ => {
                // A branch of these is another numbered database; keys are copied inside the server.
                let cli = c.redis();
                let (to, from) = (b.database, c.database.parse::<u8>().unwrap_or(0));
                let copy = "local r = redis.call('SCAN', ARGV[1], 'COUNT', 1000) for _, k in ipairs(r[2]) do redis.call('COPY', k, k, 'DB', ARGV[2], 'REPLACE') end return r[1]";
                format!(
                    r#"set -e
{cli} -n {to} FLUSHDB >/dev/null
cursor=0
while :; do cursor=$({cli} -n {from} EVAL {} 0 "$cursor" {to}); case "$cursor" in '' | *[!0-9]*) echo "$cursor" >&2; exit 1 ;; esac; [ "$cursor" = "0" ] && break; done
echo "SERVE_KEYS=$({cli} -n {to} DBSIZE)""#,
                    sh(copy)
                )
            }
        }
    }

    /// Removes a branch and its login.
    pub fn remove(&self, b: &Branch<'_>) -> String {
        let c = self.0;
        match c.engine.as_str() {
            "postgres" => format!(
                "set -e\nexport PGPASSWORD={}\n{} <<'SERVE_SQL'\n{}\nDROP ROLE IF EXISTS \"{}\";\nSERVE_SQL",
                sh(&c.password),
                self.psql(&c.database, true),
                pg_drop(b.database),
                b.username
            ),
            cli @ ("mysql" | "mariadb") => format!(
                "set -e\nexport MYSQL_PWD={}\n{cli} -uroot <<'SERVE_SQL'\nDROP DATABASE IF EXISTS `{}`;\nDROP USER IF EXISTS {}@'%';\nSERVE_SQL",
                sh(&c.password),
                b.database,
                text(b.username)
            ),
            "mongodb" => format!(
                "set -e\n{}",
                self.mongo(&format!("const d = db.getSiblingDB({}); try {{ d.dropUser({}); }} catch (e) {{}} d.dropDatabase();", json!(b.database), json!(b.username)))
            ),
            "clickhouse" => {
                let ch = self.ch();
                format!("set -e\n{ch} -q {}\n{ch} -q {}", sh(&format!("DROP DATABASE IF EXISTS `{}` SYNC", b.database)), sh(&format!("DROP USER IF EXISTS `{}`", b.username)))
            }
            _ => format!("set -e\n{} -n {} FLUSHDB >/dev/null", c.redis(), b.database),
        }
    }

    /// Removes one more copied database of a branch; its login stays.
    pub fn remove_copy(&self, database: &str) -> String {
        let c = self.0;
        match c.engine.as_str() {
            "postgres" => format!("set -e\nexport PGPASSWORD={}\n{} <<'SERVE_SQL'\n{}\nSERVE_SQL", sh(&c.password), self.psql(&c.database, true), pg_drop(database)),
            "mongodb" => format!("set -e\n{}", self.mongo(&format!("db.getSiblingDB({}).dropDatabase()", json!(database)))),
            "clickhouse" => format!("set -e\n{} -q {}", self.ch(), sh(&format!("DROP DATABASE IF EXISTS `{database}` SYNC"))),
            cli => format!("set -e\nexport MYSQL_PWD={}\n{cli} -uroot -e {}", sh(&c.password), sh(&format!("DROP DATABASE IF EXISTS `{database}`"))),
        }
    }

    /// MongoDB keeps a branch's login in its main copy: it becomes the owner of every copy there, and the logins
    /// each copy made for itself go.
    pub fn mongo_own_all(&self, b: &Branch<'_>, copies: &[String]) -> String {
        let user = json!(b.username);
        let roles: Vec<String> = std::iter::once(b.database).chain(copies.iter().map(String::as_str)).map(|d| format!("{{\"role\":\"dbOwner\",\"db\":{}}}", json!(d))).collect();
        format!(
            "set -e\n{}",
            self.mongo(&format!(
                "const home = db.getSiblingDB({});\nconst roles = [{}];\nhome.updateUser({user}, {{ roles }});\nfor (const d of {}) {{ try {{ db.getSiblingDB(d).dropUser({user}); }} catch (e) {{}} }}",
                json!(b.database),
                roles.join(","),
                json!(copies)
            ))
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn the_same_commands_as_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/sql-filter.json")).unwrap();
        let mut seen = 0;
        for c in cases.iter().filter(|c| c["kind"] == "branch") {
            let engine = c["engine"].as_str().unwrap();
            let is_number = matches!(engine, "redis" | "valkey");
            let creds = Creds {
                engine: engine.into(),
                username: "app".into(),
                password: "pa'ss".into(),
                database: if is_number { "0" } else { "shop" }.into(),
                tls: c["tls"] == true,
                ..Creds::default()
            };
            let b = Branch { database: if is_number { "3" } else { "shop__x" }, username: "shop__x", password: "own" };
            let s = Scripts(&creds);
            assert_eq!(s.create(&b, Some("update t set a = 'b';")), c["create"].as_str().unwrap(), "{engine}");
            assert_eq!(s.create(&b, None), c["plain"].as_str().unwrap(), "{engine}");
            assert_eq!(s.remove(&b), c["remove"].as_str().unwrap(), "{engine}");
            seen += 1;
        }
        assert_eq!(seen, 14);
    }
}
