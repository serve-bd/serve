//! `serve config`: the serve.json next to an app's code.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use serde_json::json;

use super::Output;
use crate::{
    api::{Json, p},
    app::{App, Kind},
    errors::{ERROR, Exit, Result},
    ui,
};

/// Check serve.json, or write one from a service's settings
///
/// serve.json keeps an app's settings next to its code: build, deploy, health check, resources, storage, scheduled tasks, variables, HTTP
/// options and the uptime check. Every new deploy applies it. See https://serve.bd/docs/serve-json/.
#[derive(Subcommand)]
pub enum ConfigFile {
    Validate(Validate),
    /// Write the service's current settings as a serve.json
    ///
    /// Write the service's current settings as a serve.json, to commit next to the code. Only what differs from the defaults is written.
    /// Variables are left out: their values stay in Serve.
    #[command(visible_alias = "init")]
    Pull {
        /// Where to write it
        #[arg(long, short, default_value = "serve.json", value_name = "FILE")]
        output: PathBuf,
        /// Replace an existing file
        #[arg(long)]
        force: bool,
    },
}

/// Check a serve.json the way a deploy does
///
/// Check a serve.json the way a deploy does and list every problem with the place it is in. With --env, also check the settings that
/// environment's deploys would use (its block merged in), and with --preview those of pull request previews.
#[derive(Args)]
pub struct Validate {
    #[arg(default_value = "serve.json")]
    file: PathBuf,
    /// With --env: as a pull request preview
    #[arg(long)]
    preview: bool,
    #[command(flatten)]
    out: Output,
}

/// "a, b and c".
fn and(all: &[String]) -> String {
    match all {
        [first @ .., last] if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => all.concat(),
    }
}

impl ConfigFile {
    pub fn run(self, app: &App) -> Result {
        match self {
            Self::Validate(c) => c.run(app),
            Self::Pull { output, force } => pull(app, &output, force),
        }
    }
}

impl Validate {
    fn run(self, app: &App) -> Result {
        let (file, env) = (self.file.display(), app.take_environment());
        if !self.file.exists() {
            bail!("{file} not found. Write one from a service with `serve config pull`.");
        }
        let mut body = json!({ "text": std::fs::read_to_string(&self.file).with_context(|| format!("cannot read {file}"))? });
        if let Some(name) = env {
            body["environment"] = name.into();
            body["preview"] = self.preview.into();
        }
        let r = app.api()?.post("/serve-json/validate", &body)?;
        let (is_valid, problems) = (r.yes("valid"), r.texts("errors"));
        if self.out.json {
            ui::json(&r)?;
        } else if is_valid {
            let blocks = r.texts("blocks");
            let more = if blocks.is_empty() { String::new() } else { format!(" (checked with {})", and(&blocks)) };
            ui::success(&format!("{file} is valid{more}"));
        } else {
            ui::error(&format!("{file} has {} problem{}:", problems.len(), if problems.len() == 1 { "" } else { "s" }));
            problems.iter().for_each(|e| ui::line(&format!("  {e}")));
        }
        if is_valid { Ok(()) } else { Err(Exit(ERROR, String::new()).into()) }
    }
}

fn pull(app: &App, output: &Path, force: bool) -> Result {
    let (s, file) = (app.target(Kind::Any)?, output.display());
    if output.exists() && !force {
        bail!("{file} already exists. Use --force to replace it.");
    }
    let r = app.api()?.get(&format!("/services/{}/serve-json", p(s.s("id"))))?;
    if let Some(dir) = output.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(output, r.s("text")).with_context(|| format!("cannot write {file}"))?;
    ui::success(&format!("Wrote {file} from {}. Commit it: every new deploy applies it.", s.s("name")));
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn joins_words() {
        let and = |all: &[&str]| super::and(&all.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!((and(&["a"]), and(&["a", "b"]), and(&["a", "b", "c"])), ("a".into(), "a and b".into(), "a, b and c".into()));
    }
}
