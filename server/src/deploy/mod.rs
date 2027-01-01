//! Deploys. Building or pulling an image, starting containers, and moving visitors over
//! once they are healthy.

pub mod app;
pub mod archive;
pub mod builders;
pub mod compose;
pub mod config_file;
pub mod container;
pub mod database;
pub mod files;
pub mod fingerprint;
pub mod handoff;
pub mod image;
#[cfg(test)]
pub mod live;
pub mod log;
pub mod network;
pub mod queue;
pub mod run;
pub mod uploads;
pub mod volumes;

use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

use tokio_util::sync::CancellationToken;

use crate::{
    Shared,
    machine::{self, Machine, Options, Output, sh},
};

/// Someone stopped the deployment.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Cancelled(pub String);

/// Tells a deployment to stop.
#[derive(Clone, Default)]
pub struct Cancel {
    token: CancellationToken,
    /// Why, when nobody asked for it: it ran for too long.
    timed_out: Arc<OnceLock<String>>,
}

impl Cancel {
    pub fn cancel(&self) {
        self.token.cancel();
    }

    pub fn time_out(&self, why: String) {
        let _ = self.timed_out.set(why);
        self.token.cancel();
    }

    pub fn timed_out(&self) -> Option<&str> {
        self.timed_out.get().map(String::as_str)
    }

    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    /// Stops when this one does, and on its own (with a reason of its own).
    pub fn child(&self) -> Self {
        Self { token: self.token.child_token(), timed_out: Arc::default() }
    }

    fn error(&self) -> anyhow::Error {
        match self.timed_out() {
            Some(why) => anyhow::anyhow!(why.to_owned()),
            None => Cancelled("Deployment cancelled".into()).into(),
        }
    }

    pub fn check(&self) -> anyhow::Result<()> {
        if self.is_cancelled() { Err(self.error()) } else { Ok(()) }
    }

    /// The work's result, or an error as soon as someone stops it: the work is dropped then.
    pub async fn or<T>(&self, work: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
        match self.token.run_until_cancelled(work).await {
            Some(done) => done,
            None => Err(self.error()),
        }
    }

    pub async fn sleep(&self, time: std::time::Duration) -> anyhow::Result<()> {
        self.or(async {
            tokio::time::sleep(time).await;
            Ok(())
        })
        .await
    }
}

/// What every part of a deployment needs.
#[derive(Clone)]
pub struct Run {
    pub app: Shared,
    pub log: log::Log,
    pub cancel: Cancel,
}

impl Run {
    /// For work outside a deployment: nobody reads its log or stops it.
    pub fn quiet(app: &Shared) -> Self {
        Self { app: app.clone(), log: log::Log::nowhere(), cancel: Cancel::default() }
    }

    /// The same with every line marked, for work on one of several servers.
    pub fn on(&self, server: &str) -> Self {
        Self { log: self.log.marked(server), ..self.clone() }
    }
}

/// A program that ended with an error, with what it wrote.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Failed {
    pub message: String,
    pub output: String,
}

/// A program to run, here or on another server.
#[derive(Default)]
pub struct Program<'a> {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub dir: Option<&'a Path>,
    /// Without the variables this server runs with: compose would fill them into a file.
    pub clean: bool,
    /// Its lines stay out of the log.
    pub quiet: bool,
}

/// These as arguments.
pub fn args<const N: usize>(list: [&str; N]) -> Vec<String> {
    list.map(str::to_owned).into()
}

impl Run {
    fn ended(&self, name: &str, first: Option<&String>, out: Output) -> anyhow::Result<String> {
        if out.code == 0 {
            return Ok(out.stdout);
        }
        let output = self.log.clean(&format!("{}\n{}", out.stdout, out.stderr));
        let what = first.map_or_else(|| name.to_owned(), |a| format!("{name} {a}"));
        Err(Failed { message: format!("{what} exited with code {}", out.code), output }.into())
    }

    /// Runs a program of this machine; its output when it went well.
    pub async fn program(&self, name: &str, p: Program<'_>) -> anyhow::Result<String> {
        let mut command = tokio::process::Command::new(name);
        if p.clean {
            command.env_clear();
            command.envs(std::env::vars().filter(|(k, _)| matches!(k.as_str(), "PATH" | "HOME" | "LANG" | "TMPDIR") || k.starts_with("DOCKER_")));
        }
        command.args(&p.args).envs(p.env.iter().map(|(k, v)| (k, v)));
        if let Some(dir) = p.dir {
            command.current_dir(dir);
        }
        let work = async {
            let started = machine::spawn(&mut command)?;
            if p.quiet {
                return Ok(started.run(Options::default()).await);
            }
            anyhow::Ok(self.log.lines(|lines| started.run(Options { lines: Some(lines), ..Options::default() })).await)
        };
        let out = self.cancel.or(work).await?;
        self.ended(name, p.args.first(), out)
    }

    /// Runs `docker` on a server itself: images stay there, and builders are known to the CLI that made them.
    pub async fn docker(&self, m: &Machine, p: Program<'_>) -> anyhow::Result<String> {
        if m.is_local() {
            return self.program("docker", p).await;
        }
        let env: String = p.env.iter().filter(|(k, _)| files::is_name(k)).map(|(k, v)| format!("{k}={} ", sh(v))).collect();
        let dir = p.dir.map(|d| format!("cd {} && ", sh(&d.to_string_lossy()))).unwrap_or_default();
        let line = format!("{dir}{env}docker {}", p.args.iter().map(|a| sh(a)).collect::<Vec<_>>().join(" "));
        let out = if p.quiet {
            self.cancel.or(m.run_with(&line, Options::default())).await?
        } else {
            self.cancel.or(self.log.lines(|lines| m.run_with(&line, Options { lines: Some(lines), ..Options::default() }))).await?
        };
        self.ended("docker", p.args.first(), out)
    }
}

/// Bytes as people read them.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

pub fn has_nixpacks() -> bool {
    builders::is_installed("nixpacks")
}
