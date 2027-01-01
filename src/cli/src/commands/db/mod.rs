//! `serve db`: databases.

use std::{fs::File, path::Path};

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand, ValueEnum};
use reqwest::{Method, blocking::Body};
use serde_json::{Value, json};

use super::{Output, confirm_typed, confirm_yes, find_storage, names, services::made, stack::passphrase, upper, variables::NO_SECRETS, wait_for};
use crate::{
    api::{Ask, Json, empty, p},
    app::{App, Kind, kind_of, or},
    complete,
    errors::{Result, usage},
    ui,
};

mod backups;
mod branches;
mod data;
mod replicas;
mod settings;
mod users;

/// Work with databases
#[derive(Subcommand)]
pub enum Db {
    /// Print the connection string of a database
    ///
    /// Print the connection string of a database: the linked service when it is a database, else one picked from its environment (or
    /// --service).
    ///
    /// The address works from other services on the same Serve network. --public prints the address that works from outside, when the
    /// database has a public port or a domain.
    #[command(after_help = "Examples:\n  serve db url\n  serve db url postgres\n  serve db url --service postgres --public")]
    Url {
        #[command(flatten)]
        of: Named,
        /// The address that works from outside the server
        #[arg(long)]
        public: bool,
    },
    Create(Create),
    Backups(backups::Backups),
    Import(Import),
    Query(data::Query),
    Tables(data::Tables),
    Users(users::Users),
    /// Change the main password of a database
    ///
    /// Change the password of the database's main login to a new random one. The password is changed inside the running database, which
    /// then restarts. Services that use it get the new value on their next deploy: redeploy them (see serve db dependents).
    ///
    /// Asks first unless --yes. --show prints the new connection string.
    #[command(after_help = "Examples:\n  serve db password postgres\n  serve db password --yes --show")]
    Password {
        #[command(flatten)]
        of: Named,
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
        /// Print the new connection string
        #[arg(long)]
        show: bool,
    },
    Branches(branches::Branches),
    Replicas(replicas::Replicas),
    /// List the services that use a database
    ///
    /// List the services in the database's environment whose variables point at it (like ${{postgres.DATABASE_URL}}).
    #[command(after_help = "Examples:\n  serve db dependents\n  serve db dependents postgres --json")]
    Dependents {
        #[command(flatten)]
        of: Named,
        #[command(flatten)]
        out: Output,
    },
    Config(settings::Config),
    /// Restart a database with its saved settings
    ///
    /// Restart the database so settings saved without --apply (serve db config, serve db public) take effect. The database is the linked
    /// one, the one named, or --service.
    #[command(after_help = "Examples:\n  serve db apply\n  serve db apply postgres")]
    Apply(Named),
    Public(settings::Public),
    Domain(settings::Domain),
}

/// The database a command works on, as its argument.
#[derive(Args)]
pub struct Named {
    #[arg(value_name = "DATABASE")]
    name: Option<String>,
}

/// The one that was named, --service, the linked one, or one next to the linked app.
fn target(app: &App, name: Option<String>) -> Result<Value> {
    app.set_service(name)?;
    let s = app.target(Kind::Database)?;
    if s.s("type") != "database" {
        bail!("{} is not a database (it is a {})", s.s("name"), kind_of(&s));
    }
    Ok(s)
}

/// A path of the API below a database.
fn at(s: &Value, rest: &str) -> String {
    format!("/services/{}/{rest}", p(s.s("id")))
}

fn engine_label(engine: &str) -> &str {
    match engine {
        "postgres" => "PostgreSQL",
        "mysql" => "MySQL",
        "mariadb" => "MariaDB",
        "mongodb" => "MongoDB",
        "redis" => "Redis",
        "valkey" => "Valkey",
        "influxdb" => "InfluxDB",
        "clickhouse" => "ClickHouse",
        other => other,
    }
}

impl Db {
    pub fn run(self, app: &App) -> Result {
        match self {
            Self::Url { of, public } => url(app, of.name, public),
            Self::Create(c) => c.run(app),
            Self::Backups(c) => c.run(app),
            Self::Import(c) => c.run(app),
            Self::Query(c) => c.run(app),
            Self::Tables(c) => c.run(app),
            Self::Users(c) => c.run(app),
            Self::Password { of, yes, show } => password(app, of.name, yes, show),
            Self::Branches(c) => c.run(app),
            Self::Replicas(c) => c.run(app),
            Self::Dependents { of, out } => dependents(app, of.name, out.json),
            Self::Config(c) => c.run(app),
            Self::Apply(of) => {
                let s = target(app, of.name)?;
                let r = app.api()?.post(&at(&s, "database/apply"), &empty())?;
                ui::success(&format!("Restarting {} with its saved settings.", ui::bold(s.s("name"))));
                if let Some(id) = r.text("id") {
                    ui::line(&ui::dim(&format!("Follow it with: serve logs --build {id} -f")));
                }
                Ok(())
            }
            Self::Public(c) => c.run(app),
            Self::Domain(c) => c.run(app),
        }
    }
}

/// For a database that nothing outside can reach.
fn is_private(s: &Value) -> anyhow::Error {
    let n = s.s("name");
    anyhow!("{n} cannot be reached from outside: open a public port with `serve db public on -s {n}`, or put it on a domain with `serve db domain <hostname> -s {n}`")
}

fn url(app: &App, name: Option<String>, public: bool) -> Result {
    let s = target(app, name)?;
    let c = app.api()?.one(&at(&s, "connection"), "connection")?;
    let (url, is_hidden) = if public {
        (c.text("publicUrl"), c["publicPort"].is_number() || c.text("domain").is_some())
    } else {
        (c["variables"].text("DATABASE_URL"), c["variables"]["HOST"].is_string())
    };
    match url {
        Some(u) => ui::out(u),
        // The address has the password, so it is left out without the right to see it.
        None if is_hidden => bail!(NO_SECRETS),
        None if public => return Err(is_private(&s)),
        None => bail!("{} has no connection string", s.s("name")),
    }
    Ok(())
}

fn password(app: &App, name: Option<String>, yes: bool, show: bool) -> Result {
    let s = target(app, name)?;
    let question = format!("Change the password of {}? Services that use it need a redeploy afterwards.", s.s("name"));
    confirm_yes(&question, "change the password", yes)?;
    let r = app.api()?.post(&at(&s, "database/password"), &empty())?;
    ui::success(&format!("Changed the password of {}. It restarts with the new one.", ui::bold(s.s("name"))));
    if let Some(first) = r.list("dependents").first() {
        ui::warn(&format!(
            "These services get the new password on their next deploy: {}. Redeploy them, like `serve redeploy -s {}`.",
            names(r.list("dependents")),
            first.s("name")
        ));
    }
    if show { url(app, None, false) } else { Ok(()) }
}

fn dependents(app: &App, name: Option<String>, json: bool) -> Result {
    let s = target(app, name)?;
    let all = app.api()?.list(&at(&s, "database/dependents"), "dependents")?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("No service uses {}.", s.s("name")));
        return Ok(());
    }
    ui::table(&["NAME", "STATUS", "ID"], all.iter().map(|d| vec![d.s("name").into(), ui::status(d.s("status")), d.s("id").into()]).collect());
    Ok(())
}

/* A new one */

#[derive(Clone, Copy, ValueEnum)]
enum Engine {
    #[value(aliases = ["postgresql", "pg"])]
    Postgres,
    Mysql,
    #[value(alias = "maria")]
    Mariadb,
    #[value(alias = "mongo")]
    Mongodb,
    Redis,
    Valkey,
    #[value(alias = "influx")]
    Influxdb,
    Clickhouse,
}

/// Create a database
///
/// Create a database and start it.
///
/// It goes in the linked project and environment, or --project and --env (asked when there is a terminal and no link). --name defaults to
/// the engine's name; Serve adds a number when the name is taken. --version picks the image version (like 17-alpine for PostgreSQL); a
/// version Serve does not offer is refused before anything starts. --server picks the server when there are several.
///
/// Its connection string is then printed by serve db url <name>.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve db create postgres\n  serve db create redis --name cache\n  serve db create mysql --project shop --env staging --version 8.4")]
pub struct Create {
    #[arg(ignore_case = true)]
    engine: Engine,
    /// The database's name (default: the engine)
    #[arg(long)]
    name: Option<String>,
    /// The image version, like 17-alpine (default: Serve's choice)
    #[arg(long)]
    version: Option<String>,
    /// Project name or id (default: the linked one)
    #[arg(long, short, value_name = "NAME")]
    project: Option<String>,
    /// The server (name or id) to run it on
    #[arg(long, value_name = "NAME", add = complete::for_servers())]
    server: Option<String>,
    /// Print the new service as JSON
    #[arg(long)]
    json: bool,
}

impl Create {
    fn run(self, app: &App) -> Result {
        let api = app.api()?;
        let engine = self.engine.to_possible_value().map(|v| v.get_name().to_owned()).unwrap_or_default();
        app.set_project(&self.project);
        let link = app.link(&app.dir.borrow())?;
        let (project, project_name) = match (app.project_asked(), &link) {
            (Some(name), _) => {
                let found = app.find_project(&name)?;
                (found.s("id").to_owned(), found.s("name").to_owned())
            }
            (None, Some(l)) => (l.project_id.clone(), l.project_name.clone()),
            (None, None) if !ui::is_interactive() => return Err(usage("this folder is not linked to a project. Pass --project (and --env)")),
            (None, None) => {
                let found = app.pick_project()?;
                (found.s("id").to_owned(), found.s("name").to_owned())
            }
        };
        if let Some(l) = link.filter(|l| l.project_id == project && app.environment_asked().is_none()) {
            app.set_environment(&l.environment_id);
        }
        let env = app.pick_environment(&project)?;
        let server = app.pick_server(self.server.as_deref())?;
        let name = self.name.filter(|n| !n.is_empty()).unwrap_or_else(|| engine.clone());
        let mut body = json!({ "type": "database", "projectId": project, "environmentId": env["id"], "name": name, "engine": engine });
        if !server.is_empty() {
            body["serverId"] = server.into();
        }
        // Serve takes its usual version when it does not offer the one that was asked for. So with --version the database starts
        // after the version was looked at.
        let version = self.version.filter(|v| !v.is_empty());
        match &version {
            Some(v) => body["version"] = v.clone().into(),
            None => body["deploy"] = true.into(),
        }
        let id = made(&api.post("/services", &body)?, "database")?;
        let s = api.service(&id)?;
        let (has, label) = (s["database"].s("version"), engine_label(&engine));
        if let Some(want) = version {
            if has != want {
                if let Err(e) = api.delete(&format!("/services/{}", p(&id))) {
                    bail!("{label} has no version \"{want}\" here, and the database made for it could not be removed ({e}). Delete {} in the dashboard", s.s("name"));
                }
                bail!("{label} has no version \"{want}\" here (the default is {has}). Nothing was created");
            }
            api.post(&at(&s, "deploy"), &empty()).map_err(|e| anyhow!("created {0}, but it could not start: {e}. Start it with `serve start -s {0}`", s.s("name")))?;
        }
        if self.json {
            return ui::json(&s);
        }
        let label = format!("{label} {has}");
        ui::success(&format!("Created the {} database {} in {} / {}. It is starting.", label.trim(), ui::bold(s.s("name")), or(&project_name, s.s("project")), env.s("name")));
        ui::line(&ui::dim(&format!("Print its connection string with `serve db url {}`.", s.s("name"))));
        Ok(())
    }
}

/* A dump from elsewhere */

/// Replace a database's data with a dump from a file, a URL or S3
///
/// Restore a dump into the database, replacing its data. The source is a file on this computer (uploaded), an http(s) URL, or
/// s3://<storage>/<key> where <storage> is the name, id or bucket of one of the organization's S3 storages (Settings) and <key> the
/// object's path in the bucket. An encrypted dump (.enc) takes --passphrase or SERVE_BACKUP_PASSPHRASE.
///
/// The current data is backed up first unless --no-backup. --users also restores the database's users and roles. Asks for the database's
/// name unless --yes. --wait waits until the restore ends. The database is the linked one, or --service.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve db import ./dump.sql.gz --wait\n  serve db import https://example.com/dump.sql.gz --wait\n  serve db import s3://backups/old/app.dump -s postgres --yes"
)]
pub struct Import {
    #[arg(value_name = "FILE_OR_URL")]
    from: String,
    /// Do not ask for the database's name
    #[arg(long, short)]
    yes: bool,
    /// Wait until the restore ends
    #[arg(long)]
    wait: bool,
    /// Do not back up the current data first
    #[arg(long)]
    no_backup: bool,
    /// Also restore the dump's users and passwords
    #[arg(long)]
    users: bool,
    /// Passphrase of an encrypted dump (.enc)
    #[arg(long)]
    passphrase: Option<String>,
}

impl Import {
    fn run(self, app: &App) -> Result {
        let (from, lower) = (self.from.as_str(), self.from.to_lowercase());
        let source = if lower.starts_with("http://") || lower.starts_with("https://") {
            Some(json!({ "kind": "url", "url": from }))
        } else if lower.starts_with("s3://") {
            let (storage, key) = from[5..].split_once('/').map(|(s, k)| (s, k.trim_start_matches('/'))).unwrap_or_default();
            if storage.is_empty() || key.is_empty() {
                return Err(usage("write an S3 source as s3://<storage>/<key>"));
            }
            Some(json!({ "kind": "s3", "destinationId": find_storage(app, storage)?, "key": key }))
        } else if Path::new(from).is_file() {
            None
        } else {
            return Err(usage(format!("the source is a file, an http(s) URL or s3://<storage>/<key> ({from} was not found)")));
        };
        let s = target(app, None)?;
        let name = s.s("name");
        if !self.yes {
            ui::warn(&format!("This replaces the data of {name} with the dump{}.", if self.no_backup { "" } else { " (it is backed up first)" }));
        }
        confirm_typed("replace its data", name, self.yes)?;
        let (api, pass) = (app.api()?, passphrase(self.passphrase));
        let r = match source {
            Some(source) => {
                let mut body = json!({ "source": source, "backupFirst": !self.no_backup, "users": self.users });
                if let Some(t) = pass {
                    body["passphrase"] = t.into();
                }
                api.post(&at(&s, "database/import"), &body)?
            }
            None => {
                let (file, title) = (File::open(from)?, Path::new(from).file_name().unwrap_or_default().to_string_lossy().into_owned());
                let size = file.metadata()?.len();
                let mut query = vec![("filename", title.clone())];
                query.extend((!self.no_backup).then(|| ("backupFirst", "1".into())));
                query.extend(self.users.then(|| ("users", "1".into())));
                ui::info(&format!("Uploading {title} ({})", ui::bytes(i64::try_from(size)?)));
                let bar = ui::Progress::new("  Uploading", i64::try_from(size)?);
                // Sent as it is read, so its size does not matter here.
                let r = api.call(
                    Method::POST,
                    &at(&s, "backups/import"),
                    Ask {
                        query: &query,
                        body: Some((Body::sized(bar.wrap(file), size), "application/octet-stream", None)),
                        header: pass.map(|t| ("X-Backup-Passphrase", t)),
                        ..Ask::default()
                    },
                );
                bar.end();
                r?
            }
        };
        let (id, hint) = (r.s("id"), format!("see `serve db backups -s {name}`"));
        if !self.wait || id.is_empty() {
            ui::success(&format!("Started importing into {}. {}.", ui::bold(name), upper(&hint)));
            return Ok(());
        }
        let done = wait_for(app, &format!("Importing into {name}"), &hint, || {
            let b = backups::find(app, &s, id)?;
            let is_over = b.s("status") == "failed" || matches!(b.s("restoreStatus"), "success" | "failed");
            Ok(is_over.then_some(b))
        })?;
        let Some(b) = done else { return Ok(()) };
        if b.s("status") == "failed" {
            bail!("the import failed: {}", or(b.s("error"), "see the backup's log in the dashboard"));
        }
        if b.s("restoreStatus") == "failed" {
            bail!("the dump was downloaded but restoring it failed. See the backup's log in the dashboard: {}", app.page_of(&s)?);
        }
        ui::success(&format!("Imported the dump into {}.", ui::bold(name)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_engines_of_the_server() {
        let theirs: Value = serde_json::from_str(include_str!("../../../../server/src/databases/engines.json")).unwrap();
        for e in theirs.as_array().unwrap() {
            assert!(Engine::from_str(e.s("engine"), false).is_ok(), "{}", e.s("engine"));
            assert_eq!(engine_label(e.s("engine")), e.s("label"));
        }
        assert_eq!(theirs.as_array().unwrap().len(), Engine::value_variants().len());
    }
}
