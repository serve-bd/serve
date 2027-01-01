//! A plain SQL dump on its way in. One of a whole server holds users, roles and system databases that would replace
//! those of the database Serve runs, and Serve's own login with them.
//!
//! - Users, rights and owners are left out: what is restored belongs to the account Serve connects with. Asked
//!   for (`users`), they come back, except Serve's own accounts (`protect`).
//! - System databases are left out. MySQL keeps its accounts in one: with `users` that goes into a database of
//!   its own, and is merged afterwards (`merge_accounts`).
//! - Every database the dump names keeps its name, made when it is missing.
//! - PostgreSQL's roles are made either way, without a login, so policies that name them still apply.
//!
//! Lines are bytes: a dump may hold data that is no text.

use std::{collections::HashMap, sync::LazyLock};

use regex::bytes::Regex;

use crate::databases::commands::{my_ident, pg_connect, pg_ident};

/// Where MySQL's own database of a dump goes when its accounts are restored.
const ACCOUNTS: &str = "serve_restore_accounts";
/// Accounts of MySQL itself.
const MY_OWN: [&str; 5] = ["root", "mysql.sys", "mysql.session", "mysql.infoschema", "mariadb.sys"];
const MY_SYSTEM: [&str; 4] = ["mysql", "sys", "performance_schema", "information_schema"];
const PG_SYSTEM: [&str; 2] = ["template0", "template1"];
/// MySQL's tables of accounts and rights, with the columns that name an account.
const ACCOUNT_COLUMNS: [(&str, &[&str]); 11] = [
    ("user", &["User"]),
    ("global_priv", &["User"]),
    ("db", &["User"]),
    ("tables_priv", &["User"]),
    ("columns_priv", &["User"]),
    ("procs_priv", &["User"]),
    ("proxies_priv", &["User", "Proxied_user"]),
    ("global_grants", &["USER"]),
    ("default_roles", &["USER"]),
    ("role_edges", &["FROM_USER", "TO_USER"]),
    ("roles_mapping", &["User"]),
];

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("the pattern is valid"));
    };
}

pattern!(CONNECT, r"^\\(?:connect|c)\s+(.+?)\s*$");
pattern!(REUSE, r"^-reuse-previous=\S+\s+");
pattern!(CONNINFO, r"^dbname='((?:[^'\\]|\\.|'')*)'$");
pattern!(ESCAPED, r"\\(.)|''");
pattern!(MY_USE, r"(?i)^(?:USE|CREATE DATABASE(?:\s*/\*.*?\*/)?(?:\s+IF NOT EXISTS)?)\s+`((?:[^`]|``)+)`");
pattern!(MY_CURRENT, r"^-- Current Database: `((?:[^`]|``)+)`");
pattern!(PG_COPY, r"(?i)^COPY\s.+\sFROM stdin;\s*$");
pattern!(PG_CONTENT, r"(?i)^(CREATE|COPY|INSERT|ALTER TABLE|SELECT pg_catalog\.setval)\b");
pattern!(PG_NO_CONTENT, r"(?i)^CREATE (DATABASE|ROLE|USER|GROUP)\b");
pattern!(PG_TABLE, r"(?i)^CREATE (?:UNLOGGED )?TABLE (?:ONLY )?([^\s(]+)");
pattern!(MY_CONTENT, r"(?i)^(CREATE TABLE|INSERT|CREATE .*VIEW|CREATE .*PROCEDURE|CREATE .*FUNCTION|CREATE .*TRIGGER|CREATE .*EVENT)\b");
pattern!(MY_TABLE, r"(?i)^CREATE TABLE (?:IF NOT EXISTS )?`((?:[^`]|``)+)`");
pattern!(PG_CREATE_ROLE, r#"(?i)^CREATE ROLE ("(?:[^"]|"")+"|[^\s;]+)\s*;\s*$"#);
pattern!(PG_ALTER_ROLE, r#"(?i)^ALTER (?:ROLE|USER|GROUP) ("(?:[^"]|"")+"|\S+)"#);
pattern!(PG_DROP_ROLE, r"(?i)^DROP (ROLE|USER|GROUP)\b");
pattern!(PG_DATABASE, r"(?i)^(CREATE|ALTER|DROP|COMMENT ON) DATABASE\b");
pattern!(PG_RESTRICT, r"^\\(un)?restrict\b");
pattern!(PG_RIGHTS, r"(?i)^((CREATE|ALTER|DROP) (ROLE|USER|GROUP)\b|(GRANT|REVOKE)\b|ALTER DEFAULT PRIVILEGES\b|ALTER .+ OWNER TO .+;\s*$|SET (SESSION AUTHORIZATION|ROLE)\b)");
pattern!(MY_RIGHTS, r"(?i)^((CREATE|ALTER|DROP|RENAME) USER\b|(GRANT|REVOKE)\b|SET PASSWORD\b|FLUSH PRIVILEGES\b|(CREATE|DROP) ROLE\b)");
pattern!(MY_NAMED, r#"[`'"]((?:[^`'"\\]|\\.)+)[`'"]\s*@"#);
pattern!(MY_ROWS_OF, r"(?i)^(?:/\*!\d+\s+)?(?:ALTER TABLE|INSERT\s+(?:IGNORE\s+)?INTO|LOCK TABLES)\s+`([^`]+)`");
pattern!(MY_SPACE_COMMENT, r"(?i)\s*/\*!\d+ TABLESPACE `mysql` \*/");
pattern!(MY_SPACE, r"(?i)\s*TABLESPACE\s*=?\s*`?mysql`?");
pattern!(MY_INSERT, r"(?i)^INSERT\b");
pattern!(MY_DROP, r"(?i)^DROP\b");
pattern!(MY_DEFINER, r"(?i)\s*DEFINER\s*=\s*(`[^`]*`|'[^']*'|\S+)@(`[^`]*`|'[^']*'|\S+)");
pattern!(IS_USE, r"(?i)^USE\b");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sql {
    Postgres,
    /// MySQL and MariaDB read each other's dumps.
    My,
}

impl Sql {
    pub fn of(engine: &str) -> Option<Self> {
        match engine {
            "postgres" => Some(Self::Postgres),
            "mysql" | "mariadb" => Some(Self::My),
            _ => None,
        }
    }

    fn system(self) -> &'static [&'static str] {
        match self {
            Self::Postgres => &PG_SYSTEM,
            Self::My => &MY_SYSTEM,
        }
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn first(p: &Regex, line: &[u8]) -> Option<String> {
    p.captures(line).and_then(|c| c.get(1)).map(|m| text(m.as_bytes()))
}

/// The database a `\connect` line goes to.
fn pg_target(line: &[u8]) -> Option<String> {
    if !line.starts_with(b"\\c") {
        return None;
    }
    let arg = first(&CONNECT, line)?;
    let arg = text(&REUSE.replace(arg.as_bytes(), &b""[..]));
    let arg = arg.strip_prefix('"').and_then(|a| a.strip_suffix('"')).map_or_else(|| arg.clone(), |a| a.replace("\"\"", "\""));
    let Some(inner) = first(&CONNINFO, arg.as_bytes()) else { return Some(arg) };
    Some(text(&ESCAPED.replace_all(inner.as_bytes(), |c: &regex::bytes::Captures<'_>| c.get(1).map_or_else(|| b"'".to_vec(), |m| m.as_bytes().to_vec()))))
}

/// The database a line of mysqldump switches to or makes.
fn my_target(line: &[u8]) -> Option<String> {
    first(&MY_USE, line).or_else(|| first(&MY_CURRENT, line)).map(|n| n.replace("``", "`"))
}

/* What a dump holds */

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// In order. "" is what comes before any database is named.
    pub databases: Vec<String>,
    pub tables: HashMap<String, Vec<String>>,
}

/// Reads a dump once, line by line.
pub struct Planner {
    kind: Sql,
    plan: Plan,
    current: String,
    copying: bool,
}

impl Planner {
    pub fn new(kind: Sql) -> Self {
        Self { kind, plan: Plan::default(), current: String::new(), copying: false }
    }

    fn mark(&mut self) {
        if !self.plan.databases.contains(&self.current) {
            self.plan.databases.push(self.current.clone());
        }
    }

    fn table(&mut self, name: String) {
        let list = self.plan.tables.entry(self.current.clone()).or_default();
        if !list.contains(&name) {
            list.push(name);
        }
    }

    pub fn line(&mut self, line: &[u8]) {
        match self.kind {
            Sql::Postgres => {
                if self.copying {
                    self.copying = line != b"\\.";
                } else if PG_COPY.is_match(line) {
                    self.copying = true;
                    self.mark();
                } else if let Some(to) = pg_target(line) {
                    // Every cluster dump visits "postgres"; it counts when something is made there.
                    let visit = to != "postgres";
                    self.current = to;
                    if visit {
                        self.mark();
                    }
                } else if PG_CONTENT.is_match(line) && !PG_NO_CONTENT.is_match(line) {
                    self.mark();
                    if let Some(t) = first(&PG_TABLE, line) {
                        self.table(t);
                    }
                }
            }
            Sql::My => {
                if let Some(to) = my_target(line) {
                    self.current = to;
                    self.mark();
                } else if MY_CONTENT.is_match(line) {
                    self.mark();
                    if let Some(t) = first(&MY_TABLE, line) {
                        self.table(t.replace("``", "`"));
                    }
                }
            }
        }
    }

    pub fn done(mut self) -> Plan {
        let system = self.kind.system();
        self.plan.databases.retain(|d| !system.contains(&d.as_str()));
        self.plan.tables.retain(|d, _| !system.contains(&d.as_str()));
        self.plan
    }
}

/* The filter */

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Every database keeps its name, also when it is the only one.
    pub keep_names: bool,
    /// The account apps connect with: databases that are made are opened to it.
    pub user: Option<String>,
    pub users: bool,
    pub protect: Vec<String>,
    /// Only these databases of the dump.
    pub only: Option<Vec<String>>,
    /// A database of the dump under another name.
    pub renames: HashMap<String, String>,
}

pub struct Filter {
    kind: Sql,
    target: String,
    o: Options,
    kept: Vec<String>,
    /// One database, which goes into the service's own.
    single: bool,
    made: Vec<String>,
    copying: bool,
    skipping: bool,
    /// Inside MySQL's own database, while accounts are restored.
    accounts: bool,
}

impl Filter {
    /// `target`: the service's database.
    pub fn new(kind: Sql, plan: &Plan, target: &str, o: Options) -> Self {
        let kept: Vec<String> = plan.databases.iter().filter(|d| o.only.as_ref().is_none_or(|only| d.is_empty() || only.contains(d))).cloned().collect();
        let single = !o.keep_names && kept.iter().filter(|d| !d.is_empty()).count() <= 1;
        Self { kind, target: target.into(), o, kept, single, made: Vec::new(), copying: false, skipping: false, accounts: false }
    }

    fn name_of(&self, database: &str) -> String {
        match self.o.renames.get(database).filter(|n| !n.is_empty()) {
            Some(new) => new.clone(),
            None if self.single || database.is_empty() => self.target.clone(),
            None => database.into(),
        }
    }

    /// Where the dump ends up: emptied before, so that a copy from later does not stop it. What comes before any
    /// database is not one of its own when only some were chosen.
    pub fn targets(&self) -> Vec<String> {
        let own = |d: &&String| !d.is_empty() || self.o.only.as_ref().is_none_or(Vec::is_empty) || self.o.renames.get("").is_some_and(|n| !n.is_empty());
        let mut out: Vec<String> = Vec::new();
        for d in self.kept.iter().filter(own) {
            let name = self.name_of(d);
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    /// The lines that go in for one of the dump.
    pub fn line(&mut self, line: &[u8]) -> Vec<Vec<u8>> {
        match self.kind {
            Sql::Postgres => self.postgres(line),
            Sql::My => self.mysql(line),
        }
    }

    fn postgres(&mut self, line: &[u8]) -> Vec<Vec<u8>> {
        let same = |keep: bool| if keep { vec![line.to_vec()] } else { Vec::new() };
        if self.copying {
            self.copying = line != b"\\.";
            return same(!self.skipping);
        }
        if PG_COPY.is_match(line) {
            self.copying = true;
            return same(!self.skipping);
        }
        if let Some(to) = pg_target(line) {
            self.skipping = !self.kept.contains(&to);
            if self.skipping {
                return Vec::new();
            }
            let name = self.name_of(&to);
            let mut out = Vec::new();
            if name != self.target && !self.made.contains(&name) {
                let quoted = |v: &str| format!("'{}'", v.replace('\'', "''"));
                let create = quoted(&format!("CREATE DATABASE {}", pg_ident(&name)));
                out.push(format!("SELECT {create} WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = {})\\gexec", quoted(&name)).into_bytes());
                self.made.push(name.clone());
            }
            out.push(pg_connect(&name).into_bytes());
            return out;
        }
        if self.skipping {
            return Vec::new();
        }
        let role = |p: &Regex| first(p, line).map(|n| n.strip_prefix('"').and_then(|x| x.strip_suffix('"')).map_or_else(|| n.clone(), |x| x.replace("\"\"", "\"")));
        if let Some(name) = role(&PG_CREATE_ROLE) {
            if self.o.protect.contains(&name) {
                return Vec::new();
            }
            return vec![format!("DO $$BEGIN CREATE ROLE {}; EXCEPTION WHEN duplicate_object THEN NULL; END$$;", pg_ident(&name)).into_bytes()];
        }
        if let Some(name) = role(&PG_ALTER_ROLE) {
            return same(self.o.users && !self.o.protect.contains(&name));
        }
        if PG_DROP_ROLE.is_match(line) || PG_DATABASE.is_match(line) || PG_RESTRICT.is_match(line) {
            return Vec::new();
        }
        same(self.o.users || !PG_RIGHTS.is_match(line))
    }

    fn mysql(&mut self, line: &[u8]) -> Vec<Vec<u8>> {
        let is_comment = line.starts_with(b"--");
        if let Some(from) = my_target(line) {
            self.accounts = from == "mysql" && self.o.users;
            self.skipping = !self.accounts && (MY_SYSTEM.contains(&from.as_str()) || !self.kept.contains(&from));
            if self.skipping {
                return Vec::new();
            }
            if is_comment {
                return vec![line.to_vec()];
            }
            let to = if self.accounts { ACCOUNTS.to_owned() } else { self.name_of(&from) };
            let mut out = vec![format!("CREATE DATABASE IF NOT EXISTS {};", my_ident(&to))];
            if !self.accounts && to != self.target && !self.made.contains(&to) {
                if let Some(user) = self.o.user.as_ref().filter(|u| !u.is_empty() && *u != "root") {
                    out.push(format!("GRANT ALL PRIVILEGES ON {}.* TO '{}'@'%';", my_ident(&to), user.replace('\'', "''")));
                }
                self.made.push(to.clone());
            }
            if IS_USE.is_match(line) {
                out.push(format!("USE {};", my_ident(&to)));
            }
            return out.into_iter().map(String::into_bytes).collect();
        }
        if self.skipping {
            return Vec::new();
        }
        let mut line = line.to_vec();
        if self.accounts {
            if first(&MY_ROWS_OF, &line).is_some_and(|t| !ACCOUNT_COLUMNS.iter().any(|(name, _)| *name == t)) {
                return Vec::new();
            }
            // Its tables are in a space of their own, which a copy cannot be in.
            line = MY_SPACE_COMMENT.replace(&line, &b""[..]).into_owned();
            line = MY_SPACE.replace(&line, &b""[..]).into_owned();
        }
        if MY_RIGHTS.is_match(&line) {
            let own = |n: &str| self.o.protect.iter().any(|p| p == n) || MY_OWN.contains(&n) || n.starts_with("mysql.");
            let protected = MY_NAMED.captures_iter(&line).any(|c| own(&text(&c[1])));
            return if self.o.users && !MY_DROP.is_match(&line) && !protected { vec![line] } else { Vec::new() };
        }
        // Data may hold any text.
        if MY_INSERT.is_match(&line) {
            return vec![line];
        }
        // A view or trigger of an account that is not here would not run.
        vec![MY_DEFINER.replace(&line, &b""[..]).into_owned()]
    }
}

/// Moves a dump's accounts into MySQL's own tables, without Serve's and the engine's, then drops their copy.
pub fn merge_accounts(protect: &[String], renames: &HashMap<String, String>) -> String {
    let skip = MY_OWN.iter().copied().chain(protect.iter().map(String::as_str)).map(|u| format!("'{}'", u.replace('\'', "''"))).collect::<Vec<_>>().join(",");
    let quoted = |v: &str| format!("'{}'", v.replace('\\', r"\\").replace('\'', "''"));
    const RUN: [&str; 3] = ["PREPARE st FROM @s;", "EXECUTE st;", "DEALLOCATE PREPARE st;"];
    let mut out: Vec<String> = Vec::new();
    for (from, to) in renames.iter().filter(|(from, to)| !from.is_empty() && !to.is_empty() && from != to) {
        for t in ["db", "tables_priv", "columns_priv", "procs_priv"] {
            let change = quoted(&format!("UPDATE `{ACCOUNTS}`.`{t}` SET Db = {} WHERE Db = {}", quoted(to), quoted(from)));
            // A table the dump did not have would stop the merge.
            out.push(format!("SET @s = IF((SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = '{ACCOUNTS}' AND TABLE_NAME = '{t}') = 0, 'DO 0', {change});"));
            out.extend(RUN.map(str::to_owned));
        }
    }
    for (t, columns) in ACCOUNT_COLUMNS {
        // Only the columns both servers have.
        out.push(format!(
            "SET @c = (SELECT GROUP_CONCAT(CONCAT('`', s.COLUMN_NAME, '`') ORDER BY s.ORDINAL_POSITION) FROM information_schema.COLUMNS s JOIN information_schema.COLUMNS d ON d.TABLE_SCHEMA = 'mysql' AND d.TABLE_NAME = s.TABLE_NAME AND d.COLUMN_NAME = s.COLUMN_NAME JOIN information_schema.TABLES dt ON dt.TABLE_SCHEMA = 'mysql' AND dt.TABLE_NAME = s.TABLE_NAME AND dt.TABLE_TYPE = 'BASE TABLE' WHERE s.TABLE_SCHEMA = '{ACCOUNTS}' AND s.TABLE_NAME = '{t}');"
        ));
        let not = columns.iter().map(|c| format!("`{c}` NOT IN ({})", skip.replace('\'', "''"))).collect::<Vec<_>>().join(" AND ");
        out.push(format!("SET @s = IF(@c IS NULL, 'DO 0', CONCAT('REPLACE INTO mysql.`{t}` (', @c, ') SELECT ', @c, ' FROM `{ACCOUNTS}`.`{t}` WHERE {not}'));"));
        out.extend(RUN.map(str::to_owned));
    }
    out.extend(["FLUSH PRIVILEGES;".into(), format!("DROP DATABASE IF EXISTS `{ACCOUNTS}`;"), String::new()]);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn dumps_go_in_as_with_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/sql-filter.json")).unwrap();
        let list = |v: &Value| v.as_array().map(|a| a.iter().map(|x| x.as_str().unwrap().to_owned()).collect::<Vec<_>>());
        let map = |v: &Value| v.as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned())).collect::<HashMap<_, _>>()).unwrap_or_default();
        let mut seen = 0;
        for c in &cases {
            match c["kind"].as_str().unwrap() {
                "filter" => {
                    let kind = Sql::of(c["engine"].as_str().unwrap()).unwrap();
                    let lines: Vec<&str> = c["text"].as_str().unwrap().lines().collect();
                    let mut p = Planner::new(kind);
                    lines.iter().for_each(|l| p.line(l.as_bytes()));
                    let plan = p.done();
                    assert_eq!(json!(plan.databases), c["plan"]["databases"]);
                    for d in &plan.databases {
                        assert_eq!(json!(plan.tables.get(d).cloned().unwrap_or_default()), c["plan"]["tables"][d]);
                    }
                    let o = &c["opts"];
                    let options = Options {
                        keep_names: o["keepNames"] == true,
                        user: o["user"].as_str().map(str::to_owned),
                        users: o["users"] == true,
                        protect: list(&o["protect"]).unwrap(),
                        only: list(&o["only"]),
                        renames: map(&o["renames"]),
                    };
                    let mut f = Filter::new(kind, &plan, "main", options);
                    assert_eq!(json!(f.targets()), c["targets"]);
                    let got: Vec<String> = lines.iter().flat_map(|l| f.line(l.as_bytes())).map(|l| text(&l)).collect();
                    assert_eq!(json!(got), c["result"], "{} {o}", c["engine"]);
                    seen += 1;
                }
                "accounts" => {
                    assert_eq!(merge_accounts(&list(&c["protect"]).unwrap(), &map(&c["renames"])), c["sql"].as_str().unwrap());
                    seen += 1;
                }
                _ => {}
            }
        }
        assert_eq!(seen, 25);
        let mut f = Filter::new(Sql::My, &Plan::default(), "a", Options::default());
        assert_eq!(f.line(b"INSERT INTO `x` VALUES (_binary '\xff\xfe')"), [b"INSERT INTO `x` VALUES (_binary '\xff\xfe')".to_vec()]);
    }
}
