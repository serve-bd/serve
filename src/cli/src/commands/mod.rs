//! The commands. Each file has those of one subject. Below is what many of them do in the same way.

use std::{
    collections::HashMap,
    io::{Read, Write},
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use chrono::{DateTime, Local, TimeDelta, Utc};
use clap::Args;
use serde_json::Value;

use crate::{
    api::{ApiError, Json, empty, is_passing, p},
    app::{App, is_named},
    errors::{Cancelled, Result, need_choice, usage},
    text::clean_line,
    ui,
};

pub mod certificates;
pub mod cloudflare;
pub mod compose;
pub mod config_file;
pub mod console;
pub mod db;
pub mod deploy;
pub mod domains;
pub mod files;
pub mod instance;
pub mod integrations;
pub mod link;
pub mod log_drains;
pub mod login;
pub mod monitor;
pub mod networks;
pub mod previews;
pub mod projects;
pub mod servers;
pub mod service;
pub mod services;
pub mod ssh_keys;
pub mod stack;
pub mod tags;
pub mod tasks;
pub mod team;
pub mod templates;
pub mod variables;

/* Flags */

#[derive(Args, Clone, Copy)]
pub struct Output {
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct InProject {
    /// Project name or id (default: the linked one)
    #[arg(long, short, global = true, value_name = "NAME")]
    pub project: Option<String>,
}

/// The --json of a group is for its list: a script that asked for JSON must not get text from another command.
pub fn is_list_only(json: bool) -> Result {
    if json { Err(usage("this command does not print JSON: --json works on lists and on show commands")) } else { Ok(()) }
}

/// Seconds, from "90", "90s", "30m" or "1h30m".
pub fn seconds(text: &str) -> Result<i64, String> {
    let millis = milliseconds(text).map_err(|_| format!("\"{text}\" is not a duration like 90s, 30m or 1h"));
    text.parse().or_else(|_| millis.map(|m| m / 1000))
}

pub fn milliseconds(text: &str) -> Result<i64, String> {
    let wrong = || format!("\"{text}\" is not a duration like 500ms, 10s or 1m");
    let (mut rest, mut total) = (text, 0.0);
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit() && c != '.').ok_or_else(wrong)?;
        let number: f64 = rest[..digits].parse().map_err(|_| wrong())?;
        rest = &rest[digits..];
        let end = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
        total += number
            * match &rest[..end] {
                "ms" => 1.0,
                "s" => 1000.0,
                "m" => 60_000.0,
                "h" => 3_600_000.0,
                _ => return Err(wrong()),
            };
        rest = &rest[end..];
    }
    if text.is_empty() { Err(wrong()) } else { Ok(total as i64) }
}

/// A secret: given, in a file, on standard input, or typed. `what` is its name in messages, and `flag` its flag.
pub fn secret(value: Option<String>, file: Option<String>, stdin: bool, what: &str, flag: &str) -> Result<String> {
    let (value, file) = (value.filter(|v| !v.is_empty()), file.filter(|f| !f.is_empty()));
    if usize::from(value.is_some()) + usize::from(file.is_some()) + usize::from(stdin) > 1 {
        return Err(usage(format!("give the {what} once: --{flag}, --{flag}-file or --secret-stdin")));
    }
    if let Some(v) = value {
        return Ok(v);
    }
    if let Some(from) = file.or_else(|| stdin.then(|| "-".into())) {
        let text = read_text(&from)?;
        let text = text.trim_end_matches(['\r', '\n']);
        if text.trim().is_empty() {
            bail!("{} is empty: no {what} given", if from == "-" { "stdin" } else { &from });
        }
        return Ok(text.to_owned());
    }
    let typed = need_choice(ui::password(&upper(what)), &format!("give the {what} with --{flag}-file, --secret-stdin or --{flag}"))?;
    if typed.is_empty() {
        bail!("no {what} given");
    }
    Ok(typed)
}

/// A file of at most 1 MB, or standard input for "-".
pub fn read_text(from: &str) -> Result<String> {
    let mut text = String::new();
    if from == "-" {
        std::io::stdin().take(1 << 20).read_to_string(&mut text).context("cannot read standard input")?;
    } else {
        std::fs::File::open(from).and_then(|f| f.take(1 << 20).read_to_string(&mut text)).with_context(|| format!("cannot read {from}"))?;
    }
    Ok(text)
}

/* Asking before something is gone. --yes is for scripts, which are never asked */

pub fn confirm_name(what: &str, name: &str, yes: bool) -> Result {
    if yes {
        return Ok(());
    }
    if !ui::is_interactive() {
        return Err(usage(format!("deleting {what} needs --yes when there is no terminal to ask")));
    }
    if ui::input(&format!("Type {name} to delete it"), name, "")? != name {
        bail!("the name did not match: nothing was deleted");
    }
    Ok(())
}

/// Before the data of something is replaced.
pub fn confirm_typed(action: &str, name: &str, yes: bool) -> Result {
    if yes {
        return Ok(());
    }
    if !ui::is_interactive() {
        return Err(usage(format!("to {action}, pass --yes (there is no terminal to ask)")));
    }
    if ui::input(&format!("Type {name} to {action}"), name, "")? != name {
        bail!("the name did not match: nothing was changed");
    }
    Ok(())
}

pub fn confirm_yes(question: &str, action: &str, yes: bool) -> Result {
    if yes {
        return Ok(());
    }
    if !ui::is_interactive() {
        return Err(usage(format!("to {action}, pass --yes (there is no terminal to ask)")));
    }
    if ui::confirm(question, false)? { Ok(()) } else { Err(Cancelled.into()) }
}

/* Rights */

pub const SERVER_ADMIN: &str = "an admin of the organization that owns the server (a Root admin for the instance's own servers)";
pub const INTEGRATIONS: &str = "the Manage integrations permission (integrations.manage)";
pub const ROOT_ADMIN: &str = "an admin of the Root organization (the admin of this Serve instance); for a token, its owner needs that role";

/// Says what an action needs when it was refused. A missing right of a token is named by the server itself.
pub fn needs<T>(r: Result<T>, what: &str) -> Result<T> {
    r.map_err(|e| {
        let said = match e.downcast_ref::<ApiError>() {
            Some(a) if a.status == 403 => a.message.trim(),
            _ => return e,
        };
        match said {
            "" => anyhow!("You are not allowed to do this. This needs {what}"),
            t if t.contains("It needs") => anyhow!("{t}"),
            t => anyhow!("{}. This needs {what}", t.trim_end_matches('.')),
        }
    })
}

/* Finding */

/// The one that an argument names: by its id, or else by one of these fields, in any case. `list` is the command that
/// shows them all.
pub fn pick<'a>(all: &'a [Value], name: &str, what: &str, list: &str, fields: &[&str]) -> Result<&'a Value> {
    if let Some(v) = all.iter().find(|v| v.s("id") == name) {
        return Ok(v);
    }
    let same = |v: &&Value| fields.iter().any(|f| v.text(f).is_some_and(|t| t.to_lowercase() == name.to_lowercase()));
    let found: Vec<&Value> = all.iter().filter(same).collect();
    match found[..] {
        [] => bail!("there is no {what} \"{name}\". See `{list}`"),
        [one] => Ok(one),
        _ => bail!("{} {what}s match \"{name}\": use the id ({})", found.len(), join(&found, "id")),
    }
}

/// The ids of projects that were named.
pub fn project_ids(app: &App, names: &[String]) -> Result<Vec<String>> {
    let all = app.api()?.list("/projects", "projects")?;
    let mut ids: Vec<String> = Vec::new();
    for name in names {
        let id = pick(&all, name, "project", "serve projects ls", &["name"])?.s("id");
        if !ids.iter().any(|i| i == id) {
            ids.push(id.into());
        }
    }
    Ok(ids)
}

/// Of one thing in a service, like a task: the error names the others.
pub fn of_service(all: Vec<Value>, name: &str, service: &str, what: &str) -> Result<Value> {
    let names = all.iter().map(|v| v.s("name")).collect::<Vec<_>>().join(", ");
    let at = all.iter().position(|v| v.s("id") == name).or_else(|| all.iter().position(|v| is_named(v, name)));
    match at {
        Some(i) => Ok(all.into_iter().nth(i).unwrap_or_default()),
        None if all.is_empty() => bail!("{service} has no {what}s"),
        None => bail!("{service} has no {what} \"{name}\". It has: {names}"),
    }
}

/// What things are called by their id. Nothing, when they cannot be read.
pub fn names_of(app: &App, path: &str, key: &str) -> HashMap<String, String> {
    let all = app.api().and_then(|api| api.list(path, key)).unwrap_or_default();
    all.iter().map(|v| (v.s("id").to_owned(), v.s("name").to_owned())).collect()
}

/// The id of an S3 storage, by its id, name or bucket.
pub fn find_storage(app: &App, name: &str) -> Result<String> {
    let all = app.api()?.list("/s3-destinations", "destinations")?;
    if all.iter().any(|d| d.s("id") == name) {
        return Ok(name.to_owned());
    }
    let found: Vec<&Value> = all.iter().filter(|d| is_named(d, name) || d.s("bucket") == name).collect();
    match found[..] {
        [] => bail!("there is no S3 storage named \"{name}\". Add it in Settings first"),
        [one] => Ok(one.s("id").to_owned()),
        _ => bail!("{} S3 storages match \"{name}\". Use the storage's id instead", found.len()),
    }
}

/// A kind of saved thing with a name, like the registries: how it is listed, found, tested and deleted.
pub struct Things {
    pub path: &'static str,
    pub key: &'static str,
    pub what: &'static str,
    /// The command that lists them.
    pub list: &'static str,
}

/// What `rm` of a saved thing takes.
#[derive(Args)]
pub struct Gone {
    name: String,
    /// Do not ask for the name
    #[arg(long, short)]
    yes: bool,
}

impl Things {
    pub fn all(&self, app: &App) -> Result<Vec<Value>> {
        app.api()?.list(self.path, self.key)
    }

    pub fn find(&self, app: &App, name: &str) -> Result<Value> {
        pick(&self.all(app)?, name, self.what, self.list, &["name"]).cloned()
    }

    pub fn at(&self, v: &Value) -> String {
        format!("{}/{}", self.path, p(v.s("id")))
    }

    /// `{}` in `done` is the name.
    pub fn test(&self, app: &App, name: &str, done: &str) -> Result {
        let v = self.find(app, name)?;
        app.api()?.post(&format!("{}/test", self.at(&v)), &empty())?;
        ui::success(&done.replace("{}", &ui::bold(v.s("name"))));
        Ok(())
    }

    pub fn remove(&self, app: &App, Gone { name, yes }: &Gone) -> Result {
        let v = self.find(app, name)?;
        confirm_name(&format!("a {}", self.what), v.s("name"), *yes)?;
        app.api()?.delete(&self.at(&v))?;
        ui::success(&format!("Deleted {}.", ui::bold(v.s("name"))));
        Ok(())
    }
}

/* Texts */

pub fn join<'a>(all: impl IntoIterator<Item = &'a &'a Value>, field: &str) -> String {
    all.into_iter().map(|v| v.s(field)).collect::<Vec<_>>().join(", ")
}

pub fn names(all: &[Value]) -> String {
    all.iter().map(|v| v.s("name")).collect::<Vec<_>>().join(", ")
}

/// The first ones, and how many more there are.
pub fn some_of(all: &[String], most: usize) -> String {
    let first = all[..all.len().min(most)].join(", ");
    if all.len() > most { format!("{first} and {} more", all.len() - most) } else { first }
}

/// The parts of "a,b, c".
pub fn parts(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect()
}

pub fn upper(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// One line of at most so many characters.
pub fn short(text: &str, most: usize) -> String {
    let text = text.trim().replace('\n', " ");
    if text.chars().count() > most { text.chars().take(most - 3).collect::<String>() + "..." } else { text }
}

/// A time that is over ("5m ago") or to come ("in 3d").
pub fn when(text: &str) -> String {
    let now = Utc::now();
    let Some(t) = ui::time(text).filter(|t| *t > now) else { return ui::ago(text) };
    let left: TimeDelta = t - now;
    match left.num_hours() {
        0 => format!("in {}m", left.num_minutes() + 1),
        h @ 1..24 => format!("in {h}h"),
        h @ 24..1440 => format!("in {}d", h / 24),
        _ => day(t),
    }
}

pub fn day(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%Y-%m-%d").to_string()
}

/* Waiting */

pub const PAUSE: Duration = Duration::from_secs(2);

/// Asks `check` until it has an answer. A few that fail in a row are borne. Ctrl+C stops the waiting, and not what runs on
/// the server: then there is no answer, and `hint` says how to look at it later.
pub fn wait_for<T>(app: &App, what: &str, hint: &str, mut check: impl FnMut() -> Result<Option<T>>) -> Result<Option<T>> {
    let (stop, wheel) = (app.stop(), ui::Spinner::new(what));
    let mut failed = 0;
    loop {
        match check() {
            Ok(Some(v)) => return Ok(Some(v)),
            Ok(None) => failed = 0,
            Err(_) if stop.is_set() => {}
            Err(e) if !is_passing(&e) => return Err(e),
            Err(e) => {
                failed += 1;
                if failed >= 5 {
                    bail!("{e} (stopped waiting; {hint})");
                }
            }
        }
        if stop.wait(PAUSE) {
            drop(wheel);
            ui::info(&format!("Stopped waiting. It goes on on the server: {hint}"));
            return Ok(None);
        }
    }
}

/// A log on the server that grows, shown line by line above a turning wheel.
pub struct Growing {
    title: String,
    wheel: Option<ui::Spinner>,
    shown: usize,
}

impl Growing {
    pub fn new(title: String) -> Self {
        Self { wheel: Some(ui::Spinner::new(&title)), title, shown: 0 }
    }

    /// Prints the lines that are new and whole.
    pub fn show(&mut self, log: &str) {
        let Some(new) = log.get(self.shown..) else {
            self.shown = 0;
            return;
        };
        let Some(end) = new.rfind('\n') else { return };
        self.wheel = None;
        new[..end].lines().for_each(|l| ui::line(&ui::dim(&clean_line(l, false))));
        self.shown += end + 1;
        self.wheel = Some(ui::Spinner::new(&self.title));
    }

    /// Without a terminal it is a line of its own.
    pub fn say(&mut self, text: &str) {
        match &self.wheel {
            Some(w) if ui::err_is_terminal() => w.say(text),
            _ => ui::line(&ui::dim(text)),
        }
    }
}

/// How long something took, between two times of an answer.
pub fn took(v: &Value, from: &str, to: &str) -> String {
    match (ui::time(v.s(from)), ui::time(v.s(to))) {
        (Some(a), Some(b)) => ui::duration((b - a).to_std().unwrap_or_default()),
        _ => String::new(),
    }
}

/// Writes a file that must not be there yet.
pub fn write_new(path: &std::path::Path, text: &[u8], force: bool) -> Result {
    if path.exists() && !force {
        bail!("{} already exists. Pass --force to overwrite it", path.display());
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).and_then(|mut f| f.write_all(text)).with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_durations() {
        assert_eq!(["90", "90s", "30m", "1h30m", "1.5h"].map(|t| seconds(t).unwrap()), [90, 90, 1800, 5400, 5400]);
        assert_eq!(milliseconds("250ms").unwrap(), 250);
        assert!(["", "x", "5 m", "5d", "s", "-5s"].iter().all(|t| seconds(t).is_err()));
    }

    #[test]
    fn finds_by_id_first() {
        let all = [json!({ "id": "a", "name": "b" }), json!({ "id": "b", "name": "c" }), json!({ "id": "x", "name": "C" })];
        let find = |name| pick(&all, name, "thing", "serve things", &["name"]);
        assert_eq!(find("b").unwrap().s("id"), "b");
        assert_eq!(find("B").unwrap().s("id"), "a");
        assert!(find("c").unwrap_err().to_string().contains("2 things match \"c\": use the id (b, x)"));
        assert!(find("d").unwrap_err().to_string().contains("See `serve things`"));
    }

    #[test]
    fn says_when() {
        let at = |t: TimeDelta| when(&(Utc::now() + t).to_rfc3339());
        assert_eq!([at(TimeDelta::minutes(4)), at(TimeDelta::minutes(150)), at(TimeDelta::hours(50)), at(TimeDelta::minutes(-5))], ["in 4m", "in 2h", "in 2d", "5m ago"]);
    }

    #[test]
    fn shortens() {
        assert_eq!((short("a\nb", 9), short("abcdefghij", 8), upper("éa"), parts(" a, ,b ")), ("a b".into(), "abcde...".into(), "Éa".into(), vec!["a".into(), "b".into()]));
    }
}
