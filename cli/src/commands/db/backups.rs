//! Backups of a database.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{at, target};
use crate::{
    api::{Json, empty, p},
    app::{App, or},
    commands::{
        Output, confirm_name, confirm_typed, find_storage, is_list_only,
        stack::{new_passphrase, passphrase},
        upper, wait_for,
    },
    errors::{Result, usage},
    text::{first_line, hex},
    ui,
};

/// List, make, restore and delete backups of a database
///
/// List the backups of the database, newest first: the linked one, the one you name, or --service. Subcommands make a backup now, restore
/// one and delete one.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve db backups\n  serve db backups postgres --json\n  serve db backups create --wait\n  serve db backups restore latest")]
pub struct Backups {
    #[arg(value_name = "DATABASE")]
    name: Option<String>,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<BackupsCommand>,
}

#[derive(Subcommand)]
enum BackupsCommand {
    /// Print the list (the same as backups alone)
    #[command(visible_alias = "list")]
    Ls {
        #[arg(value_name = "DATABASE")]
        name: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Back up a database now
    ///
    /// Back up the database now. Without --database the backup takes what the database's backup settings choose (the main database by
    /// default); --database takes the ones named, and --all every database on it. --wait waits until the backup ends.
    #[command(after_help = "Examples:\n  serve db backups create\n  serve db backups create postgres --wait\n  serve db backups create --database app --database analytics")]
    Create {
        #[arg(value_name = "DATABASE")]
        name: Option<String>,
        /// Wait until the backup ends
        #[arg(long)]
        wait: bool,
        /// A database on the server to take (repeat for more)
        #[arg(long, short, value_name = "NAME", conflicts_with = "all")]
        database: Vec<String>,
        /// Take every database on the server, new ones included
        #[arg(long)]
        all: bool,
    },
    Restore(Restore),
    /// Delete a backup
    ///
    /// Delete a backup and its files (on the server and in S3). Asks for the backup's id unless --yes. The database is the linked one, or
    /// --service.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve db backups rm b_123\n  serve db backups rm b_123 -s postgres --yes")]
    Rm {
        backup: String,
        /// Do not ask for the backup's id
        #[arg(long, short)]
        yes: bool,
    },
    /// Test-restore a backup into a throwaway database
    ///
    /// Restore a backup into a throwaway database of the same image on the database's server, count what came back, and remove it. The
    /// result shows on the backup. <BACKUP> is the backup's id or latest. --wait waits for the result. The database is the linked one, or
    /// --service.
    #[command(after_help = "Examples:\n  serve db backups test latest --wait")]
    Test {
        backup: String,
        /// Wait for the result
        #[arg(long)]
        wait: bool,
    },
    /// Download a backup's file
    ///
    /// Save a backup's file as it is stored (an encrypted one stays encrypted: open it with openssl enc -d -aes-256-cbc -pbkdf2 -iter
    /// 600000). The file is checked against the checksum recorded when the backup was made. -o names the file (its own name by default; -
    /// writes to stdout). The database is the linked one, or --service.
    #[command(after_help = "Examples:\n  serve db backups download latest\n  serve db backups download b_123 -o app.dump")]
    Download {
        backup: String,
        /// File to write (- for stdout)
        #[arg(long, short, value_name = "FILE")]
        output: Option<String>,
    },
    Settings(Settings),
}

/// Restore a backup, replacing the database's data
///
/// Restore a backup into the database it was taken from, replacing its data. <BACKUP> is the backup's id (see serve db backups) or latest,
/// the newest one that finished.
///
/// --backup-first backs up the current data before restoring. --users also restores the dump's users, passwords and roles (Serve's own
/// accounts keep theirs). --into restores into another database service of the same kind. --database restores only the databases named, --as
/// db=new under another name, --table only some tables of the one database. An encrypted backup made with another passphrase takes
/// --passphrase (or SERVE_BACKUP_PASSPHRASE). Asks for the database's name unless --yes. --wait waits until the restore ends. The database is
/// the linked one, or --service. Only organization admins can restore.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve db backups restore latest --wait\n  serve db backups restore b_123 -s postgres --backup-first --yes\n  serve db backups restore latest --into staging-db --yes\n  serve db backups restore latest --database shop --as shop=shop_copy\n  serve db backups restore latest --table public.orders --table public.items"
)]
struct Restore {
    backup: String,
    /// Wait until the restore ends
    #[arg(long)]
    wait: bool,
    /// Do not ask for the database's name
    #[arg(long, short)]
    yes: bool,
    /// Back up the current data first
    #[arg(long)]
    backup_first: bool,
    /// Also restore the dump's users and passwords
    #[arg(long)]
    users: bool,
    /// Restore into another database service of the same kind
    #[arg(long, value_name = "DATABASE")]
    into: Option<String>,
    /// Only this database of the backup (repeat for more)
    #[arg(long, value_name = "NAME")]
    database: Vec<String>,
    /// Restore a database under another name (repeat)
    #[arg(long = "as", value_name = "DATABASE=NEW_NAME")]
    renames: Vec<String>,
    /// Only this table of the one database (repeat; Postgres as schema.table)
    #[arg(long, value_name = "NAME")]
    table: Vec<String>,
    /// Passphrase of an encrypted backup made with another one
    #[arg(long)]
    passphrase: Option<String>,
}

/// Show or change a database's backup settings
///
/// Without flags, show the backup settings. With flags, change those: --schedule (cron), --retention and --retention-s3 (backups kept),
/// --bucket and --copy-to (S3 storages by name or id), --verify (test the newest backup each day), --users (also save the server's users and
/// passwords; Postgres, MySQL, MariaDB), --encrypt with --passphrase or SERVE_BACKUP_PASSPHRASE (8 characters or more), --no-encryption.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve db backups settings\n  serve db backups settings --schedule '0 3 * * *' --retention 7\n  SERVE_BACKUP_PASSPHRASE=... serve db backups settings --encrypt --verify"
)]
struct Settings {
    #[arg(value_name = "DATABASE")]
    name: Option<String>,
    /// Cron expression for automatic backups
    #[arg(long, conflicts_with = "no_schedule")]
    schedule: Option<String>,
    /// Stop automatic backups
    #[arg(long)]
    no_schedule: bool,
    /// Backups kept on the server
    #[arg(long)]
    retention: Option<u32>,
    /// Backups kept in the bucket
    #[arg(long)]
    retention_s3: Option<u32>,
    /// S3 storage for backups (name or id; none to stop)
    #[arg(long, value_name = "NAME")]
    bucket: Option<String>,
    /// Also copy each backup to this S3 storage (repeat; none for no copies)
    #[arg(long, value_name = "NAME")]
    copy_to: Vec<String>,
    /// Test-restore the newest backup each day
    #[arg(long, conflicts_with = "no_verify")]
    verify: bool,
    /// Stop the daily backup test
    #[arg(long)]
    no_verify: bool,
    /// Also save the server's users and passwords in backups
    #[arg(long, conflicts_with = "no_users")]
    users: bool,
    /// Stop saving users and passwords in backups
    #[arg(long)]
    no_users: bool,
    /// Encrypt backups with --passphrase or SERVE_BACKUP_PASSPHRASE
    #[arg(long, conflicts_with = "no_encryption")]
    encrypt: bool,
    /// The passphrase for --encrypt
    #[arg(long, requires = "encrypt")]
    passphrase: Option<String>,
    /// Stop encrypting backups
    #[arg(long)]
    no_encryption: bool,
}

fn of(app: &App, s: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&at(s, "backups"), "backups")
}

/// By its id, or "latest" for the newest one that went well.
pub fn find(app: &App, s: &Value, name: &str) -> Result<Value> {
    let found = of(app, s)?.into_iter().find(|b| b.s("id") == name || (name == "latest" && b.s("status") == "success"));
    let db = s.s("name");
    match found {
        Some(b) => Ok(b),
        None if name == "latest" => bail!("{db} has no finished backup yet. Make one with `serve db backups create -s {db}`"),
        None => bail!("{db} has no backup \"{name}\". See `serve db backups -s {db}`"),
    }
}

impl Backups {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.name, self.out.json),
            Some(BackupsCommand::Ls { name, out }) => return list(app, name, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json && !matches!(command, BackupsCommand::Settings(_)))?;
        match command {
            BackupsCommand::Ls { .. } => Ok(()),
            BackupsCommand::Create { name, wait, database, all } => create(app, name, wait, database, all),
            BackupsCommand::Restore(c) => c.run(app),
            BackupsCommand::Settings(c) => c.run(app),
            BackupsCommand::Test { backup, wait } => test(app, &backup, wait),
            BackupsCommand::Download { backup, output } => download(app, &backup, output),
            BackupsCommand::Rm { backup, yes } => {
                let s = target(app, None)?;
                let b = find(app, &s, &backup)?;
                confirm_name("a backup", b.s("id"), yes)?;
                app.api()?.delete(&format!("/backups/{}", p(b.s("id"))))?;
                ui::success(&format!("Deleted backup {} of {}.", b.s("id"), ui::bold(s.s("name"))));
                Ok(())
            }
        }
    }
}

fn size(b: &Value) -> String {
    b["size"].as_i64().map(ui::bytes).unwrap_or_default()
}

fn list(app: &App, name: Option<String>, json: bool) -> Result {
    let s = target(app, name)?;
    let all = of(app, &s)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("{0} has no backups. Make one with `serve db backups create -s {0}`.", s.s("name")));
        return Ok(());
    }
    let rows = all.iter().map(|b| {
        let mut status = ui::status(b.s("status"));
        if b.s("status") == "failed" && b.text("error").is_some() {
            status += &format!(" {}", ui::out_dim(first_line(b.s("error"))));
        }
        let restore = match b.s("restoreStatus") {
            "running" => ui::status("restoring"),
            "success" => format!("restored {}", ui::ago(b.s("restoredAt"))),
            other => ui::status(other),
        };
        vec![b.s("id").into(), ui::ago(b.s("createdAt")), status, b.s("trigger").into(), size(b), b.texts("databases").join(","), restore]
    });
    ui::table(&["ID", "CREATED", "STATUS", "TRIGGER", "SIZE", "DATABASES", "RESTORE"], rows.collect());
    Ok(())
}

fn create(app: &App, name: Option<String>, wait: bool, databases: Vec<String>, all: bool) -> Result {
    let s = target(app, name)?;
    let name = s.s("name");
    let mut body = empty();
    if all {
        body["databases"] = json!(["*"]);
    } else if !databases.is_empty() {
        body["databases"] = databases.into();
    }
    let r = app.api()?.post(&at(&s, "backups"), &body)?;
    let (id, hint) = (r.s("id"), format!("see `serve db backups -s {name}`"));
    if !wait || id.is_empty() {
        ui::success(&format!("Started a backup of {} ({id}). {}.", ui::bold(name), upper(&hint)));
        return Ok(());
    }
    let done = wait_for(app, &format!("Backing up {name}"), &hint, || Ok(Some(find(app, &s, id)?).filter(|b| b.s("status") != "running")))?;
    let Some(b) = done else { return Ok(()) };
    if b.s("status") == "failed" {
        bail!("the backup failed: {}", or(b.s("error"), "see its log in the dashboard"));
    }
    let size = b["size"].as_i64().map(|n| format!(" ({})", ui::bytes(n))).unwrap_or_default();
    ui::success(&format!("Backed up {}{size}. Backup {id}.", ui::bold(name)));
    Ok(())
}

impl Restore {
    fn run(self, app: &App) -> Result {
        let s = target(app, None)?;
        let b = find(app, &s, &self.backup)?;
        let (id, name) = (b.s("id"), s.s("name"));
        if b.s("status") != "success" {
            bail!("backup {id} did not finish (it is {}), so it cannot be restored", b.s("status"));
        }
        if b.s("restoreStatus") == "running" {
            bail!("backup {id} is being restored already");
        }
        let mut body = json!({ "backupFirst": self.backup_first, "users": self.users });
        let mut renames = Map::new();
        for r in &self.renames {
            match r.split_once('=') {
                Some((from, to)) if !to.is_empty() => renames.insert(from.into(), to.into()),
                _ => return Err(usage("write --as as <database>=<new name>")),
            };
        }
        let mut into = name.to_owned();
        if let Some(other) = &self.into {
            let found = app.find_service(other, s.s("projectId"), s.s("environmentId"))?;
            body["into"] = found["id"].clone();
            found.s("name").clone_into(&mut into);
        }
        if !self.yes {
            ui::warn(&format!("This replaces the data of {into} with the backup from {} ({id}).", ui::ago(b.s("createdAt"))));
        }
        confirm_typed("restore it", &into, self.yes)?;
        if !self.database.is_empty() {
            body["databases"] = self.database.into();
        }
        if !renames.is_empty() {
            body["renames"] = renames.into();
        }
        if !self.table.is_empty() {
            body["tables"] = self.table.into();
        }
        if let Some(t) = passphrase(self.passphrase) {
            body["passphrase"] = t.into();
        }
        app.api()?.post(&format!("/backups/{}/restore", p(id)), &body)?;
        let hint = format!("see the RESTORE column of `serve db backups -s {name}`");
        if !self.wait {
            ui::success(&format!("Started restoring {} from backup {id}. {}.", ui::bold(&into), upper(&hint)));
            return Ok(());
        }
        let done = wait_for(app, &format!("Restoring {into}"), &hint, || Ok(Some(find(app, &s, id)?).filter(|b| b.s("restoreStatus") != "running")))?;
        match done.as_ref().map(|b| b.s("restoreStatus")) {
            Some("failed") => bail!("the restore failed. See the backup's log in the dashboard: {}", app.page_of(&s)?),
            Some("success") => ui::success(&format!("Restored {} from backup {id}.", ui::bold(&into))),
            _ => {}
        }
        Ok(())
    }
}

fn test(app: &App, backup: &str, wait: bool) -> Result {
    let s = target(app, None)?;
    let b = find(app, &s, backup)?;
    let (id, name) = (b.s("id"), s.s("name"));
    app.api()?.post(&format!("/backups/{}/test", p(id)), &empty())?;
    let hint = format!("see `serve db backups -s {name}`");
    if !wait {
        ui::success(&format!("Started testing backup {id} of {}. {}.", ui::bold(name), upper(&hint)));
        return Ok(());
    }
    let done = wait_for(app, &format!("Testing backup {id}"), &hint, || Ok(Some(find(app, &s, id)?).filter(|b| b.s("verifyStatus") != "running")))?;
    let Some(b) = done else { return Ok(()) };
    match b.s("verifyStatus") {
        "passed" => ui::success(&format!("Backup {id} restores: {}.", or(b.s("verifyDetail"), "it works"))),
        "failed" => bail!("the backup could not be restored: {}", or(b.s("verifyError"), "see its log in the dashboard")),
        _ => bail!("the test of backup {id} stopped before it ended (Serve restarted?). Run it again"),
    }
    Ok(())
}

/// Counts the checksum of what passes through.
struct Hashed<W>(W, Sha256);

impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

fn download(app: &App, backup: &str, output: Option<String>) -> Result {
    let s = target(app, None)?;
    let b = find(app, &s, backup)?;
    let id = b.s("id");
    if b.s("status") != "success" {
        bail!("backup {id} did not finish, so there is no file");
    }
    // The name in the answer must not lead to another folder.
    let own = Path::new(b.s("filename")).file_name().map_or_else(|| id.to_owned(), |n| n.to_string_lossy().into_owned());
    let name = output.filter(|o| !o.is_empty()).unwrap_or(own);
    let path = format!("/backups/{}/download", p(id));
    let check = |headers: &reqwest::header::HeaderMap, hash: Sha256| {
        let want = headers.get("x-checksum-sha256").and_then(|h| h.to_str().ok()).unwrap_or_default().to_owned();
        if !want.is_empty() && !want.eq_ignore_ascii_case(&hex(&hash.finalize())) {
            bail!("the download does not match the backup's checksum ({want}). Try again");
        }
        Ok(!want.is_empty())
    };
    if name == "-" {
        let mut to = Hashed(std::io::stdout().lock(), Sha256::new());
        let headers = app.api()?.download(&path, &mut to)?;
        to.flush()?;
        return check(&headers, to.1).map(drop);
    }
    // Put in place when it is whole and right. It is made so that only its owner can read it.
    let file = PathBuf::from(&name);
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut to = Hashed(tempfile::NamedTempFile::new_in(dir)?, Sha256::new());
    let headers = app.api()?.download(&path, &mut to)?;
    let is_checked = check(&headers, to.1)?;
    to.0.persist(&file)?;
    ui::success(&format!("Saved {name}{}.", if is_checked { " (checksum verified)" } else { "" }));
    Ok(())
}

impl Settings {
    fn run(self, app: &App) -> Result {
        let s = target(app, self.name)?;
        let (api, path) = (app.api()?, at(&s, "backups/settings"));
        let mut body = empty();
        if self.schedule.is_some() || self.no_schedule {
            body["schedule"] = self.schedule.into();
        }
        for (key, n) in [("retention", self.retention), ("retentionS3", self.retention_s3)] {
            if let Some(n) = n {
                body[key] = n.into();
            }
        }
        if let Some(name) = self.bucket {
            body["s3DestinationId"] = if matches!(name.as_str(), "" | "none") { Value::Null } else { find_storage(app, &name)?.into() };
        }
        if !self.copy_to.is_empty() {
            body["copyDestinationIds"] = self.copy_to.iter().filter(|n| *n != "none").map(|n| find_storage(app, n)).collect::<Result<Vec<_>>>()?.into();
        }
        for (key, on, off) in [("verify", self.verify, self.no_verify), ("users", self.users, self.no_users)] {
            if on || off {
                body[key] = on.into();
            }
        }
        if self.encrypt {
            body["passphrase"] = new_passphrase(self.passphrase)?.into();
        } else if self.no_encryption {
            body["passphrase"] = Value::Null;
        }
        if body != empty() {
            api.patch(&path, &body)?;
            ui::success(&format!("Changed the backup settings of {}.", ui::bold(s.s("name"))));
        }
        ui::json(&api.get(&path)?)
    }
}
