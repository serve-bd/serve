//! The Serve instance itself: its version, updates and backups.

use std::time::{Duration, Instant};

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, PAUSE, ROOT_ADMIN, confirm_yes, needs};
use crate::{
    api::{Json, NetworkError, empty, is_status},
    app::{App, or},
    errors::Result,
    release::version,
    text::clean_line,
    ui,
};

/// This Serve instance: its version, updates and backups
///
/// Work with the Serve instance itself: see its version, update it, and back it up. These commands need an admin of the Root organization.
#[derive(Subcommand)]
#[command(after_help = "Examples:\n  serve instance version\n  serve instance update\n  serve instance backups create --wait")]
pub enum Instance {
    /// Show the version of Serve and whether a newer one is out
    ///
    /// Show the version this Serve instance runs, the newest release from its last check, and the last update.
    #[command(after_help = "Examples:\n  serve instance version\n  serve instance version --json")]
    Version(Output),
    /// Update Serve to the newest release
    ///
    /// Look for a new release of Serve and install it. Serve backs itself up first, and goes back to the version it ran by itself if the new
    /// one does not start. Asks first unless --yes.
    ///
    /// --check only looks and says what it found. --wait follows the update until it ends (the dashboard restarts on the way).
    #[command(after_help = "Examples:\n  serve instance update --check\n  serve instance update --wait\n  serve instance update --yes")]
    Update {
        /// Only look for a new release
        #[arg(long)]
        check: bool,
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
        /// Wait until the update ends
        #[arg(long, short)]
        wait: bool,
        /// Print JSON (with --check)
        #[arg(long, requires = "check")]
        json: bool,
    },
    #[command(visible_alias = "backup")]
    Backups(Backups),
}

/// List and make backups of this Serve instance
///
/// List and make backups of the Serve instance: its database and settings. Restoring one is done on the server, as the docs say.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve instance backups\n  serve instance backups create --wait")]
pub struct Backups {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<BackupsCommand>,
}

#[derive(Subcommand)]
enum BackupsCommand {
    /// List the instance's backups
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Back up this Serve instance now
    ///
    /// Start a backup of the Serve instance. It runs in the background; --wait follows it until it ends.
    #[command(after_help = "Examples:\n  serve instance backups create\n  serve instance backups create --wait")]
    Create {
        /// Wait until the backup ends
        #[arg(long, short)]
        wait: bool,
        #[command(flatten)]
        out: Output,
    },
}

fn status(app: &App) -> Result<Value> {
    needs(app.api()?.get("/instance/updates"), ROOT_ADMIN)
}

/// The newest release, when it is newer than the one that runs.
fn newer(runs: &str, latest: &str) -> Option<String> {
    let is_newer = match (version(latest), version(runs)) {
        (Some(l), Some(r)) => l > r,
        _ => latest.trim_start_matches('v') != runs.trim_start_matches('v'),
    };
    (!latest.is_empty() && is_newer).then(|| latest.to_owned())
}

impl Instance {
    pub fn run(self, app: &App) -> Result {
        match self {
            Self::Version(out) => show(app, out.json),
            Self::Update { check, yes, wait, json } => update(app, check, yes, wait, json),
            Self::Backups(c) => c.run(app),
        }
    }
}

fn show(app: &App, json: bool) -> Result {
    let s = status(app)?;
    if json {
        return ui::json(&s);
    }
    let (runs, check, run) = (s.s("version"), &s["check"], &s["run"]);
    let latest = match (check.is_object(), newer(runs, check.s("latest"))) {
        (false, _) => "not checked yet. Run `serve instance update --check`".into(),
        (_, Some(n)) => format!("{n} is out. Run `serve instance update`"),
        _ => check.text("latest").map(|l| format!("{l} (up to date)")).unwrap_or_default(),
    };
    let last = if run.is_object() { format!("{} to {}, {} ({})", run.s("from"), run.s("to"), run.s("state"), ui::ago(run.s("startedAt"))) } else { String::new() };
    ui::pairs([
        ("Version", ui::out_bold(runs)),
        ("Latest", latest),
        ("Checked", check.text("checkedAt").map(ui::ago).unwrap_or_default()),
        ("Check error", check.s("error").into()),
        ("Last update", last),
    ]);
    Ok(())
}

fn update(app: &App, only_check: bool, yes: bool, wait: bool, json: bool) -> Result {
    let api = app.api()?;
    let found = needs(api.post("/instance/updates/check", &empty()), ROOT_ADMIN)?;
    let (check, s) = (&found["check"], status(app)?);
    let (runs, run) = (s.s("version"), &s["run"]);
    let latest = newer(runs, check.s("latest"));
    if json {
        return ui::json(&json!({ "version": runs, "latest": check["latest"], "updateAvailable": latest.is_some(), "url": check["url"] }));
    }
    let Some(latest) = latest else {
        ui::success(&format!("Serve {runs} is the newest release."));
        return Ok(());
    };
    ui::info(&format!("Serve {} is out (this instance runs {runs}).", ui::bold(&latest)));
    if let Some(url) = check.text("url") {
        ui::info(&format!("What changed: {url}"));
    }
    if only_check {
        ui::info("Install it with `serve instance update`.");
        return Ok(());
    }
    if matches!(run.s("state"), "backing-up" | "running") {
        bail!("an update to {} is already running", run.s("to"));
    }
    confirm_yes(&format!("Update Serve from {runs} to {latest}? It backs up first; the dashboard restarts."), "update Serve", yes)?;
    needs(api.post("/instance/updates/install", &empty()), ROOT_ADMIN)?;
    ui::info(&format!("Updating Serve to {latest}."));
    if wait {
        return wait_for_update(app, &latest);
    }
    ui::info("Follow it with `serve instance version`.");
    Ok(())
}

/// The dashboard goes away while it restarts, so no answer only means that it goes on.
fn wait_for_update(app: &App, to: &str) -> Result {
    let (wheel, mut down) = (ui::Spinner::new(&format!("Updating Serve to {to}...")), None::<Instant>);
    loop {
        std::thread::sleep(PAUSE);
        let s = match status(app) {
            Ok(s) => s,
            Err(e) if e.is::<NetworkError>() || [502, 503, 504].iter().any(|n| is_status(&e, *n)) => {
                wheel.say("The dashboard is restarting...");
                if down.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(15 * 60) {
                    bail!("the dashboard has not answered for 15 minutes: {e}");
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        down = None;
        let run = &s["run"];
        if run.s("to") != to {
            continue;
        }
        match run.s("state") {
            "backing-up" => wheel.say("Backing up before the update..."),
            "running" => wheel.say(&format!("Installing {to}...")),
            "success" => {
                drop(wheel);
                ui::success(&format!("Serve runs {}.", ui::bold(s.s("version"))));
                return Ok(());
            }
            "rolled-back" => {
                bail!("{to} did not start, so Serve went back to {}. See Settings → Updates in the dashboard for the log", run.s("from"))
            }
            _ => bail!("the update to {to} failed: {}", clean_line(run.s("log").trim().lines().last().unwrap_or_default(), false)),
        }
    }
}

/* Backups */

fn all(app: &App) -> Result<Vec<Value>> {
    needs(app.api()?.list("/instance/backups", "backups"), ROOT_ADMIN)
}

impl Backups {
    fn run(self, app: &App) -> Result {
        match self.command {
            None => list(app, self.out.json),
            Some(BackupsCommand::Ls(out)) => list(app, out.json || self.out.json),
            Some(BackupsCommand::Create { wait, out }) => create(app, wait, out.json || self.out.json),
        }
    }
}

fn list(app: &App, json: bool) -> Result {
    let all = all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No backups yet. Make one with `serve instance backups create`.");
        return Ok(());
    }
    let rows = all.iter().map(|b| {
        let copy = b.text("s3Status").map(|s| ui::out_dim(&format!(", copy {s}"))).unwrap_or_default();
        let size = b["size"].as_i64().map(ui::bytes).unwrap_or_default();
        vec![ui::ago(b.s("createdAt")), ui::status(b.s("status")) + &copy, b.s("trigger").into(), size, b.s("version").into(), b.s("filename").into()]
    });
    ui::table(&["CREATED", "STATUS", "TRIGGER", "SIZE", "VERSION", "FILE"], rows.collect());
    Ok(())
}

fn create(app: &App, wait: bool, json: bool) -> Result {
    let r = needs(app.api()?.post("/instance/backups", &empty()), ROOT_ADMIN)?;
    if !wait {
        if json {
            return ui::json(&r);
        }
        ui::info("Started a backup. See it with `serve instance backups`.");
        return Ok(());
    }
    let wheel = ui::Spinner::new("Backing up...");
    let b = loop {
        std::thread::sleep(PAUSE);
        if let Some(b) = all(app)?.into_iter().find(|b| b["id"] == r["backupId"] && b.s("status") != "running") {
            break b;
        }
    };
    drop(wheel);
    if json {
        ui::json(&b)?;
    }
    if b.s("status") == "failed" {
        bail!("the backup failed: {}", or(b.s("error"), "no reason was given"));
    }
    if !json {
        let size = b["size"].as_i64().map(|n| format!(" ({})", ui::bytes(n))).unwrap_or_default();
        ui::success(&format!("Backed up to {}{size}.", b.s("filename")));
    }
    if b.s("s3Status") == "failed" {
        ui::warn(&format!("The copy to S3 storage failed: {}", b.s("error")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn knows_a_newer_release() {
        assert_eq!(newer("0.6.9", "v0.6.10").as_deref(), Some("v0.6.10"));
        assert_eq!((newer("0.6.10", "v0.6.10"), newer("0.6.10", "0.6.9"), newer("0.6.10", "")), (None, None, None));
    }
}
