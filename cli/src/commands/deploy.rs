//! Deployments: of a folder, of what ran before, and what becomes of them.

use std::{
    fs::File,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail};
use clap::Args;
use reqwest::{Method, blocking::Body};
use serde_json::{Value, json};

use super::link;
use crate::{
    api::{ApiError, Ask, Client, Json, NetworkError, empty, is_passing, is_status, p},
    app::{App, Kind, Stop, kind_of, or},
    config::{Link, home},
    errors::{DEPLOYED, Exit, Result, need_choice, usage},
    git, pack,
    text::{Cleaner, first_line},
    ui,
};

/* What a deployment is */

pub fn list(api: &Client, service: &str, most: u32) -> Result<Vec<Value>> {
    crate::api::take(api.get_with(&format!("/services/{}/deployments", p(service)), &[("limit", most.to_string())])?, "deployments")
}

fn one(api: &Client, id: &str) -> Result<Value> {
    api.one(&format!("/deployments/{}", p(id)), "deployment")
}

pub fn trigger(t: &str) -> &str {
    match t {
        "cli" => "CLI upload",
        "create" => "created",
        "webhook" => "git push",
        "deploy-hook" => "deploy hook",
        "api" => "API",
        other => other,
    }
}

/// Where its code is from, like "1a2b3c4 main Fix the header".
pub fn source(d: &Value) -> String {
    let message = first_line(d.s("commitMessage"));
    let short = if message.chars().count() > 60 { message.chars().take(57).collect::<String>() + "..." } else { message.to_owned() };
    let dirty = if d["upload"].yes("dirty") { "+ local changes" } else { "" };
    [git::short(d.s("commitSha")), d.s("branch"), &short, dirty].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The id of the deployment that an answer says was started. Empty: none was.
pub fn started_id(v: &Value) -> String {
    v.text("deploymentId").or_else(|| v.text("id")).or_else(|| v["deployment"].text("id")).unwrap_or_default().to_owned()
}

fn is_over(status: &str) -> bool {
    matches!(status, "success" | "failed" | "cancelled" | "superseded")
}

/* The build log */

/// Prints a log as it comes, clean and with a line end at its end.
struct Printer {
    cleaner: Cleaner,
    in_line: bool,
}

impl Printer {
    fn new() -> Self {
        Self { cleaner: Cleaner::new(ui::has_color()), in_line: false }
    }

    fn print(&mut self, text: &str) {
        let text = self.cleaner.clean(text);
        if let Some(c) = text.chars().last() {
            self.in_line = c != '\n';
            ui::out_raw(&text);
        }
    }

    fn end_line(&mut self) {
        if std::mem::take(&mut self.in_line) {
            ui::out("");
        }
    }
}

/// What comes in `text` after what was printed already: the server dropped the start of a very long log and sent the rest.
fn after<'a>(seen: &str, text: &'a str) -> &'a str {
    if seen.is_empty() {
        return text;
    }
    if let Some(i) = text.rfind(seen) {
        return &text[i + seen.len()..];
    }
    let least = seen.len().min(16);
    seen.char_indices().map(|(i, _)| &seen[i..]).filter(|end| end.len() >= least).find_map(|end| text.strip_prefix(end)).unwrap_or(text)
}

/// Prints the log of a deployment as it grows, asking only for what is new. Gives the status it ended with, or None after
/// Ctrl+C.
fn follow(api: &Client, id: &str, stop: &Stop, out: &mut Printer, mut on_status: impl FnMut(&str)) -> Result<Option<String>> {
    let path = format!("/deployments/{}/logs", p(id));
    let (mut offset, mut status, mut seen) = (0, String::new(), String::new());
    let mut failing: Option<Instant> = None;
    while !stop.is_set() {
        let query: &[(&str, String)] = if offset > 0 { &[("offset", offset.to_string())] } else { &[] };
        match api.get_with(&path, query) {
            Ok(r) => {
                failing = None;
                let next = r.int("offset");
                let text = if next < offset { after(&seen, r.s("logs")) } else { r.s("logs") };
                out.print(text);
                offset = next;
                seen += text;
                if let Some(cut) = (seen.len().saturating_sub(2048)..).find(|i| seen.is_char_boundary(*i)) {
                    seen.drain(..cut);
                }
                if r.s("status") != status {
                    r.s("status").clone_into(&mut status);
                    out.end_line();
                    on_status(&status);
                }
                if is_over(&status) {
                    out.end_line();
                    return Ok(Some(status));
                }
            }
            Err(e) if !is_passing(&e) || failing.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(120) => return Err(e),
            Err(_) => {}
        }
        stop.wait(Duration::from_secs(1));
    }
    out.end_line();
    Ok(None)
}

/// `serve logs --build`.
pub fn build_log(app: &App, id: &str, follows: bool) -> Result {
    let api = app.api()?;
    let id = if id.is_empty() || id == "latest" {
        let s = app.target(Kind::Any)?;
        let newest = list(api, s.s("id"), 1)?.into_iter().next().ok_or_else(|| anyhow!("{} has no deployments yet", s.s("name")))?;
        ui::line(&ui::dim(&format!("Deployment {} ({}, {})", newest.s("id"), newest.s("status"), ui::ago(newest.s("createdAt")))));
        newest.s("id").to_owned()
    } else {
        id.to_owned()
    };
    let mut out = Printer::new();
    if !follows {
        out.print(api.get(&format!("/deployments/{}/logs", p(&id)))?.s("logs"));
        out.end_line();
        return Ok(());
    }
    match follow(api, &id, app.stop(), &mut out, |_| {})?.as_deref() {
        None => Ok(()),
        Some("success") => {
            ui::success("The deployment succeeded.");
            Ok(())
        }
        Some("failed") => {
            let why = one(api, &id).map(|d| d.s("error").to_owned()).unwrap_or_default();
            Err(Exit(DEPLOYED, if why.is_empty() { "the deployment failed".into() } else { format!("the deployment failed: {why}") }).into())
        }
        Some(other) => Err(Exit(DEPLOYED, format!("the deployment ended: {other}")).into()),
    }
}

/// Follows a deployment to its end. Ctrl+C asks whether to cancel it, to leave, or to go on. One that does not succeed ends
/// with code 3.
pub fn wait(app: &App, s: &Value, id: &str) -> Result {
    let api = app.api()?;
    ui::line(&ui::dim(&format!("Deployment {id}  {}/deployments", app.page_of(s)?)));
    let (stop, mut out, start) = (app.stop(), Printer::new(), Instant::now());
    let status = loop {
        let on_status = |status: &str| match status {
            "queued" => ui::line(&ui::dim("Queued, waiting for a free build slot...")),
            "waiting" => ui::line(&ui::yellow("Waiting for someone to approve this deployment in the dashboard...")),
            _ => {}
        };
        if let Some(status) = follow(api, id, stop, &mut out, on_status)? {
            break status;
        }
        if !ui::is_interactive() {
            ui::info(&format!("Stopped following. The deployment keeps going: serve logs --build {id}"));
            return Err(Exit(130, String::new()).into());
        }
        stop.reset();
        let options = vec![("Detach: the deployment keeps going".to_owned(), 'd'), ("Cancel the deployment".into(), 'c'), ("Keep watching".into(), 'w')];
        match ui::select("Stop watching this deployment?", options).unwrap_or('d') {
            'c' => {
                api.post(&format!("/deployments/{}/cancel", p(id)), &empty()).map_err(|e| e.context("could not cancel the deployment"))?;
                ui::info("Cancelling...");
            }
            'd' => {
                ui::info(&format!("Detached. The deployment keeps going. Follow it again with: serve logs --build {id} -f"));
                return Ok(());
            }
            _ => {}
        }
    };
    let d = one(api, id).unwrap_or_default();
    let took = ui::time(d.s("finishedAt")).zip(ui::time(d.s("startedAt"))).and_then(|(end, from)| (end - from).to_std().ok());
    let why = match status.as_str() {
        "success" => {
            ui::success(&format!("Deployed {} in {}.", ui::bold(s.s("name")), ui::duration(took.unwrap_or_else(|| start.elapsed()))));
            let url = app.url_of(s);
            if !url.is_empty() {
                ui::info(&format!("  {}", ui::bold(&ui::cyan(&url))));
            }
            return Ok(());
        }
        "cancelled" => "the deployment was cancelled".into(),
        "superseded" => format!("a newer deployment of {} replaced this one", s.s("name")),
        _ if !d.s("error").is_empty() => format!("the deployment failed: {}", d.s("error")),
        _ => "the deployment failed. See the log above".into(),
    };
    Err(Exit(DEPLOYED, why).into())
}

/// Says that a deployment was started, and follows it unless nobody wants to wait.
pub fn started(app: &App, s: &Value, id: &str, what: &str, no_wait: bool) -> Result {
    if !id.is_empty() && !no_wait {
        ui::info(&format!("{what} {}...", ui::bold(s.s("name"))));
        return wait(app, s, id);
    }
    ui::success(&format!("{what} {}.", s.s("name")));
    if !id.is_empty() {
        ui::out(id);
    }
    Ok(())
}

/* serve deploy */

/// Upload this folder, build it and deploy it
///
/// Upload a folder (this one by default) to the linked app, build it on the server and stream the build log until the
/// deployment ends.
///
/// Left out of the upload: what git ignores (every .gitignore from the repository root down, .git/info/exclude and your
/// global git ignore file), what .dockerignore names, and always .git, .serve, node_modules and .env files (keep the .env
/// files with --include-env). A .serveignore file in the folder replaces the git rules, so build output that git ignores can
/// be sent; a .dockerignore "!" never brings back what git ignores. Symlinks that point outside the folder are left out.
///
/// In a monorepo, deploy a subfolder (serve deploy apps/web), or pass --root to upload a wider folder when the service builds
/// from a base directory inside it.
///
/// In a git checkout, the commit, branch and message are shown on the deployment. With --git, the app's own git repository is
/// deployed instead of the folder.
///
/// Exit codes: 0 deployed, 1 error, 2 usage error, 3 the deployment failed or was cancelled.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve deploy\n  serve deploy ./web --message \"New header\"\n  serve deploy apps/web --root .\n  serve deploy --env staging --no-wait")]
pub struct Deploy {
    /// The folder (default: this one)
    #[arg(default_value = ".", hide_default_value = true)]
    path: PathBuf,
    /// Start the deployment and exit (prints its id)
    #[arg(long)]
    no_wait: bool,
    /// Deploy the app's git source instead of uploading the folder
    #[arg(long)]
    git: bool,
    /// Do not ask: upload even a large or unusual folder, and one-off deploys of git apps
    #[arg(long, short)]
    yes: bool,
    /// Upload this wider folder (the service builds from its base directory inside it)
    #[arg(long, value_name = "FOLDER")]
    root: Option<PathBuf>,
    #[command(flatten)]
    upload: Upload,
}

/// What goes along with the files.
#[derive(Args, Default)]
pub struct Upload {
    /// Message shown on the deployment (default: the commit subject)
    #[arg(long, short)]
    pub message: Option<String>,
    /// Build without the build cache
    #[arg(long)]
    pub no_cache: bool,
    /// Upload .env files too
    #[arg(long)]
    pub include_env: bool,
    /// The files are for a service that waits in a `serve compose up`.
    #[arg(skip)]
    pub stack_run: Option<String>,
}

/// A whole path without "." and "..".
fn whole(path: &Path) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for c in std::path::absolute(path)?.components() {
        if c == Component::ParentDir {
            out.pop();
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

impl Deploy {
    pub fn run(self, app: &App) -> Result {
        let dir = whole(&self.path)?;
        if !dir.is_dir() {
            return Err(usage(format!("{} is not a folder", self.path.display())));
        }
        let root = self.root.as_deref().map_or_else(|| Ok(dir.clone()), whole)?;
        if !dir.starts_with(&root) {
            return Err(usage(format!("--root {} must hold the folder {}", root.display(), self.path.display())));
        }
        dir.clone_into(&mut app.dir.borrow_mut());
        let api = app.api()?;
        let s = if app.service_asked().is_none() && app.link(&dir)?.is_none() { offer_link(app, &dir)? } else { app.target_in(&dir, Kind::Any)? };
        let kind = s["source"].s("type");
        let id = if self.git {
            if s.s("type") == "app" && kind == "upload" {
                bail!("{} has no git source; it is deployed from uploads. Run `serve deploy` without --git", s.s("name"));
            }
            let r = api.post(&format!("/services/{}/deploy", p(s.s("id"))), &json!({ "noCache": self.upload.no_cache }))?;
            ui::success(&format!("Started a deploy of {} from its {} source.", ui::bold(s.s("name")), kind_of(&s)));
            started_id(&r)
        } else {
            if let Some(why) = not_for_uploads(&s) {
                bail!(why);
            }
            if kind == "git" && !self.yes {
                confirm_one_off(app, &s, &dir)?;
            }
            if !self.yes {
                check_folder(&root)?;
            }
            if root != dir {
                check_base(&s, &pack::relative(&root, &dir));
            }
            upload(app, &s, &root, &self.upload)?
        };
        if id.is_empty() {
            ui::info("The deploy was accepted but did not start yet (a deploy freeze or an approval may hold it). See it in the dashboard:");
            ui::info(&format!("  {}/deployments", app.page_of(&s)?));
            return Ok(());
        }
        if self.no_wait {
            ui::out(&id);
            ui::line(&ui::dim(&format!("Follow it with: serve logs --build {id} -f")));
            return Ok(());
        }
        wait(app, &s, &id)
    }
}

/// Why a service has nothing to build from a folder.
pub fn not_for_uploads(s: &Value) -> Option<String> {
    let name = s.s("name");
    Some(match (s.s("type"), s["source"].s("type")) {
        ("database", _) => format!("{name} is a {} database: there is nothing to build from a folder. To restart it with its settings, run `serve redeploy`", kind_of(s)),
        ("compose", _) => format!("{name} is a Docker Compose stack, which cannot be deployed from a folder. To deploy it again, run `serve redeploy`"),
        ("app", "image") => format!("{name} runs a ready-made image, so there is nothing to build from a folder. To pull and run it again, run `serve redeploy`"),
        ("app", _) => return None,
        (other, _) => format!("{name} is a {other} and cannot be deployed from a folder. Try `serve redeploy`"),
    })
}

/// For a folder without a link: a new app, or one that is there.
fn offer_link(app: &App, dir: &Path) -> Result<Value> {
    if !ui::is_interactive() {
        return Err(usage("this folder is not linked to an app. Run `serve init` to create one or `serve link` to pick one, or pass --service"));
    }
    ui::info("This folder is not linked to an app yet.");
    let is_new = ui::select("What do you want to do?", vec![("Create a new app for this folder".into(), true), ("Link it to an app that already exists".into(), false)])?;
    let link = if is_new { link::create(app, dir, link::NewApp::default())? } else { link::pick_and_link(app, dir, Kind::App)? };
    app.api()?.service(&link.service_id)
}

/// An upload to an app from git lasts until the next push. The link remembers that the person knows.
fn confirm_one_off(app: &App, s: &Value, dir: &Path) -> Result {
    let link = app.link(dir)?.filter(|l| l.service_id == s.s("id"));
    if link.as_ref().is_some_and(|l| l.one_off_ok) {
        return Ok(());
    }
    ui::warn(&format!("{} deploys from git. This upload is a one-off: the next push (or git deploy) replaces it.", s.s("name")));
    if !ui::is_interactive() {
        return Ok(());
    }
    if !ui::confirm("Upload this folder anyway?", true)? {
        bail!("not deployed");
    }
    if let Some(l) = link {
        let _ = Link { one_off_ok: true, ..l }.save();
    }
    Ok(())
}

/// Stops before a home folder, the root of the machine, or a lot of files that do not look like a project.
fn check_folder(dir: &Path) -> Result {
    const MANY: usize = 5000;
    let why = if dir.parent().is_none() {
        "This is the root folder of the machine.".to_owned()
    } else if home().as_deref() == Some(dir) {
        "This is your home folder.".into()
    } else if !pack::is_project(dir) && count_files(dir, MANY + 1) > MANY {
        format!("This folder has more than {MANY} files and no project file (package.json, Dockerfile, go.mod, requirements.txt, index.html, ...).")
    } else {
        return Ok(());
    };
    ui::warn(&format!("{why} Is it the folder you want to deploy?"));
    if !ui::is_interactive() {
        return Err(usage(format!("refusing to upload {}. Pass --yes if it is the right folder", dir.display())));
    }
    if !ui::confirm("Upload it anyway?", false)? {
        bail!("not deployed. Run serve deploy in your project folder, or pass its path");
    }
    Ok(())
}

/// How many files there are, and no more than `most`.
fn count_files(dir: &Path, most: usize) -> usize {
    let (mut count, mut open) = (0, vec![dir.to_owned()]);
    while let Some(dir) = open.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                count += 1;
            } else if name != ".git" && name != "node_modules" {
                open.push(e.path());
            }
            if count >= most {
                return count;
            }
        }
    }
    count
}

/// The service builds from a folder in the upload: is it this one?
fn check_base(s: &Value, folder: &str) {
    let set = s["build"].s("rootDir");
    let base = set.strip_prefix("./").unwrap_or(set).trim_matches('/');
    if base != folder {
        let name = s.s("name");
        ui::warn(&format!(
            "{name} builds from {}, not {folder}. Set its base directory to {folder} in the service's build settings if it should build that folder.",
            or(base, "the root of the upload")
        ));
    }
}

/// Packs a folder and sends it. Gives the id of the new deployment.
pub fn upload(app: &App, s: &Value, dir: &Path, with: &Upload) -> Result<String> {
    let found = {
        let _wheel = ui::Spinner::new("Reading the folder...");
        pack::scan(dir, pack::Options { include_env: with.include_env, global_excludes: git::excludes_file(dir), any_case: git::ignores_case(dir) })?
    };
    if found.count == 0 {
        bail!("there are no files to upload in {} (are all of them ignored?)", dir.display());
    }
    ui::info(&format!("Deploying {} to {}", ui::bold(&link::folder_name(dir)), ui::bold(s.s("name"))));
    ui::info(&format!("  {} files, {}", found.count, ui::bytes(found.size)));
    if !found.rules.is_empty() {
        ui::line(&ui::dim(&format!("  Ignore rules from {}", found.rules.join(", "))));
    }
    if !found.bad_rules.is_empty() {
        ui::warn(&format!("Could not read {} ignore rule(s), so they do not apply: {}", found.bad_rules.len(), super::some_of(&found.bad_rules, 5)));
    }
    if !found.skipped_env.is_empty() {
        ui::line(&ui::dim(&format!("  Left out {} .env file(s); pass --include-env to upload them.", found.skipped_env.len())));
    }
    if !found.skipped_links.is_empty() {
        ui::warn(&format!("Left out {} symlink(s) that point outside the folder: {}", found.skipped_links.len(), super::some_of(&found.skipped_links, 5)));
    }
    if !found.unreadable.is_empty() {
        ui::warn(&format!("Left out {} item(s) that cannot be read: {}", found.unreadable.len(), super::some_of(&found.unreadable, 5)));
    }
    if found.size > 100_000_000 {
        ui::warn(&format!("This upload is large ({}). The biggest parts:", ui::bytes(found.size)));
        for (path, size) in found.largest(5) {
            ui::info(&format!("    {:<10} {path}", ui::bytes(size)));
        }
        ui::line(&ui::dim("  Add what the build does not need to .serveignore (same format as .gitignore)."));
    }
    let mut query: Vec<(&str, String)> = Vec::new();
    let mut message = with.message.clone().unwrap_or_default();
    if let Some(g) = git::read(dir).filter(|g| !g.commit.is_empty()) {
        let (on, says) =
            (if g.branch.is_empty() { String::new() } else { format!(" on {}", g.branch) }, if g.subject.is_empty() { String::new() } else { format!(": {}", g.subject) });
        ui::line(&format!("  Commit {}{on}{says}{}", git::short(&g.commit), if g.dirty { ui::yellow(" + local changes") } else { String::new() }));
        if git::is_sha(&g.commit) {
            query.push(("commit", g.commit));
        }
        if !g.branch.is_empty() {
            query.push(("branch", g.branch));
        }
        if g.dirty {
            query.push(("dirty", "1".into()));
        }
        if message.is_empty() {
            message = g.subject;
        }
    }
    if !message.is_empty() {
        query.push(("message", message));
    }
    if with.no_cache {
        query.push(("noCache", "1".into()));
    }
    query.extend(with.stack_run.clone().map(|r| ("stackRun", r)));

    let (api, stop) = (app.api()?, app.stop());
    let stopped = || anyhow!("upload stopped; nothing was deployed");
    let packed = {
        let _wheel = ui::Spinner::new("Compressing...");
        let stop = stop.clone();
        found.archive(&move || stop.is_set())
    };
    if stop.is_set() {
        return Err(stopped());
    }
    let (archive, size) = packed.map_err(|e| e.context("cannot pack the folder"))?;
    let path = format!("/services/{}/deploy/upload", p(s.s("id")));
    for attempt in 0.. {
        let bar = ui::Progress::new("  Uploading", i64::try_from(size)?);
        let file = Stoppable(bar.wrap(archive.reopen()?), stop.clone());
        let said = api.call(Method::POST, &path, Ask { query: &query, body: Some((Body::sized(file, size), "application/gzip", None)), ..Ask::default() });
        bar.end();
        let e = match said {
            Ok(r) => {
                ui::success(&format!("Uploaded {}.", ui::bytes(i64::try_from(size)?)));
                return Ok(started_id(&r));
            }
            Err(_) if stop.is_set() => return Err(stopped()),
            Err(e) => e,
        };
        let all_sent = bar.done() >= i64::try_from(size)?;
        if !can_send_again(&e, !all_sent) {
            if all_sent && can_send_again(&e, true) {
                bail!("the upload was sent, but no clear answer came back ({e}). It may have started a deployment: check `serve deployments` before you deploy again");
            }
            if is_status(&e, 404) && e.to_string().starts_with("No API route") {
                bail!("this dashboard does not accept uploads yet. Update Serve to a version with CLI deploys");
            }
            return Err(e);
        }
        if attempt == 2 {
            return Err(e);
        }
        let pause = Duration::from_secs(2 << attempt);
        ui::warn(&format!("The upload failed ({e}). Trying again in {}...", ui::duration(pause)));
        if stop.wait(pause) {
            return Err(stopped());
        }
    }
    unreachable!("the last try returns")
}

/// A 503 is of a proxy without a server behind it. Without an answer, or with another error of a gateway, the upload is sent
/// again only when the server cannot have had all of it: it may have started a deployment, and a second would be one too many.
fn can_send_again(e: &anyhow::Error, is_partial: bool) -> bool {
    match e.downcast_ref::<ApiError>() {
        Some(a) => a.status == 503 || (is_partial && matches!(a.status, 502 | 504)),
        None => is_partial && e.is::<NetworkError>(),
    }
}

/// A file that ends with an error on Ctrl+C.
struct Stoppable(ui::Counted<File>, Stop);

impl Read for Stoppable {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.is_set() { Err(io::Error::other("stopped")) } else { self.0.read(buf) }
    }
}

/* Those there are */

/// List the deployments of the service, newest first
#[derive(Args)]
pub struct Deployments {
    /// May be "ls"
    #[arg(hide = true, value_parser = ["ls"])]
    _ls: Option<String>,
    /// Print JSON
    #[arg(long)]
    json: bool,
    /// How many to show (at most 200)
    #[arg(long, short = 'n', default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=200))]
    limit: u32,
}

impl Deployments {
    pub fn run(self, app: &App) -> Result {
        let s = app.target(Kind::Any)?;
        let all = list(app.api()?, s.s("id"), self.limit)?;
        if self.json {
            return ui::json(&Value::Array(all));
        }
        if all.is_empty() {
            ui::info(&format!("{} has no deployments yet.", s.s("name")));
            return Ok(());
        }
        let current = s.s("currentDeploymentId");
        let row = |d: &Value| {
            let id = if d.s("id") == current { format!("{current} *") } else { d.s("id").to_owned() };
            vec![id, ui::status(d.s("status")), trigger(d.s("trigger")).into(), source(d), ui::ago(d.s("createdAt"))]
        };
        ui::table(&["ID", "STATUS", "TRIGGER", "SOURCE", "CREATED"], all.iter().map(row).collect());
        if !current.is_empty() {
            ui::line(&ui::dim("* is the deployment that runs now."));
        }
        Ok(())
    }
}

/// The deployment that was named, or one that `pick` finds among the newest of the service. And its service.
fn chosen(app: &App, named: Option<String>, pick: impl FnOnce(&Value, Vec<Value>) -> Result<String>) -> Result<(Value, String)> {
    let api = app.api()?;
    if let Some(id) = named {
        let d = one(api, &id)?;
        return Ok((api.service(d.s("serviceId"))?, d.s("id").to_owned()));
    }
    let s = app.target(Kind::Any)?;
    let id = pick(&s, list(api, s.s("id"), 50)?)?;
    Ok((s, id))
}

fn label(d: &Value) -> String {
    format!("{}  {}  {}", ui::ago(d.s("createdAt")), d.s("id"), source(d)).trim().to_owned()
}

/// Deploy the same source again (by default the one that runs now)
///
/// Build and deploy the source of a deployment again: the same commit, or the same upload. Without an id, the deployment that
/// runs now (or the newest one).
#[derive(Args)]
pub struct Redeploy {
    #[arg(value_name = "DEPLOYMENT")]
    id: Option<String>,
    /// Do not wait for the deployment to end
    #[arg(long)]
    no_wait: bool,
}

impl Redeploy {
    pub fn run(self, app: &App) -> Result {
        let (s, id) = chosen(app, self.id, |s, all| {
            let id = s.text("currentDeploymentId").or_else(|| all.first().map(|d| d.s("id")));
            id.map(str::to_owned).ok_or_else(|| anyhow!("{} has no deployments yet. Run `serve deploy`", s.s("name")))
        })?;
        let r = app.api()?.post(&format!("/deployments/{}/redeploy", p(&id)), &empty())?;
        started(app, &s, &started_id(&r), "Redeploying", self.no_wait)
    }
}

/// Run an earlier deployment's image again, without building
///
/// Roll back to an earlier successful deployment. Without an id, pick one from a list.
#[derive(Args)]
pub struct Rollback {
    #[arg(value_name = "DEPLOYMENT")]
    id: Option<String>,
    /// Do not wait for the rollback to end
    #[arg(long)]
    no_wait: bool,
}

impl Rollback {
    pub fn run(self, app: &App) -> Result {
        let (s, id) = chosen(app, self.id, |s, all| {
            let good: Vec<_> = all.iter().filter(|d| d.s("status") == "success" && d["id"] != s["currentDeploymentId"]).map(|d| (label(d), d.s("id").to_owned())).collect();
            if good.is_empty() {
                bail!("{} has no earlier successful deployment to roll back to", s.s("name"));
            }
            need_choice(ui::select("Roll back to", good), "pass the deployment id: serve rollback <id> (see `serve deployments`)")
        })?;
        let r = app.api()?.post(&format!("/deployments/{}/rollback", p(&id)), &empty())?;
        started(app, &s, &started_id(&r), "Rolling back", self.no_wait)
    }
}

/// `serve cancel` and `serve force-start`: of the newest deployment that is in one of these states.
pub fn act(app: &App, id: Option<String>, verb: &str, states: &[&str], done: &str) -> Result {
    let (_, id) = chosen(app, id, |s, all| {
        let found = all.iter().find(|d| states.contains(&d.s("status"))).map(|d| d.s("id").to_owned());
        found.ok_or_else(|| anyhow!("no deployment of {} is {}", s.s("name"), if states.len() > 1 { "running or queued" } else { "queued" }))
    })?;
    app.api()?.post(&format!("/deployments/{}/{verb}", p(&id)), &empty())?;
    ui::success(&format!("{done} the deployment {id}."));
    Ok(())
}

/* Approval */

/// The one that waits for approval: the only one, or a pick.
fn waiting(verb: &'static str) -> impl FnOnce(&Value, Vec<Value>) -> Result<String> {
    move |s, all| {
        let mut waiting: Vec<_> = all.iter().filter(|d| d.s("status") == "waiting").map(|d| (label(d), d.s("id").to_owned())).collect();
        match waiting.len() {
            0 => bail!("no deployment of {} waits for approval", s.s("name")),
            1 => Ok(waiting.remove(0).1),
            n => {
                let ids: Vec<_> = waiting.iter().map(|w| w.1.clone()).collect();
                let title = if verb == "approve" { "Approve" } else { "Reject" };
                need_choice(ui::select(title, waiting), &format!("{n} deployments of {} wait for approval. Pass the one to {verb}: {}", s.s("name"), ids.join(", ")))
            }
        }
    }
}

fn decide(app: &App, id: &str, verb: &str, body: &Value) -> Result<Value> {
    let said = app.api()?.post(&format!("/deployments/{}/{verb}", p(id)), body).map_err(|e| {
        if is_status(&e, 404) && e.to_string().contains("No API route") {
            anyhow!("this dashboard cannot {verb} deployments over the API yet. Update Serve, or {verb} it in the dashboard")
        } else {
            e
        }
    })?;
    let d = &said["deployment"];
    Ok(if d.s("id").is_empty() { json!({ "id": id, "status": if verb == "approve" { "queued" } else { "cancelled" } }) } else { d.clone() })
}

/// Approve a deployment that waits for approval
///
/// Approve a deployment that waits for approval: it is queued and builds as usual. Without an id, the one of the linked
/// service (or --service) that waits; with several, pick one.
///
/// A deploy freeze still holds it back: approve it once the freeze ends. You need the Approve deploys permission. --wait
/// follows the build log until the deployment ends.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve approve\n  serve approve 01J9ZK3Q2W --wait\n  serve approve -s api")]
pub struct Approve {
    #[arg(value_name = "DEPLOYMENT")]
    id: Option<String>,
    /// Follow the build until the deployment ends
    #[arg(long)]
    wait: bool,
    /// Print the deployment as JSON
    #[arg(long)]
    json: bool,
}

impl Approve {
    pub fn run(self, app: &App) -> Result {
        let (s, id) = chosen(app, self.id, waiting("approve"))?;
        let d = decide(app, &id, "approve", &empty())?;
        if self.json {
            return ui::json(&d);
        }
        if self.wait {
            ui::info(&format!("Approved the deployment {id} of {}.", ui::bold(s.s("name"))));
            return wait(app, &s, &id);
        }
        ui::success(&format!("Approved the deployment {id} of {}. It is {}.", s.s("name"), d.text("status").unwrap_or("queued")));
        ui::line(&ui::dim(&format!("Follow it with `serve logs --build {id} -f`.")));
        Ok(())
    }
}

/// Reject a deployment that waits for approval
///
/// Reject a deployment that waits for approval: it is cancelled and never builds. Without an id, the one of the linked
/// service (or --service) that waits; with several, pick one. --reason is saved with it, so others see why. You need the
/// Approve deploys permission.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve reject\n  serve reject 01J9ZK3Q2W --reason \"Wait for the migration on Monday\"")]
pub struct Reject {
    #[arg(value_name = "DEPLOYMENT")]
    id: Option<String>,
    /// Why it was rejected (shown with the deployment)
    #[arg(long)]
    reason: Option<String>,
    /// Print the deployment as JSON
    #[arg(long)]
    json: bool,
}

impl Reject {
    pub fn run(self, app: &App) -> Result {
        let reason = self.reason.as_deref().unwrap_or_default().trim();
        if reason.chars().count() > 500 {
            return Err(usage("keep --reason under 500 characters"));
        }
        let (s, id) = chosen(app, self.id, waiting("reject"))?;
        let d = decide(app, &id, "reject", &if reason.is_empty() { empty() } else { json!({ "reason": reason }) })?;
        if self.json {
            return ui::json(&d);
        }
        ui::success(&format!("Rejected the deployment {id} of {}.", s.s("name")));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_on_where_a_cut_log_was() {
        assert_eq!(after("", "all"), "all");
        assert_eq!(after("line 1\nline 2\n", "line 1\nline 2\nline 3\n"), "line 3\n");
        // The start of what was seen is gone from the server.
        assert_eq!(after("a very long first line\nand the second line\n", "and the second line\nnew\n"), "new\n");
        assert_eq!(after("something else entirely", "new\n"), "new\n");
        assert_eq!(after("ééé", "éx"), "éx");
    }

    #[test]
    fn says_where_the_code_is_from() {
        let d = json!({ "commitSha": "1a2b3c4d5e", "branch": "main", "commitMessage": "Fix the header\n\nLong text", "upload": { "dirty": true } });
        assert_eq!(source(&d), "1a2b3c4 main Fix the header + local changes");
        assert_eq!(source(&json!({ "commitMessage": "x".repeat(70) })), "x".repeat(57) + "...");
        assert_eq!(source(&json!({ "commitSha": null })), "");
    }

    #[test]
    fn finds_what_was_started() {
        for v in [json!({ "deploymentId": "d" }), json!({ "id": "d" }), json!({ "deployment": { "id": "d" } })] {
            assert_eq!(started_id(&v), "d");
        }
        assert_eq!(started_id(&json!({ "held": true })), "");
    }

    #[test]
    fn knows_what_is_not_built_from_a_folder() {
        assert!(not_for_uploads(&json!({ "type": "app", "source": { "type": "git" } })).is_none());
        for s in [json!({ "type": "database" }), json!({ "type": "compose" }), json!({ "type": "app", "source": { "type": "image" } }), json!({ "type": "worker" })] {
            assert!(not_for_uploads(&s).is_some());
        }
    }

    #[test]
    fn counts_no_more_than_it_has_to() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["a", "b", "node_modules/c", "d/e"] {
            let path = dir.path().join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        assert_eq!((count_files(dir.path(), 10), count_files(dir.path(), 2)), (3, 2));
    }
}
