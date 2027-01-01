//! How a service does: its uptime check, its requests, and the incidents on a status page.

use std::time::Duration;

use anyhow::{anyhow, bail};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, confirm_yes, is_list_only, milliseconds, names, pick, read_text, seconds, short, when};
use crate::{
    api::{Json, empty, p},
    app::{App, Kind, or},
    errors::{ERROR, Exit, Result, usage},
    ui,
};

/* The uptime check */

/// Set and run the service's uptime check
///
/// Set the uptime check of the service and run it now. Serve checks the service on an interval and alerts the organization's channels
/// when it goes down.
#[derive(Subcommand)]
pub enum Uptime {
    Set(SetUptime),
    /// Run the uptime check now
    ///
    /// Run the service's uptime check now and print the result. Exits with 1 when the check fails.
    #[command(after_help = "Examples:\n  serve uptime check\n  serve uptime check --json")]
    Check(Output),
}

/// Set the uptime check (a path of the main domain, or a URL)
///
/// Set the uptime check of the service. Give a path of the service's main domain (like /health), or a full URL. --container checks that
/// its containers run instead of asking a URL. --off pauses the check.
///
/// The settings you do not pass go back to their defaults: every minute, status 200-399, a 10s timeout, down after 3 failed checks.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve uptime set /health\n  serve uptime set https://shop.example.com/up --interval 30s --keyword ok\n  serve uptime set --container\n  serve uptime set --off"
)]
pub struct SetUptime {
    #[arg(value_name = "PATH_OR_URL", conflicts_with = "container")]
    what: Option<String>,
    /// How often to check: 30s, 1m, 2m, 5m or 10m
    #[arg(long, default_value = "1m", value_parser = interval)]
    interval: i64,
    /// Pause the check
    #[arg(long)]
    off: bool,
    /// Check that the containers run, not a URL
    #[arg(long)]
    container: bool,
    /// The status codes that count as up, like 200 or 200-299,301
    #[arg(long, default_value = "200-399", value_name = "CODES")]
    status: String,
    /// Text the page must contain
    #[arg(long, value_name = "TEXT")]
    keyword: Option<String>,
    /// How long to wait for an answer (1s to 30s)
    #[arg(long, default_value = "10s", value_parser = timeout)]
    timeout: i64,
    /// Failed checks in a row before the service counts as down (1 to 10)
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=10))]
    failures: u32,
}

fn interval(text: &str) -> Result<i64, String> {
    seconds(text).and_then(|n| if [30, 60, 120, 300, 600].contains(&n) { Ok(n) } else { Err("must be one of 30s, 1m, 2m, 5m or 10m".into()) })
}

fn timeout(text: &str) -> Result<i64, String> {
    milliseconds(text).ok().filter(|n| (1000..=30_000).contains(n)).ok_or_else(|| "must be from 1s to 30s".into())
}

impl Uptime {
    pub fn run(self, app: &App) -> Result {
        match self {
            Self::Set(c) => c.run(app),
            Self::Check(out) => check(app, out.json),
        }
    }
}

impl SetUptime {
    fn run(self, app: &App) -> Result {
        let mut body = json!({
            "enabled": !self.off, "kind": if self.container { "container" } else { "http" }, "path": "/", "expectedStatus": self.status,
            "keyword": self.keyword.filter(|k| !k.is_empty()), "failureThreshold": self.failures, "intervalSeconds": self.interval, "timeoutMs": self.timeout,
        });
        let what = self.what.as_deref().unwrap_or_default().trim();
        if what.starts_with("http://") || what.starts_with("https://") {
            body["url"] = what.into();
        } else if what.starts_with('/') {
            body["path"] = what.into();
        } else if self.what.is_some() {
            return Err(usage(format!("\"{what}\" is neither a path (start it with /) nor a URL (start it with https://)")));
        } else if !self.off && !self.container {
            return Err(usage("name a path to check (like /health), a URL, or pass --container"));
        }
        let s = app.target(Kind::Any)?;
        app.api()?.put(&format!("/services/{}/monitor", p(s.s("id"))), &body)?;
        let (name, every) = (ui::bold(s.s("name")), ui::duration(Duration::from_secs(self.interval.unsigned_abs())));
        if self.off {
            ui::success(&format!("Paused the uptime check of {name}."));
        } else if self.container {
            ui::success(&format!("{name} is checked every {every}: its containers must run."));
        } else {
            ui::success(&format!("{name} is checked every {every} at {what}."));
            ui::line(&ui::dim("Run it now with `serve uptime check`."));
        }
        Ok(())
    }
}

fn check(app: &App, json: bool) -> Result {
    let s = app.target(Kind::Any)?;
    let name = s.s("name");
    let r = app
        .api()?
        .post(&format!("/services/{}/monitor/check", p(s.s("id"))), &empty())
        .map_err(|e| if e.to_string().contains("Save the check first") { anyhow!("{name} has no uptime check yet. Set one with `serve uptime set /health`") } else { e })?;
    let (r, is_up) = (&r["result"], r["result"].yes("ok"));
    if json {
        ui::json(r)?;
        return if is_up { Ok(()) } else { Err(Exit(ERROR, String::new()).into()) };
    }
    let parts = [r["statusCode"].as_i64().map(|n| format!("status {n}")), r["latencyMs"].as_i64().map(|n| format!("{n} ms"))].into_iter().flatten().collect::<Vec<_>>();
    let detail = if parts.is_empty() { String::new() } else { format!(" ({})", parts.join(", ")) };
    if is_up {
        ui::success(&format!("{} is up{detail}.", ui::bold(name)));
        return Ok(());
    }
    bail!("{name} is down{detail}: {}", or(r.s("error"), "the check failed"))
}

/* Requests */

/// The API gives no more than this at once.
const PAGE: usize = 500;

/// Show the request log of a service
///
/// Show single requests that reached the service through the proxy, newest first. They are kept only while the service's request log is
/// on (its Monitoring settings in the dashboard), and only the status groups it keeps (4xx and 5xx by default).
///
/// --status filters by status group (5xx, or 4,5), --path by part of the path, --method by method. --since 1h shows the last hour; --from
/// and --to take RFC 3339 times or Unix seconds. --limit is how many to show (default 100).
#[derive(Args)]
#[command(after_help = "Examples:\n  serve requests\n  serve requests api --status 5xx --since 1h\n  serve requests --path /checkout --method POST --limit 500 --json")]
pub struct Requests {
    #[arg(value_name = "SERVICE")]
    name: Option<String>,
    /// Status groups, like 5xx or 4,5
    #[arg(long)]
    status: Option<String>,
    /// Only paths that contain this
    #[arg(long)]
    path: Option<String>,
    /// Only this method, like POST
    #[arg(long)]
    method: Option<String>,
    /// Only the last so long, like 30m or 2h
    #[arg(long, value_parser = seconds, value_name = "DURATION", conflicts_with = "from")]
    since: Option<i64>,
    /// Only from this time (RFC 3339 or Unix seconds)
    #[arg(long, value_name = "TIME")]
    from: Option<String>,
    /// Only before this time (RFC 3339 or Unix seconds)
    #[arg(long, value_name = "TIME")]
    to: Option<String>,
    /// How many requests to show
    #[arg(long, short = 'n', default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..))]
    limit: u32,
    #[command(flatten)]
    out: Output,
}

fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

impl Requests {
    pub fn run(self, app: &App) -> Result {
        app.set_service(self.name)?;
        let s = app.target(Kind::Any)?;
        let from = self.since.map(|n| iso(Utc::now() - TimeDelta::seconds(n))).or(self.from);
        let asked = [("status", self.status), ("path", self.path), ("method", self.method), ("from", from), ("to", self.to)];
        let filters: Vec<(&str, String)> = asked.into_iter().filter_map(|(k, v)| Some((k, v.filter(|v| !v.is_empty())?))).collect();
        let (mut all, mut before, most): (Vec<Value>, Option<String>, usize) = (Vec::new(), None, self.limit as usize);
        while all.len() < most {
            let mut query = filters.clone();
            query.push(("limit", (most - all.len()).min(PAGE).to_string()));
            query.extend(before.map(|b| ("before", b)));
            let r = app.api()?.get_with(&format!("/services/{}/request-log", p(s.s("id"))), &query)?;
            all.extend_from_slice(r.list("requests"));
            before = r.text("next").map(str::to_owned);
            if before.is_none() || r.list("requests").is_empty() {
                break;
            }
        }
        if self.out.json {
            return ui::json(&all.into());
        }
        if all.is_empty() {
            ui::info(&format!("No requests of {} match. The request log keeps requests only while it is on (Monitoring settings in the dashboard).", s.s("name")));
            return Ok(());
        }
        let rows = all.iter().map(|r| {
            let took = r["durationMs"].as_i64().map(|n| format!("{n}ms")).unwrap_or_default();
            let url = short(&format!("{}{}", r.s("hostname"), r.s("path")), 70);
            vec![ui::ago(r.s("time")), r.int("status").to_string(), r.s("method").into(), url, took, r.s("ip").into(), r.s("answeredBy").into()]
        });
        ui::table(&["WHEN", "STATUS", "METHOD", "URL", "TOOK", "IP", "ANSWERED BY"], rows.collect());
        Ok(())
    }
}

/* Incidents */

const IMPACTS: [&str; 3] = ["minor", "major", "critical"];
const STATES: [&str; 4] = ["investigating", "identified", "monitoring", "resolved"];
const MAINTENANCE_STATES: [&str; 3] = ["scheduled", "in-progress", "completed"];

/// Report incidents and plan maintenance on a status page
///
/// List the incidents and maintenance of a status page, newest first, with their state. --open lists only ongoing ones. The page is
/// --page (a name, slug or id), or the organization's only one. Subcommands report an incident or plan maintenance, post updates, change
/// and delete them. Needs the status-pages.manage permission.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve incidents --open\n  serve incidents create \"Checkout errors\" --message \"We are looking into it\" --impact major\n  serve incidents update \"Checkout errors\" \"Fixed, watching it\" --state monitoring"
)]
pub struct Incidents {
    /// The status page (name, slug or id; default: the only one)
    #[arg(long, global = true, value_name = "NAME")]
    page: Option<String>,
    /// Only ongoing incidents and maintenance not ended
    #[arg(long)]
    open: bool,
    /// How many to show (at most 200)
    #[arg(long, short = 'n', default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=200))]
    limit: u32,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<IncidentsCommand>,
}

#[derive(Subcommand)]
enum IncidentsCommand {
    /// Report an incident, or plan maintenance
    ///
    /// Report an incident on the status page: --message says what is happening (@file or - reads it), --impact is minor, major (default)
    /// or critical, --state is investigating (default), identified, monitoring or resolved. --component names the affected components
    /// (repeat it).
    ///
    /// --maintenance plans maintenance instead: it needs --starts and --ends (times like 2026-10-06T22:00:00Z).
    ///
    /// Subscribers and the page's team channels are told, unless --no-notify.
    #[command(
        after_help = "Examples:\n  serve incidents create \"Checkout errors\" --message \"We are looking into it\" --component Checkout\n  serve incidents create \"Database upgrade\" --maintenance --starts 2026-10-06T22:00:00Z --ends 2026-10-06T23:00:00Z"
    )]
    Create {
        title: String,
        /// What is happening (@file or - reads it)
        #[arg(long, short)]
        message: Option<String>,
        /// How bad it is
        #[arg(long, default_value = "major", value_parser = IMPACTS)]
        impact: String,
        /// How far it is (default investigating)
        #[arg(long, value_parser = STATES, conflicts_with = "maintenance")]
        state: Option<String>,
        /// An affected component (name or id; repeat)
        #[arg(long, value_name = "NAME")]
        component: Vec<String>,
        /// Plan maintenance instead of an incident
        #[arg(long, requires_all = ["starts", "ends"])]
        maintenance: bool,
        /// When the maintenance starts (like 2026-10-06T22:00:00Z)
        #[arg(long, value_name = "TIME", value_parser = time, requires = "maintenance")]
        starts: Option<String>,
        /// When the maintenance ends
        #[arg(long, value_name = "TIME", value_parser = time, requires = "maintenance")]
        ends: Option<String>,
        /// Do not tell subscribers and channels
        #[arg(long)]
        no_notify: bool,
    },
    /// Post an update to an incident or maintenance
    ///
    /// Post an update (the message; @file or - reads it). --state is required: investigating, identified, monitoring or resolved for an
    /// incident (resolved closes it); scheduled, in-progress or completed for maintenance (completed ends it now). The incident is its id
    /// or title. Subscribers and the page's team channels are told, unless --no-notify.
    #[command(
        after_help = "Examples:\n  serve incidents update \"Checkout errors\" \"A fix is deployed\" --state monitoring\n  serve incidents update 4f2a \"All good again\" --state resolved"
    )]
    Update {
        incident: String,
        message: String,
        /// The state after this update
        #[arg(long)]
        state: String,
        /// Do not tell subscribers and channels
        #[arg(long)]
        no_notify: bool,
    },
    /// Change an incident or maintenance without notifying anyone
    ///
    /// Change the title, --impact, affected --component list (repeat; it replaces the list), --starts and --ends of maintenance, or the
    /// --postmortem (@file or - reads it; "" removes it). Only the flags you pass change, and nobody is notified: post an update for news.
    /// The incident is its id or title.
    #[command(after_help = "Examples:\n  serve incidents edit \"Checkout errors\" --impact critical\n  serve incidents edit 4f2a --postmortem @postmortem.md")]
    Edit {
        incident: String,
        /// A new title
        #[arg(long)]
        title: Option<String>,
        /// How bad it is
        #[arg(long, value_parser = IMPACTS)]
        impact: Option<String>,
        /// An affected component (name or id; repeat; replaces the list)
        #[arg(long, value_name = "NAME")]
        component: Vec<String>,
        /// When the maintenance starts
        #[arg(long, value_name = "TIME", value_parser = time)]
        starts: Option<String>,
        /// When the maintenance ends
        #[arg(long, value_name = "TIME", value_parser = time)]
        ends: Option<String>,
        /// The postmortem (@file or - reads it; "" removes it)
        #[arg(long, value_name = "TEXT")]
        postmortem: Option<String>,
    },
    /// Delete an incident or maintenance
    ///
    /// Delete an incident or maintenance from the status page and its history, with every update. To close one, post an update with --state
    /// resolved instead. Asks first unless --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve incidents rm \"Test incident\" --yes")]
    Rm {
        incident: String,
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
    },
}

/// A time, in UTC.
fn time(text: &str) -> Result<String, String> {
    ui::time(text).map(iso).ok_or_else(|| "write a time like 2026-10-06T22:00:00Z".into())
}

/// The text itself, a file with @file, or standard input for "-".
fn message(typed: &str) -> Result<String> {
    match typed.strip_prefix('@') {
        Some(file) => read_text(file).map(|t| t.trim().to_owned()),
        None if typed == "-" => read_text(typed).map(|t| t.trim().to_owned()),
        None => Ok(typed.to_owned()),
    }
}

/// The state of an incident. A maintenance has that of its last update.
fn state(n: &Value) -> &str {
    let last = n.list("updates").last().map(|u| u.s("state"));
    n.text("state").or(last).unwrap_or(if n.text("resolvedAt").is_some() { "completed" } else { "scheduled" })
}

/// A status page, and the path of its API.
struct Page(Value, String);

impl Page {
    fn find(app: &App, name: Option<&str>) -> Result<Self> {
        let all = app.api()?.list("/status-pages", "statusPages")?;
        let page = match (name.filter(|n| !n.is_empty()), &all[..]) {
            (Some(name), _) => pick(&all, name, "status page", "serve incidents --page <name>", &["name", "slug"])?,
            (None, []) => bail!("this organization has no status page. Make one in the dashboard first"),
            (None, [one]) => one,
            _ => return Err(usage(format!("there are {} status pages: pick one with --page ({})", all.len(), names(&all)))),
        };
        Ok(Self(page.clone(), format!("/status-pages/{}", p(page.s("id")))))
    }

    /// By its id or title, among the newest 200.
    fn incident(&self, app: &App, name: &str) -> Result<(Value, String)> {
        let all = app.api()?.list(&format!("{}/incidents?limit=200", self.1), "incidents")?;
        let n = pick(&all, name, "incident", "serve incidents", &["title"])?;
        Ok((n.clone(), format!("{}/incidents/{}", self.1, p(n.s("id")))))
    }

    fn components(&self, app: &App, names: &[String]) -> Result<Value> {
        let all = app.api()?.list(&format!("{}/components", self.1), "components")?;
        names.iter().map(|n| pick(&all, n, "component", "the status page's settings in the dashboard", &["name"]).map(|c| c["id"].clone())).collect()
    }
}

impl Incidents {
    pub fn run(self, app: &App) -> Result {
        let page = || Page::find(app, self.page.as_deref());
        let Some(command) = self.command else {
            return list_incidents(app, &page()?, self.open, self.limit, self.out.json);
        };
        is_list_only(self.out.json)?;
        match command {
            IncidentsCommand::Create { title, message: text, impact, state, component, maintenance, starts, ends, no_notify } => {
                let title = title.trim();
                if title.is_empty() {
                    return Err(usage("give the incident a title"));
                }
                if !maintenance && text.as_deref().unwrap_or_default().is_empty() {
                    return Err(usage("say what is happening with --message"));
                }
                let mut body = json!({
                    "title": title, "kind": if maintenance { "maintenance" } else { "incident" }, "impact": impact,
                    "body": message(text.as_deref().unwrap_or_default())?, "notify": !no_notify,
                });
                if maintenance {
                    (body["startsAt"], body["endsAt"]) = (starts.into(), ends.into());
                } else {
                    body["state"] = state.as_deref().unwrap_or("investigating").into();
                }
                let page = page()?;
                if !component.is_empty() {
                    body["componentIds"] = page.components(app, &component)?;
                }
                let r = app.api()?.post(&format!("{}/incidents", page.1), &body)?;
                let what = if maintenance { "Planned the maintenance" } else { "Reported the incident" };
                ui::success(&format!("{what} {} on {}.", ui::bold(title), page.0.s("name")));
                if let Some(id) = r.text("id").or_else(|| r["incident"].text("id")) {
                    ui::line(&ui::dim(&format!("Post updates with `serve incidents update {id} \"<message>\" --state <state>`.")));
                }
            }
            IncidentsCommand::Update { incident, message: text, state, no_notify } => {
                let text = message(&text)?;
                if text.is_empty() {
                    return Err(usage("the message is empty"));
                }
                let (n, path) = page()?.incident(app, &incident)?;
                let states = if n.s("kind") == "maintenance" { &MAINTENANCE_STATES[..] } else { &STATES };
                if !states.contains(&state.as_str()) {
                    return Err(usage(format!("the state of {} {} is one of {}", n.s("kind"), n.s("title"), states.join(", "))));
                }
                app.api()?.post(&format!("{path}/updates"), &json!({ "state": state, "body": text, "notify": !no_notify }))?;
                ui::success(&format!("Posted an update to {} ({state}).", ui::bold(n.s("title"))));
            }
            IncidentsCommand::Edit { incident, title, impact, component, starts, ends, postmortem } => {
                let mut body = empty();
                if title.as_ref().is_some_and(|t| t.trim().is_empty()) {
                    return Err(usage("--title cannot be empty"));
                }
                for (key, value) in [("title", title), ("impact", impact), ("startsAt", starts), ("endsAt", ends)] {
                    if let Some(v) = value {
                        body[key] = v.into();
                    }
                }
                if let Some(t) = postmortem {
                    body["postmortem"] = Some(message(&t)?).filter(|t| !t.is_empty()).into();
                }
                if body == empty() && component.is_empty() {
                    return Err(usage("say what to change: --title, --impact, --component, --starts, --ends or --postmortem"));
                }
                let page = page()?;
                let (n, path) = page.incident(app, &incident)?;
                if !component.is_empty() {
                    body["componentIds"] = page.components(app, &component)?;
                }
                app.api()?.patch(&path, &body)?;
                ui::success(&format!("Saved {}.", ui::bold(or(body.s("title"), n.s("title")))));
            }
            IncidentsCommand::Rm { incident, yes } => {
                let page = page()?;
                let (n, path) = page.incident(app, &incident)?;
                let (kind, title) = (n.s("kind"), n.s("title"));
                confirm_yes(&format!("Delete {kind} \"{title}\" from {}, with its history?", page.0.s("name")), "delete it", yes)?;
                app.api()?.delete(&path)?;
                ui::success(&format!("Deleted {kind} {}.", ui::bold(title)));
            }
        }
        Ok(())
    }
}

fn list_incidents(app: &App, page: &Page, open: bool, limit: u32, json: bool) -> Result {
    let more = if open { "&open=true" } else { "" };
    let all = app.api()?.list(&format!("{}/incidents?limit={limit}{more}", page.1), "incidents")?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("{} has {}.", page.0.s("name"), if open { "nothing ongoing" } else { "no incidents or maintenance" }));
        return Ok(());
    }
    let rows = all.iter().map(|n| {
        let at = match n.text("startsAt") {
            Some(t) if n.s("kind") == "maintenance" => format!("from {}", when(t)),
            _ => ui::ago(n.s("createdAt")),
        };
        vec![short(n.s("title"), 50), n.s("kind").into(), ui::status(state(n)), n.s("impact").into(), at, n.s("id").into()]
    });
    ui::table(&["TITLE", "KIND", "STATE", "IMPACT", "WHEN", "ID"], rows.collect());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_times() {
        assert_eq!(time("2026-10-06T22:00:00+02:00").unwrap(), "2026-10-06T20:00:00Z");
        assert!(time("tomorrow").is_err());
        assert!(interval("45s").is_err() && interval("5m") == Ok(300) && timeout("500ms").is_err() && timeout("1500ms") == Ok(1500));
    }

    #[test]
    fn knows_the_state() {
        assert_eq!(state(&json!({ "state": "resolved" })), "resolved");
        assert_eq!(state(&json!({ "state": null, "updates": [{ "state": "scheduled" }, { "state": "in-progress" }] })), "in-progress");
        assert_eq!(state(&json!({ "resolvedAt": "x" })), "completed");
        assert_eq!(state(&json!({})), "scheduled");
    }
}
