//! The maintenance page, the containers of a service, and the backups of a compose stack.

use std::collections::BTreeMap;

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, confirm_yes, find_storage, is_list_only, names, names_of};
use crate::{
    api::{Json, empty, p},
    app::{App, Kind, kind_of, or},
    config::var,
    errors::{Result, usage},
    ui,
};

/* Maintenance */

/// Show, turn on or turn off the maintenance page
///
/// While maintenance is on, visitors of the service's domains get a maintenance page instead of the app (addresses passed with
/// --allow still reach it). Without on or off, shows whether it is on. Works on the linked service, or --service.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve maintenance\n  serve maintenance on --message \"Back at 14:00 UTC\"\n  serve maintenance on --allow 203.0.113.7\n  serve maintenance off"
)]
pub struct Maintenance {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<MaintenanceCommand>,
}

#[derive(Subcommand)]
enum MaintenanceCommand {
    /// Show the maintenance page instead of the app
    ///
    /// Turn the maintenance page on. --title and --message change its text (kept for next time); --allow lets addresses through
    /// (replaces the list).
    #[command(after_help = "Examples:\n  serve maintenance on\n  serve maintenance on web --message \"Upgrading the database, back soon\"")]
    On {
        #[arg(value_name = "SERVICE")]
        name: Option<String>,
        /// The page's title
        #[arg(long)]
        title: Option<String>,
        /// The page's message
        #[arg(long, short)]
        message: Option<String>,
        /// IP addresses or ranges that still reach the app (comma separated)
        #[arg(long, value_delimiter = ',')]
        allow: Option<Vec<String>>,
    },
    /// Serve the app again
    #[command(after_help = "Examples:\n  serve maintenance off")]
    Off {
        #[arg(value_name = "SERVICE")]
        name: Option<String>,
    },
}

impl Maintenance {
    pub fn run(self, app: &App) -> Result {
        let (name, body, done) = match self.command {
            None => return show(app, self.out.json),
            Some(MaintenanceCommand::On { name, title, message, allow }) => {
                let mut body = json!({ "enabled": true });
                for (key, value) in [("title", title), ("message", message)] {
                    if let Some(v) = value {
                        body[key] = v.into();
                    }
                }
                if let Some(a) = allow {
                    body["allow"] = a.into_iter().filter(|a| !a.trim().is_empty()).collect();
                }
                (name, body, "on")
            }
            Some(MaintenanceCommand::Off { name }) => (name, json!({ "enabled": false }), "off"),
        };
        is_list_only(self.out.json)?;
        app.set_service(name)?;
        let s = app.target(Kind::Any)?;
        if s.s("type") == "database" {
            bail!("{} is a database: it has no web page to put in maintenance", s.s("name"));
        }
        app.api()?.put(&format!("/services/{}/maintenance", p(s.s("id"))), &body)?;
        let more = if done == "on" { ": visitors see the maintenance page." } else { "." };
        ui::success(&format!("Maintenance is {done} for {}{more}", ui::bold(s.s("name"))));
        Ok(())
    }
}

fn show(app: &App, json: bool) -> Result {
    let s = app.target(Kind::Any)?;
    let m = &s["maintenance"];
    if json {
        return ui::json(&if m.is_object() { m.clone() } else { json!({ "enabled": false, "title": "", "message": "", "allow": [], "since": null }) });
    }
    if !m.yes("enabled") {
        ui::out(&format!("Maintenance is off for {}.", s.s("name")));
        return Ok(());
    }
    ui::out(&format!("Maintenance is {} for {}.", ui::out_bold("on"), s.s("name")));
    ui::pairs([
        ("Title", m.s("title").into()),
        ("Message", m.s("message").into()),
        ("Allowed", m.texts("allow").join(", ")),
        ("Since", m.text("since").map(ui::ago).unwrap_or_default()),
    ]);
    Ok(())
}

/* Containers */

/// List the service's containers, or restart one
///
/// List the containers of the linked service (or --service): replicas of an app, the services of a compose stack, a database and
/// its helpers.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve containers\n  serve containers --service shop-stack --json\n  serve containers restart worker")]
pub struct Containers {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<ContainersCommand>,
}

#[derive(Subcommand)]
enum ContainersCommand {
    /// List the service's containers
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Restart one container, without a deployment
    ///
    /// Restart one container of the service: by its id (or the start of it), its name, or the compose service it runs. The rest of
    /// the service keeps running.
    #[command(after_help = "Examples:\n  serve containers restart worker\n  serve containers restart 3f2a9c1b")]
    Restart { container: String },
}

pub fn containers(app: &App, s: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&format!("/services/{}/containers", p(s.s("id"))), "containers")
}

/// By its name or id, its compose service, or the start of its id.
pub fn pick_container<'a>(all: &'a [Value], name: &str, service: &str) -> Result<&'a Value> {
    let ways: [&dyn Fn(&&Value) -> bool; 3] =
        [&|c| c.s("name") == name || c.s("id") == name, &|c| c.text("composeService") == Some(name), &|c| name.len() >= 4 && c.s("id").starts_with(name)];
    let found = ways.iter().map(|way| all.iter().filter(way).collect::<Vec<_>>()).find(|f| !f.is_empty()).unwrap_or_default();
    match found[..] {
        [one] => Ok(one),
        [] if all.is_empty() => bail!("{service} has no containers"),
        [] => bail!("{service} has no container \"{name}\". It has: {}", names(all)),
        _ => {
            let lines: String = found.iter().map(|c| format!("\n  {}  {}", c.s("name"), c.s("id"))).collect();
            Err(usage(format!("{} containers match \"{name}\". Name one:{lines}", found.len())))
        }
    }
}

impl Containers {
    pub fn run(self, app: &App) -> Result {
        let json = match self.command {
            Some(ContainersCommand::Restart { container }) => {
                is_list_only(self.out.json)?;
                let s = app.target(Kind::Any)?;
                let all = containers(app, &s)?;
                let c = pick_container(&all, &container, s.s("name"))?;
                app.api()?.post(&format!("/services/{}/containers/{}/restart", p(s.s("id")), p(c.s("id"))), &empty())?;
                ui::success(&format!("Restarted {}.", ui::bold(c.s("name"))));
                return Ok(());
            }
            Some(ContainersCommand::Ls(out)) => out.json || self.out.json,
            None => self.out.json,
        };
        let s = app.target(Kind::Any)?;
        let all = containers(app, &s)?;
        if json {
            return ui::json(&all.into());
        }
        if all.is_empty() {
            ui::info(&format!("{} has no containers. Is it deployed? See `serve status`.", s.s("name")));
            return Ok(());
        }
        // Only the containers of a stack have a compose service.
        let (mut headers, in_stack) = (vec!["NAME", "STATE", "STATUS", "IMAGE", "ID"], all.iter().any(|c| c.text("composeService").is_some()));
        let mut rows: Vec<Vec<String>> =
            all.iter().map(|c| vec![c.s("name").into(), ui::status(c.s("state")), c.s("status").into(), c.s("image").into(), c.s("id").into()]).collect();
        if in_stack {
            headers.insert(1, "SERVICE");
            rows.iter_mut().zip(&all).for_each(|(row, c)| row.insert(1, c.s("composeService").into()));
        }
        ui::table(&headers, rows);
        Ok(())
    }
}

/* Backups of a stack */

/// List and set up backups of a compose stack's databases, volumes and folders
///
/// List what a compose stack (or an app) backs up: a database container (db:<compose service>), a volume (volume:<name>) or a
/// folder (dir:<path>), with each one's schedule, how many backups are kept and where. Subcommands set one up, change it and stop
/// it. Works on the linked service, the one named, or --service. Backups of a Serve database are under serve db backups.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve compose-backups\n  serve compose-backups set db:postgres --schedule '0 3 * * *' --retention 14\n  serve compose-backups rm volume:uploads"
)]
pub struct ComposeBackups {
    #[arg(value_name = "SERVICE")]
    name: Option<String>,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<ComposeBackupsCommand>,
}

#[derive(Subcommand)]
enum ComposeBackupsCommand {
    /// Print the list (the same as compose-backups alone)
    #[command(visible_alias = "list")]
    Ls {
        #[arg(value_name = "SERVICE")]
        name: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    Set(SetBackup),
    /// Stop backing up part of a compose stack
    ///
    /// Stop backing up a database container, volume or folder of the stack. Backups already taken stay until they are deleted. Asks
    /// first unless --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve compose-backups rm volume:uploads\n  serve compose-backups rm db:postgres --yes")]
    Rm {
        #[arg(value_parser = backup_key)]
        backup: String,
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
    },
}

/// Set up or change a backup of a compose stack
///
/// Set up a backup (made when missing; manual until it has a schedule) or change one. The backup is db:<compose service> (a
/// database container: a dump), volume:<name> or dir:<path> (a folder the stack mounts). Only the flags you pass change.
///
/// Changing backups needs an admin of the organization.
#[derive(Args)]
#[command(
    visible_alias = "add",
    after_help = "Examples:\n  serve compose-backups set db:postgres --schedule '0 3 * * *'\n  serve compose-backups set volume:uploads --bucket backups --retention-s3 30\n  SERVE_BACKUP_PASSPHRASE=... serve compose-backups set dir:/srv/data --encrypt"
)]
struct SetBackup {
    #[arg(value_parser = backup_key)]
    backup: String,
    /// Cron expression for automatic backups
    #[arg(long, conflicts_with = "no_schedule", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    schedule: Option<String>,
    /// Stop automatic backups (manual only)
    #[arg(long)]
    no_schedule: bool,
    /// Backups kept on the server (1 to 365)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=365))]
    retention: Option<u32>,
    /// Backups kept in the bucket (1 to 3650)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=3650))]
    retention_s3: Option<u32>,
    /// S3 storage for backups (name or id; none to stop)
    #[arg(long, value_name = "NAME")]
    bucket: Option<String>,
    /// Also copy each backup to this S3 storage (repeat; none for no copies)
    #[arg(long, value_name = "NAME")]
    copy_to: Vec<String>,
    /// With a bucket, also keep backups on the server (--local=false: in the bucket only)
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    local: Option<bool>,
    /// Minutes a dump may take (0: no limit)
    #[arg(long, value_parser = clap::value_parser!(u32).range(..=10080))]
    timeout: Option<u32>,
    /// Dump at the lowest CPU priority (database dumps)
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    low_priority: Option<bool>,
    /// Encrypt backups with --passphrase or SERVE_BACKUP_PASSPHRASE (8 or more characters)
    #[arg(long, conflicts_with = "no_encryption")]
    encrypt: bool,
    /// The passphrase for --encrypt
    #[arg(long, requires = "encrypt")]
    passphrase: Option<String>,
    /// Stop encrypting backups
    #[arg(long)]
    no_encryption: bool,
}

fn backup_key(key: &str) -> Result<String, String> {
    match key.split_once(':') {
        Some(("db" | "volume" | "dir", name)) if !name.is_empty() => Ok(key.to_owned()),
        _ => Err("write db:<compose service>, volume:<volume name> or dir:<path>".into()),
    }
}

/// The "/" of a folder is part of the key, so it goes as %2F.
fn backup_path(s: &Value, key: &str) -> String {
    format!("/services/{}/compose-backups/{}", p(s.s("id")), p(key))
}

fn with_backups(app: &App, name: Option<String>) -> Result<Value> {
    app.set_service(name)?;
    let s = app.target(Kind::Any)?;
    if !matches!(s.s("type"), "compose" | "app") {
        bail!("{} is a {}: these backups are for compose stacks and apps. Back up a database with `serve db backups`", s.s("name"), kind_of(&s));
    }
    Ok(s)
}

impl ComposeBackups {
    pub fn run(self, app: &App) -> Result {
        match self.command {
            None => list_backups(app, self.name, self.out.json),
            Some(ComposeBackupsCommand::Ls { name, out }) => list_backups(app, name, out.json || self.out.json),
            Some(ComposeBackupsCommand::Set(c)) => {
                is_list_only(self.out.json)?;
                c.run(app)
            }
            Some(ComposeBackupsCommand::Rm { backup, yes }) => {
                is_list_only(self.out.json)?;
                let s = with_backups(app, None)?;
                confirm_yes(&format!("Stop backing up {backup} of {}? Backups already taken stay.", s.s("name")), "stop the backup", yes)?;
                app.api()?.delete(&backup_path(&s, &backup))?;
                ui::success(&format!("Stopped backing up {} of {}.", ui::bold(&backup), s.s("name")));
                Ok(())
            }
        }
    }
}

fn list_backups(app: &App, name: Option<String>, json: bool) -> Result {
    let s = with_backups(app, name)?;
    let all = app.api()?.one(&format!("/services/{}/compose-backups", p(s.s("id"))), "backups")?;
    if json {
        return ui::json(&if all.is_null() { empty() } else { all });
    }
    let all: BTreeMap<&String, &Value> = all.as_object().into_iter().flatten().collect();
    if all.is_empty() {
        let name = s.s("name");
        ui::info(&format!("{name} backs up nothing. Add a backup with `serve compose-backups set <db:service | volume:name | dir:path> -s {name}`."));
        return Ok(());
    }
    let storages = if all.values().any(|b| b.text("s3DestinationId").is_some()) { names_of(app, "/s3-destinations", "destinations") } else { Default::default() };
    let rows = all.iter().map(|(key, b)| {
        let (mut kept, mut bucket) = (b.int("retention").to_string(), String::new());
        if let Some(id) = b.text("s3DestinationId") {
            bucket = storages.get(id).map_or(id, String::as_str).to_owned();
            if b["retentionS3"].is_number() {
                kept += &format!(" ({} in S3)", b.int("retentionS3"));
            }
            if b["local"] == false {
                bucket += " only";
            }
        }
        vec![key.to_string(), or(b.s("schedule"), &ui::out_dim("manual")).to_owned(), kept, bucket, if b.yes("encrypted") { "yes".into() } else { String::new() }]
    });
    ui::table(&["BACKUP", "SCHEDULE", "KEPT", "S3", "ENCRYPTED"], rows.collect());
    Ok(())
}

/// The passphrase for backups, from the flag or the environment.
pub fn passphrase(flag: Option<String>) -> Option<String> {
    flag.filter(|f| !f.is_empty()).or_else(|| var("SERVE_BACKUP_PASSPHRASE"))
}

pub fn new_passphrase(flag: Option<String>) -> Result<String> {
    passphrase(flag).filter(|p| p.len() >= 8).ok_or_else(|| usage("--encrypt needs a passphrase of 8 characters or more: --passphrase or SERVE_BACKUP_PASSPHRASE"))
}

impl SetBackup {
    fn run(self, app: &App) -> Result {
        let mut body = empty();
        let numbers = [("retention", self.retention), ("retentionS3", self.retention_s3), ("timeoutMinutes", self.timeout)];
        for (key, n) in numbers {
            if let Some(n) = n {
                body[key] = if n == 0 { Value::Null } else { n.into() };
            }
        }
        for (key, on) in [("local", self.local), ("lowPriority", self.low_priority)] {
            if let Some(on) = on {
                body[key] = on.into();
            }
        }
        if self.schedule.is_some() || self.no_schedule {
            body["schedule"] = self.schedule.into();
        }
        if self.encrypt {
            body["passphrase"] = new_passphrase(self.passphrase)?.into();
        } else if self.no_encryption {
            body["passphrase"] = Value::Null;
        }
        let s = with_backups(app, None)?;
        if let Some(name) = self.bucket {
            body["s3DestinationId"] = if matches!(name.as_str(), "" | "none") { Value::Null } else { find_storage(app, &name)?.into() };
        }
        if !self.copy_to.is_empty() {
            body["copyDestinationIds"] = self.copy_to.iter().filter(|n| *n != "none").map(|n| find_storage(app, n)).collect::<Result<Vec<_>>>()?.into();
        }
        app.api()?.put(&backup_path(&s, &self.backup), &body)?;
        ui::success(&format!("Saved the backup {} of {}.", ui::bold(&self.backup), s.s("name")));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_container() {
        let all = [json!({ "id": "abcd1234", "name": "shop-web-1", "composeService": "web" }), json!({ "id": "abcd9999", "name": "shop-db-1", "composeService": "db" })];
        let find = |name| pick_container(&all, name, "shop").map(|c| c.s("name").to_owned());
        assert_eq!((find("db").unwrap(), find("abcd12").unwrap()), ("shop-db-1".into(), "shop-web-1".into()));
        assert!(find("abcd").unwrap_err().to_string().contains("2 containers match"));
        assert!(find("abc").unwrap_err().to_string().contains("It has: shop-web-1, shop-db-1"));
    }

    #[test]
    fn knows_what_can_be_backed_up() {
        assert!(["db:postgres", "volume:data", "dir:/srv/a b"].iter().all(|k| backup_key(k).is_ok()));
        assert!(["postgres", "db:", "file:/a"].iter().all(|k| backup_key(k).is_err()));
        assert_eq!(backup_path(&json!({ "id": "s" }), "dir:/srv/a b"), "/services/s/compose-backups/dir%3A%2Fsrv%2Fa%20b");
    }
}
