//! A database in its container, dumped and restored.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    path::Path,
    sync::{LazyLock, OnceLock},
};

use anyhow::{anyhow, bail};
use bollard::query_parameters::RestartContainerOptionsBuilder;
use regex::Regex;
use tokio::io::AsyncBufReadExt;

use super::{
    Journal,
    filter::{self, Filter, Plan, Planner, Sql},
    outside,
    pipe::{self, Input, Inside, Saving},
};
use crate::{
    App,
    dashboard::Service,
    databases::{
        addons::{POOLER_ROLE, REPLICA_ROLE},
        commands::{Creds, Dump, my_ident, pg_ident, pg_name},
        container,
        engines::sh,
    },
    deploy::Cancel,
    docker::{self, label},
};

/// What a restore takes from a backup, and where it goes.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Also the users of the dump, with their passwords and rights.
    pub users: bool,
    /// Every database goes back under its own name, also when it is the only one.
    pub keep_names: bool,
    /// Only these of the dump; "" is one without a name, the backup's main one.
    pub databases: Vec<String>,
    /// A database of the dump under another name.
    pub renames: HashMap<String, String>,
    /// Only these tables of the one chosen database.
    pub tables: Vec<String>,
    /// Another database service of the same engine.
    pub into: Option<String>,
    /// The file's one database goes into this one of the server, whatever the file calls it.
    pub into_database: Option<String>,
    /// Everything: each database of the server but `keep` is removed first, so it holds what the backup does.
    pub whole: bool,
    pub keep: Vec<String>,
    /// Puts a safety backup back after a restore that failed: no notifications of its own.
    pub rollback: bool,
    /// Databases to empty as well: ones the failed restore made.
    pub also_empty: Vec<String>,
    /// Of a backup that was made with another passphrase than the service has now.
    pub passphrase: Option<String>,
}

/// What a restore changed: set once, right before its first change. None inside: everything. Not set: nothing.
pub type Touched = OnceLock<Option<Vec<String>>>;

#[derive(Debug, Clone, PartialEq)]
pub enum Format {
    Plain,
    Custom,
    /// Dumps of several databases in a packed folder.
    Folder,
    Own(&'static str),
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Plain => "plain SQL",
            Self::Custom => "pg_dump custom format",
            Self::Folder => "dumps of several databases",
            Self::Own(kind) => kind,
        })
    }
}

/// File types of dumps, by engine.
pub fn extension(engine: &str) -> &'static str {
    match engine {
        "postgres" => "dump",
        "mongodb" => "archive.gz",
        "redis" | "valkey" => "rdb",
        "influxdb" => "influx.tar",
        _ => "sql.gz",
    }
}

fn is_sql(engine: &str) -> bool {
    Sql::of(engine).is_some()
}

fn has_end(file: &Path, end: &str) -> bool {
    file.to_string_lossy().to_lowercase().ends_with(end)
}

/// Packed with gzip, and unpacked on its way in. MongoDB's own archives stay as they are.
pub fn is_packed(engine: &str, file: &Path) -> bool {
    has_end(file, ".gz") && engine != "mongodb"
}

/// The first bytes of a file, unpacked. Nothing when it cannot be read.
pub async fn first_bytes(file: &Path, gzip: bool, most: usize) -> Vec<u8> {
    let Ok(mut from) = pipe::reader(file, gzip).await else { return Vec::new() };
    from.fill_buf().await.map_or_else(|_| Vec::new(), |b| b[..b.len().min(most)].to_vec())
}

pub async fn is_custom(file: &Path, gzip: bool) -> bool {
    first_bytes(file, gzip, 5).await == b"PGDMP"
}

/// Why a dump of another engine cannot go into this one. MySQL and MariaDB read each other's.
pub async fn wrong_engine(engine: &str, file: &Path) -> Option<String> {
    static MY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^-- (MySQL|MariaDB) dump|^/\*!\d{5} SET ").expect("the pattern is valid"));
    static PG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^-- PostgreSQL database (cluster )?dump").expect("the pattern is valid"));
    if !is_sql(engine) {
        return None;
    }
    let head = first_bytes(file, is_packed(engine, file), 4096).await;
    let text = String::from_utf8_lossy(&head);
    if engine == "postgres" {
        return MY.is_match(&text).then(|| "This is a MySQL or MariaDB dump, and this database is PostgreSQL. Import it into a MySQL or MariaDB database.".into());
    }
    (head.starts_with(b"PGDMP") || PG.is_match(&text))
        .then(|| format!("This is a PostgreSQL dump, and this database is {}. Import it into a PostgreSQL database.", if engine == "mysql" { "MySQL" } else { "MariaDB" }))
}

/// A database a restore may make or write into.
pub fn is_free_name(name: &str) -> bool {
    const SYSTEM: [&str; 10] = ["mysql", "sys", "information_schema", "performance_schema", "postgres", "template0", "template1", "admin", "local", "config"];
    is_plain(name) && name.len() <= 63 && !SYSTEM.contains(&name)
}

fn is_plain(name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    name.starts_with(word) && name.len() <= 64 && name.chars().all(|c| word(c) || c == '$' || c == '-')
}

fn unique(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    names.into_iter().filter(|n| !n.is_empty() && seen.insert(n.clone())).collect()
}

/// Reads a SQL dump once to see what it holds.
pub async fn planned(kind: Sql, file: &Path, gzip: bool) -> anyhow::Result<Plan> {
    let mut planner = Planner::new(kind);
    pipe::each_line(file, gzip, |l| planner.line(l)).await.map_err(|e| anyhow!("Reading the file failed: {e}"))?;
    Ok(planner.done())
}

pub struct Database {
    pub inside: Inside,
    pub creds: Creds,
    /// A database service. A container of a stack is not: Serve knows less of it.
    pub own: bool,
    pub backup: Dump,
    pub restore: String,
    /// PostgreSQL: takes plain SQL.
    pub plain: Option<String>,
}

/// The command for chosen databases. A backup with users takes that form for the main one too.
pub fn several(cfg: &serde_json::Value, creds: &Creds, databases: Option<&[String]>, with_users: bool) -> Option<Dump> {
    let users = with_users && cfg["backupUsers"] == true && is_sql(&creds.engine);
    let main = [creds.database.clone()];
    match databases.filter(|d| !d.is_empty()) {
        Some(all) => creds.backup_databases(all, users),
        None if users => creds.backup_databases(&main, users),
        None => None,
    }
}

impl Database {
    /// The parts for a container with a database service's credentials.
    pub fn with(docker: bollard::Docker, container: String, creds: Creds, backup: Dump) -> Self {
        let plain = (creds.engine == "postgres")
            .then(|| format!("PGPASSWORD={} psql -X -v ON_ERROR_STOP=1 -q -o /dev/null -U {} -d {}", sh(&creds.password), sh(&creds.username), sh(&pg_name(&creds.database))));
        Self { inside: Inside { docker, container, secrets: vec![creds.password.clone(), creds.token.clone()] }, restore: creds.restore(), own: true, creds, backup, plain }
    }

    /// `databases`: the ones a backup takes when they are more, or others, than the main one.
    pub async fn of_service(app: &App, s: &Service, databases: Option<&[String]>, users: bool) -> anyhow::Result<Self> {
        if s.database.is_none() {
            bail!("{} is not a database", s.name);
        }
        let creds = container::creds(app, s);
        let m = app.machine(&s.server_id).await?;
        let id = container::of(&m.docker, s).await?;
        let backup = several(s.database(), &creds, databases, users).unwrap_or_else(|| creds.backup());
        Ok(Self::with(m.docker.clone(), id, creds, backup))
    }

    /// A database container of a compose stack.
    pub async fn of_stack(app: &App, cancel: &Cancel, s: &Service, name: &str) -> anyhow::Result<Self> {
        let m = app.machine(&s.server_id).await?;
        let found = docker::of_service(&m.docker, &s.id, false).await?;
        let id = found
            .into_iter()
            .find(|c| c.labels.as_ref().and_then(|l| l.get("com.docker.compose.service")).is_some_and(|n| n == name))
            .and_then(|c| c.id)
            .ok_or_else(|| anyhow!("The {name} container of {} is not running. Start the stack first.", s.name))?;
        let config = m.docker.inspect_container(&id, None).await?.config.unwrap_or_default();
        // Looked at again on the container itself.
        if config.labels.as_ref().and_then(|l| l.get(label::SERVICE)) != Some(&s.id) {
            bail!("The {name} container does not belong to {}.", s.name);
        }
        let image = config.image.unwrap_or_default();
        let Some(engine) = outside::engine(&image) else { bail!("{name} runs {image}, which is not a database that can be backed up.") };
        let env: HashMap<String, String> = config.env.unwrap_or_default().iter().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
        let mut files = HashMap::new();
        for (key, file) in env.iter().filter(|(k, v)| k.ends_with("_FILE") && v.starts_with('/')) {
            if let Ok((0, text)) = docker::exec(&m.docker, &id, &["cat", file], &[]).await {
                files.insert(key.clone(), text);
            }
        }
        let mut login = outside::login(engine, &env, &files).map_err(|e| anyhow!(e))?;
        // Often on the command line: redis-server --requirepass x.
        if matches!(engine, "redis" | "valkey") && login.creds.password.is_empty() {
            let args: Vec<String> = config.entrypoint.into_iter().chain(config.cmd).flatten().collect();
            login.creds.password = outside::redis_password(&args);
        }
        let made = outside::commands(&login);
        let creds = login.creds;
        let mut out = Self {
            inside: Inside { docker: m.docker.clone(), container: id, secrets: vec![creds.password.clone(), creds.token.clone()] },
            creds,
            own: false,
            backup: made.backup,
            restore: made.restore,
            plain: made.plain,
        };
        // Its data is in databases the app names, not only in "default": all of them. A list that cannot be read
        // fails the backup.
        if engine == "clickhouse" {
            let system = out.creds.system_databases().unwrap_or_default();
            let all: Vec<String> = out.listed(cancel).await?.into_iter().filter(|d| !system.contains(&d.as_str())).collect();
            if let Some(several) = Some(all).filter(|a| !a.is_empty()).and_then(|a| out.creds.backup_databases(&a, false)) {
                out.backup = several;
            }
        }
        Ok(out)
    }

    fn engine(&self) -> &str {
        &self.creds.engine
    }

    /// The databases of the server. Only plain names: whatever else is printed is no database Serve touches.
    async fn listed(&self, cancel: &Cancel) -> anyhow::Result<Vec<String>> {
        let out = self.inside.quiet(cancel, &format!("{} 2>/dev/null", self.creds.list_databases())).await?;
        Ok(out.lines().map(|l| l.trim().to_owned()).filter(|l| is_plain(l)).collect())
    }

    pub async fn save(&self, cancel: &Cancel, file: &Path, minutes: Option<i64>, low: bool) -> anyhow::Result<u64> {
        // Plain SQL is packed here: the images need no gzip for it.
        let gzip = matches!(self.engine(), "mysql" | "mariadb" | "clickhouse") && has_end(file, ".gz");
        self.inside.save(cancel, &self.backup.0, file, Saving { gzip, minutes, low }).await
    }

    /// psql or mysql as Serve, which reads SQL.
    fn client(&self, database: &str) -> String {
        let c = &self.creds;
        if c.engine == "postgres" {
            return format!("PGPASSWORD={} psql -X -v ON_ERROR_STOP=1 -q -U {} -d {}", sh(&c.password), sh(&c.username), sh(&pg_name(database)));
        }
        let to = if database.is_empty() { String::new() } else { format!(" {}", sh(database)) };
        format!("MYSQL_PWD={} {} -uroot{to}", sh(&c.password), c.engine)
    }

    async fn sql(&self, cancel: &Cancel, sql: &str) -> anyhow::Result<()> {
        let database = if self.engine() == "postgres" { "postgres" } else { "" };
        self.inside.feed(cancel, &self.client(database), Input::Text(&format!("{sql}\n")), None).await.map(drop)
    }

    /// Makes a database when it is not there; on MySQL the account apps connect with gets it.
    pub async fn ensure(&self, cancel: &Cancel, name: &str) -> anyhow::Result<()> {
        let text = |v: &str| v.replace('\'', "''");
        let sql = if self.engine() == "postgres" {
            format!("SELECT 'CREATE DATABASE {}' WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = '{}')\\gexec", text(&pg_ident(name)), text(name))
        } else {
            let user = &self.creds.username;
            let grant = if user.is_empty() || user == "root" { String::new() } else { format!(" GRANT ALL PRIVILEGES ON {}.* TO '{}'@'%';", my_ident(name), text(user)) };
            format!("CREATE DATABASE IF NOT EXISTS {};{grant}", my_ident(name))
        };
        self.sql(cancel, &sql).await
    }

    /// The command that takes this file.
    async fn command_for(&self, file: &Path) -> anyhow::Result<(String, Format)> {
        if let Some(why) = wrong_engine(self.engine(), file).await {
            bail!(why);
        }
        if self.own && self.engine() == "mongodb" && has_end(file, ".dir.tar.gz") {
            return Ok((self.creds.restore_folder(), Format::Folder));
        }
        if let Some(plain) = &self.plain {
            return Ok(if is_custom(file, is_packed(self.engine(), file)).await { (self.restore.clone(), Format::Custom) } else { (plain.clone(), Format::Plain) });
        }
        Ok((self.restore.clone(), Format::Own(extension(self.engine()))))
    }

    /// Accounts a restore never changes: Serve's own, and the engine's.
    fn protected(&self) -> Vec<String> {
        let own = if self.engine() == "postgres" { "postgres" } else { "root" };
        unique([self.creds.username.as_str(), own, POOLER_ROLE, REPLICA_ROLE].map(str::to_owned))
    }

    async fn sql_filter(&self, file: &Path, gzip: bool, log: &Journal, o: &Options) -> anyhow::Result<Filter> {
        let kind = Sql::of(self.engine()).expect("it has SQL dumps");
        let main = &self.creds.database;
        let plan = planned(kind, file, gzip).await?;
        let filter = Filter::new(
            kind,
            &plan,
            main,
            filter::Options {
                keep_names: o.keep_names,
                user: Some(self.creds.username.clone()),
                users: o.users,
                protect: self.protected(),
                only: Some(o.databases.clone()).filter(|d| !d.is_empty()),
                renames: o.renames.clone(),
            },
        );
        let named: Vec<&String> = plan.databases.iter().filter(|d| !d.is_empty()).collect();
        let all = named.iter().map(|d| d.as_str()).collect::<Vec<_>>().join(", ");
        log.line(&match named.len() {
            1 if o.keep_names => format!("The dump holds the database ({all}); each is restored as a database of its own."),
            n if n > 1 => format!("The dump holds {n} databases ({all}); each is restored as a database of its own."),
            1 if named[0] != main => format!("Restoring the dump's database {all} into {main}."),
            _ => format!("Restoring into {}.", if main.is_empty() { "the database" } else { main }),
        })
        .await;
        // The data goes into databases of the dump's names, and none is the one the connection URL names.
        let landed: Vec<&String> = named.iter().filter(|d| o.databases.is_empty() || o.databases.contains(d)).map(|d| o.renames.get(*d).unwrap_or(d)).collect();
        if o.keep_names
            && let Some(first) = landed.first()
            && !plan.databases.iter().any(String::is_empty)
            && !landed.contains(&main)
            && !landed.iter().any(|d| d.starts_with("serve_restore_"))
        {
            log.line(&format!(
                "The connection URL names {main}, which this dump does not fill. To connect to {first} instead, open Settings → Credentials and choose Use another."
            ))
            .await;
        }
        log.line(if o.users {
            "The dump's users, roles and rights are restored too, except Serve's own accounts, which stay as they are."
        } else {
            "Users, passwords, grants and system databases of the dump are left out, so the account Serve connects with stays as it is."
        })
        .await;
        Ok(filter)
    }

    /// Puts a dump back. Redis and Valkey restart to load it. The answer: the database that is the main one now, when
    /// the backup had none of the main one's name.
    pub async fn restore(&self, cancel: &Cancel, file: &Path, log: &Journal, o: &Options, touched: &Touched) -> anyhow::Result<Option<String>> {
        if !o.tables.is_empty() {
            return Box::pin(self.restore_tables(cancel, file, log, o, touched)).await.map(|()| None);
        }
        let (engine, inside) = (self.engine(), &self.inside);
        let gzip = is_packed(engine, file);
        let (mut command, format) = self.command_for(file).await?;
        // The dump's own database, which has no name in it, under another one.
        let renamed = o.renames.get("").filter(|n| !n.is_empty() && self.own && engine != "mongodb");
        if let Some(to) = renamed {
            self.ensure(cancel, to).await?;
            command = match format {
                Format::Custom => Creds { database: to.clone(), ..self.creds.clone() }.restore(),
                _ if engine == "postgres" => format!("{} -o /dev/null", self.client(to)),
                _ => self.client(to),
            };
        }
        if engine == "mongodb" {
            command += &namespaces(o);
        }
        log.line(&format!("Format: {format}{}", if gzip { " (gzip)" } else { "" })).await;
        let filter = if format == Format::Plain || matches!(engine, "mysql" | "mariadb") { Some(self.sql_filter(file, gzip, log, o).await?) } else { None };

        let targets: Vec<String> = match &filter {
            Some(f) => f.targets(),
            None if engine == "mongodb" => o.databases.iter().map(|d| o.renames.get(d).unwrap_or(d).clone()).collect(),
            None if is_sql(engine) => vec![renamed.unwrap_or(&self.creds.database).clone()],
            None => Vec::new(),
        };
        let touch = || drop(touched.set(if o.whole || targets.is_empty() { None } else { Some(targets.clone()) }));
        let mut main = None;
        // What it writes into is emptied first, and a whole backup empties the server: nothing of before is left.
        if let Some(system) = self.creds.system_databases().filter(|_| self.own) {
            let free = |d: &String| !d.is_empty() && !system.contains(&d.as_str());
            let listed = if o.whole { self.listed(cancel).await? } else { Vec::new() };
            let listed = listed.into_iter().filter(|d| !o.keep.contains(d));
            let empty: Vec<String> = unique(targets.iter().chain(&o.also_empty).cloned().chain(listed)).into_iter().filter(free).collect();
            if o.whole && is_sql(engine) && !targets.contains(&self.creds.database) {
                main = targets.iter().find(|d| free(d)).cloned();
            }
            touch();
            if !empty.is_empty() {
                log.line(&format!("Emptying {}: afterwards the server holds only what the backup holds", empty.join(", "))).await;
            }
            for d in &empty {
                inside.quiet(cancel, &self.creds.drop_database(d)).await?;
            }
            // The main one is there, empty, until the restore worked: a failed one leaves the service working.
            if is_sql(engine) {
                for d in unique(std::iter::once(&self.creds.database).chain(&targets).cloned()).iter().filter(|d| free(d)) {
                    self.ensure(cancel, d).await?;
                }
            }
            if let (Some(to), None) = (&main, renamed) {
                match format {
                    Format::Plain => command = format!("{} -o /dev/null", self.client(to)),
                    _ if engine != "postgres" => command = self.client(to),
                    _ => {}
                }
            }
            if let Some(create) = Some(&self.creds.database).filter(|d| free(d)).and_then(|d| self.creds.create_database(d)) {
                inside.quiet(cancel, &create).await?;
            }
        }
        touch();
        inside.feed(cancel, &command, Input::File { path: file, gzip, filter }, Some(log)).await?;
        if o.users && matches!(engine, "mysql" | "mariadb") {
            log.line("Restoring the dump's users and their rights; Serve's own accounts keep theirs").await;
            inside.feed(cancel, &self.client(""), Input::Text(&filter::merge_accounts(&self.protected(), &o.renames)), Some(log)).await?;
        }
        self.recount(cancel, log).await;
        // A backup of chosen databases has its users in the dump of "admin" inside it.
        if o.users && engine == "mongodb" && (self.own || !self.creds.username.is_empty()) {
            log.line("Restoring the users of the dump; the account Serve connects with keeps its password").await;
            let command = self.creds.restore_users(self.own && format == Format::Folder);
            inside.feed(cancel, &command, Input::File { path: file, gzip, filter: None }, Some(log)).await?;
        }
        if matches!(engine, "redis" | "valkey") {
            log.line("Restarting to load the dump").await;
            inside.docker.restart_container(&inside.container, Some(RestartContainerOptionsBuilder::default().t(30).build())).await?;
        }
        // The old main one goes now that the new one is in.
        if main.is_some() && main.as_ref() != Some(&self.creds.database) {
            inside.quiet(cancel, &self.creds.drop_database(&self.creds.database)).await?;
        }
        Ok(main)
    }

    /// InnoDB keeps the counts it saw while tables were empty until enough rows change: they are counted again,
    /// for the data page and for the engine's own plans.
    async fn recount(&self, cancel: &Cancel, log: &Journal) {
        if !matches!(self.engine(), "mysql" | "mariadb") {
            return;
        }
        let name = |column: &str| format!("'`', REPLACE({column}, '`', '``'), '`'");
        let list = format!(
            "SELECT CONCAT('ANALYZE TABLE ', {}, '.', {}, ';') FROM information_schema.tables WHERE table_type = 'BASE TABLE' AND table_schema NOT IN ('mysql', 'sys', 'information_schema', 'performance_schema')",
            name("table_schema"),
            name("table_name")
        );
        let client = self.client("");
        if let Err(e) = self.inside.quiet(cancel, &format!("{client} -N -B -e {} | {client} > /dev/null", sh(&list))).await {
            log.line(&format!("Recounting rows failed: {e}")).await;
        }
    }

    /// Only some tables: the chosen database goes into one for the moment, then its tables are copied with the
    /// engine's own dump: keys, indexes and data together. Tables of the same name are replaced, others stay.
    async fn restore_tables(&self, cancel: &Cancel, file: &Path, log: &Journal, o: &Options, touched: &Touched) -> anyhow::Result<()> {
        if !is_sql(self.engine()) {
            bail!("Restoring single tables works for Postgres, MySQL and MariaDB.");
        }
        let from = o.databases.first().cloned().unwrap_or_default();
        let to = match o.renames.get(&from).filter(|n| !n.is_empty()) {
            Some(new) => new.clone(),
            None if o.keep_names && !from.is_empty() => from.clone(),
            None => self.creds.database.clone(),
        };
        let part = format!("serve_restore_{}", hex::encode(rand::random::<[u8; 4]>()));
        let count = if o.tables.len() == 1 { "1 table".to_owned() } else { format!("{} tables", o.tables.len()) };
        log.line(&format!("Restoring {count} into {to}: {}", o.tables.join(", "))).await;
        let work = async {
            let only = Options {
                keep_names: true,
                databases: Some(from.clone()).filter(|d| !d.is_empty()).into_iter().collect(),
                renames: HashMap::from([(from.clone(), part.clone())]),
                ..Options::default()
            };
            self.restore(cancel, file, log, &only, &Touched::new()).await?;
            self.ensure(cancel, &to).await?;
            log.line(&format!("Copying the tables into {to}")).await;
            let _ = touched.set(Some(vec![to.clone()]));
            const SAFE: &str = "(set -o pipefail) 2>/dev/null && set -o pipefail";
            let c = &self.creds;
            let command = if c.engine == "postgres" {
                let tables = o.tables.iter().map(|t| format!("-t {}", sh(t))).collect::<Vec<_>>().join(" ");
                format!(
                    "{SAFE}; PGPASSWORD={} pg_dump -U {} -d {} --clean --if-exists --no-owner --no-privileges {tables} | {}",
                    sh(&c.password),
                    sh(&c.username),
                    sh(&pg_name(&part)),
                    self.client(&to)
                )
            } else {
                let (dump, gtid) = if c.engine == "mariadb" { ("$(command -v mariadb-dump || echo mysqldump)", "") } else { ("mysqldump", " --set-gtid-purged=OFF") };
                let tables = o.tables.iter().map(|t| sh(t)).collect::<Vec<_>>().join(" ");
                format!("{SAFE}; export MYSQL_PWD={}; {dump} -uroot --single-transaction{gtid} {} {tables} | {}", sh(&c.password), sh(&part), self.client(&to))
            };
            self.inside.feed(cancel, &command, Input::Nothing, Some(log)).await?;
            self.recount(cancel, log).await;
            anyhow::Ok(())
        };
        let done = work.await;
        let drop = if self.engine() == "postgres" {
            format!("DROP DATABASE IF EXISTS {} WITH (FORCE);", pg_ident(&part))
        } else {
            format!("DROP DATABASE IF EXISTS {};", my_ident(&part))
        };
        // Also when it was stopped.
        let _ = self.sql(&Cancel::default(), &drop).await;
        done
    }
}

/// mongorestore's flags for chosen databases and new names.
fn namespaces(o: &Options) -> String {
    let all = |name: &str| sh(&format!("{name}.*"));
    let only = o.databases.iter().filter(|d| !d.is_empty()).map(|d| format!(" --nsInclude={}", all(d)));
    let mut renames: Vec<_> = o.renames.iter().filter(|(from, to)| !from.is_empty() && !to.is_empty() && from != to).collect();
    renames.sort();
    only.chain(renames.into_iter().map(|(from, to)| format!(" --nsFrom={} --nsTo={}", all(from), all(to)))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for good in ["app", "a-b$1", "_x", "9"] {
            assert!(is_free_name(good), "{good}");
        }
        for bad in ["", "postgres", "-a", "a b", "a'b", "admin", &"x".repeat(64)] {
            assert!(!is_free_name(bad), "{bad}");
        }
        let o = Options { databases: vec!["a".into(), String::new()], renames: HashMap::from([("a".into(), "b".into()), ("c".into(), "c".into())]), ..Options::default() };
        assert_eq!(namespaces(&o), " --nsInclude='a.*' --nsFrom='a.*' --nsTo='b.*'");
    }
}
