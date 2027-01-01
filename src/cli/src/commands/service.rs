//! One service: how it is, its logs, and start, stop and restart.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use anyhow::bail;
use chrono::{DateTime, Local, SecondsFormat, TimeDelta, Utc};
use clap::Args;
use serde_json::{Value, json};

use super::{
    deploy::{self, trigger},
    login,
};
use crate::{
    api::{Client, Json, is_passing, p},
    app::{App, Kind, Stop, kind_of},
    errors::Result,
    text::{clean_line, first_line},
    ui,
};

/// Show the service, its URL and the deployment that runs now
#[derive(Args)]
pub struct Status {
    /// Print JSON
    #[arg(long)]
    json: bool,
}

impl Status {
    pub fn run(self, app: &App) -> Result {
        let s = app.target(Kind::Any)?;
        let (api, id) = (app.api()?, p(s.s("id")));
        let current = s.text("currentDeploymentId").and_then(|d| api.one(&format!("/deployments/{}", p(d)), "deployment").ok()).unwrap_or_default();
        let latest = deploy::list(api, s.s("id"), 1).ok().and_then(|l| l.into_iter().next()).unwrap_or_default();
        let (url, env, page) = (app.url_of(&s), app.environment_name(&s), app.page_of(&s)?);
        // Those of the version before are on their way out.
        let containers = api.list(&format!("/services/{id}/containers"), "containers").ok().map(|all| {
            let is_old = |c: &Value| s.s("type") == "app" && current.is_object() && c.text("deploymentId").is_some_and(|d| d != current.s("id"));
            let own: Vec<&Value> = all.iter().filter(|c| !is_old(c)).collect();
            (own.iter().filter(|c| c.s("state") == "running").count(), own.len())
        });
        if self.json {
            let (running, total) = containers.map_or((-1, 0), |(r, t)| (i64::try_from(r).unwrap_or(0), t));
            return ui::json(&json!({
                "service": s, "environment": env, "url": url, "dashboardUrl": page, "currentDeployment": current, "latestDeployment": latest,
                "containers": { "running": running, "total": total },
            }));
        }
        ui::out(&format!("{}  {}", ui::out_bold(s.s("name")), ui::status(s.s("status"))));
        let mut all = vec![("Project", format!("{} / {env}", s.s("project"))), ("Type", kind_of(&s)), ("URL", url)];
        if current.is_object() {
            let d = &current;
            all.push(("Deployment", format!("{}  {}, {} ({})", d.s("id"), ui::status(d.s("status")), ui::ago(d.s("createdAt")), trigger(d.s("trigger")))));
            all.push(("Source", deploy::source(d)));
            if d["upload"].is_object() {
                all.push(("Upload", format!("{} files, {}", d["upload"].int("files"), ui::bytes(d["upload"].int("size")))));
            }
        }
        if latest.is_object() && latest["id"] != current["id"] {
            all.push(("Latest", format!("{}  {}, {}", latest.s("id"), ui::status(latest.s("status")), ui::ago(latest.s("createdAt")))));
            if latest.s("status") == "failed" {
                all.push(("Error", first_line(latest.s("error")).to_owned()));
            }
        }
        if s.s("type") == "app" {
            let want = s["runtime"].int("replicas").max(1);
            all.push(("Replicas", containers.map_or_else(|| want.to_string(), |(r, _)| format!("{r} running of {want}"))));
        } else if let Some((running, total)) = containers {
            all.push(("Containers", format!("{running} running of {total}")));
        }
        all.push(("Dashboard", page));
        ui::pairs(all);
        Ok(())
    }
}

/// Open the service's address in the browser
#[derive(Args)]
pub struct Open {
    /// Open the service's page in the dashboard instead
    #[arg(long, short)]
    dashboard: bool,
}

impl Open {
    pub fn run(self, app: &App) -> Result {
        let s = app.target(Kind::Any)?;
        let url = if self.dashboard { app.page_of(&s)? } else { app.url_of(&s) };
        if url.is_empty() {
            bail!("{} has no domain. Add one with `serve domains add <host>`, or open its page with --dashboard", s.s("name"));
        }
        if login::can_open() && login::open(&url) {
            ui::info(&format!("Opening {url}"));
        } else {
            ui::out(&url);
        }
        Ok(())
    }
}

/// `serve start`, `stop` and `restart`.
pub fn control(app: &App, command: &str) -> Result {
    let s = app.target(Kind::Any)?;
    app.api()?.post(&format!("/services/{}/{command}", p(s.s("id"))), &json!({}))?;
    let done = match command {
        "start" => "Starting",
        "stop" => "Stopping",
        _ => "Restarting",
    };
    ui::success(&format!("{done} {}.", ui::bold(s.s("name"))));
    Ok(())
}

/// Show the service's logs, or a deployment's build log
///
/// Show the last lines of the service's running containers. -f keeps printing new lines until Ctrl+C.
///
/// --build shows the build and deploy log of the newest deployment, or of the one named (--build <id>). With -f it follows
/// that log until the deployment ends.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve logs -f\n  serve logs --tail 500\n  serve logs --build\n  serve logs --build abc123 -f")]
pub struct Logs {
    /// Keep printing new lines
    #[arg(long, short)]
    follow: bool,
    /// How many of the last lines to show
    #[arg(long, short = 'n', default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..))]
    tail: u32,
    /// Show the time of each line
    #[arg(long, short)]
    timestamps: bool,
    /// Show a deployment's build log (the newest, or --build <id>)
    #[arg(long, value_name = "ID", num_args = 0..=1, default_missing_value = "latest")]
    build: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub container: String,
    pub time: Option<DateTime<Utc>>,
    pub text: String,
}

/// Docker puts the time in front of each line.
fn split_time(line: &str) -> (Option<DateTime<Utc>>, String) {
    let (time, rest) = line.split_once(' ').unwrap_or((line, ""));
    match ui::time(time) {
        Some(t) => (Some(t), rest.to_owned()),
        None => (None, line.to_owned()),
    }
}

/// The last lines of each running container, in the order of their time.
pub fn lines(api: &Client, service: &str, tail: u32, since: Option<DateTime<Utc>>) -> Result<Vec<Line>> {
    let mut query = vec![("tail", tail.clamp(10, 5000).to_string())];
    query.extend(since.map(|t| ("since", t.to_rfc3339_opts(SecondsFormat::Nanos, true))));
    let said = api.get_with(&format!("/services/{}/logs", p(service)), &query)?;
    let mut all: Vec<Line> = said
        .list("containers")
        .iter()
        .flat_map(|c| {
            c.list("lines").iter().filter_map(Value::as_str).map(|l| {
                let (time, text) = split_time(l);
                Line { container: c.s("name").to_owned(), time, text }
            })
        })
        .collect();
    all.sort_by_key(|l| l.time);
    Ok(all)
}

/// Which lines are new. Lines of one instant are told apart by their text, so that none comes twice.
#[derive(Default)]
struct Seen {
    last: Option<DateTime<Utc>>,
    at_last: HashSet<(String, String)>,
}

impl Seen {
    fn is_new(&mut self, l: &Line) -> bool {
        if l.time < self.last {
            return false;
        }
        if l.time > self.last {
            self.last = l.time;
            self.at_last.clear();
        }
        self.at_last.insert((l.container.clone(), l.text.clone()))
    }
}

/// Prints the last lines and then new ones, until Ctrl+C.
fn follow(api: &Client, service: &str, mut first: Vec<Line>, stop: &Stop, mut print: impl FnMut(&Line)) -> Result {
    let pause = Duration::from_secs(2);
    let mut seen = Seen::default();
    let mut failing: Option<Instant> = None;
    loop {
        first.iter().filter(|l| seen.is_new(l)).for_each(&mut print);
        if stop.wait(pause) {
            return Ok(());
        }
        let since = seen.last.unwrap_or_else(|| Utc::now() - TimeDelta::seconds(1));
        first = match lines(api, service, 5000, Some(since)) {
            Ok(l) => {
                failing = None;
                l
            }
            Err(_) if stop.is_set() => return Ok(()),
            Err(e) if !is_passing(&e) || failing.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(120) => return Err(e),
            Err(_) => Vec::new(),
        };
    }
}

impl Logs {
    pub fn run(self, app: &App) -> Result {
        if let Some(id) = &self.build {
            return deploy::build_log(app, id, self.follow);
        }
        let s = app.target(Kind::Any)?;
        let (api, id) = (app.api()?, s.s("id"));
        let mut all = lines(api, id, self.tail, None)?;
        // Each container gave as many.
        let mut names: HashSet<String> = all.iter().map(|l| l.container.clone()).collect();
        all.drain(..all.len().saturating_sub(self.tail as usize));
        let mut print = |l: &Line| {
            names.insert(l.container.clone());
            let time = l.time.filter(|_| self.timestamps).map(|t| ui::out_dim(&t.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S%.3f").to_string()) + " ");
            let name = (names.len() > 1).then(|| ui::out_dim(&clean_line(&l.container, false)) + " ");
            ui::out(&format!("{}{}{}", time.unwrap_or_default(), name.unwrap_or_default(), clean_line(&l.text, ui::has_color())));
        };
        if self.follow {
            return follow(api, id, all, app.stop(), print);
        }
        if all.is_empty() {
            ui::info(&ui::dim(&format!("No log lines. Is {} running? See `serve status`.", s.s("name"))));
        }
        all.iter().for_each(&mut print);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_line_comes_twice() {
        let line = |time: &str, text: &str| {
            let (time, text) = split_time(&format!("{time} {text}"));
            Line { container: "a".into(), time, text }
        };
        let mut seen = Seen::default();
        let mut new = |l: Line| seen.is_new(&l);
        assert!(new(line("2027-01-01T00:00:01.000000001Z", "one")) && new(line("2027-01-01T00:00:01.000000001Z", "two")));
        assert!(!new(line("2027-01-01T00:00:01.000000001Z", "one")) && !new(line("2027-01-01T00:00:00Z", "old")));
        assert!(new(line("2027-01-01T00:00:02Z", "one")) && !new(line("2027-01-01T00:00:02Z", "one")));
    }

    #[test]
    fn a_line_may_have_no_time() {
        assert_eq!(split_time("hello there"), (None, "hello there".into()));
        assert_eq!(split_time("2027-01-01T00:00:00Z").1, "");
    }
}
