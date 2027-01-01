//! Which service a folder is for, and a new app for one.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail};
use clap::Args;
use serde_json::{Map, Value, json};

use crate::{
    api::Json,
    app::{App, Kind, or},
    complete,
    config::Link,
    errors::{Result, need_choice, usage},
    ui,
};

/// Link this folder to a service
///
/// Link a project folder to a service, so deploy, logs, env and the other commands know which one to use. Pick the project,
/// environment and service, or pass --project, --env and --service. The link is saved in .serve/project.json.
#[derive(Args)]
pub struct LinkFolder {
    /// The folder (default: this one)
    #[arg(default_value = ".", hide_default_value = true)]
    path: PathBuf,
    /// Project name or id
    #[arg(long, short)]
    project: Option<String>,
}

impl LinkFolder {
    pub fn run(self, app: &App) -> Result {
        app.set_project(&self.project);
        pick_and_link(app, &self.path, Kind::Any).map(drop)
    }
}

/// Picks a service, by flags or by asking, and links a folder to it.
pub fn pick_and_link(app: &App, dir: &Path, kind: Kind) -> Result<Link> {
    let s = match app.service_asked() {
        Some(name) => {
            let (mut project, mut env) = (String::new(), String::new());
            if let Some(p) = app.project_asked() {
                app.find_project(&p)?.s("id").clone_into(&mut project);
                if let Some(e) = app.environment_asked() {
                    app.find_environment(&project, &e)?.s("id").clone_into(&mut env);
                }
            }
            app.find_service(&name, &project, &env)?
        }
        None => {
            let project = app.pick_project()?;
            let env = app.pick_environment(project.s("id"))?;
            app.pick_service(project.s("id"), env.s("id"), kind)?
        }
    };
    link(app, dir, &s)
}

fn link(app: &App, dir: &Path, s: &Value) -> Result<Link> {
    let login = app.login()?;
    let (mut org_id, mut org_name) = (login.org_id.clone(), login.org_name.clone());
    if org_id.is_empty()
        && let Ok(me) = app.api()?.me()
    {
        (org_id, org_name) = (me["organization"].s("id").into(), me["organization"].s("name").into());
    }
    let link = Link {
        url: login.url.clone(),
        project_id: s.s("projectId").into(),
        project_name: s.s("project").into(),
        environment_id: s.s("environmentId").into(),
        environment_name: app.environment_name(s),
        service_id: s.s("id").into(),
        service_name: s.s("name").into(),
        org_id,
        org_name,
        one_off_ok: false,
        dir: std::path::absolute(dir)?,
    };
    let told_git = link.save()?;
    let what = format!("{} / {} / {}", link.project_name, link.environment_name, link.service_name);
    ui::success(&format!("Linked {} to {}.", ui::bold(&folder_name(&link.dir)), ui::bold(&what)));
    if told_git {
        ui::line(&ui::dim("Added .serve/ to .gitignore."));
    }
    Ok(link)
}

pub fn folder_name(dir: &Path) -> String {
    let whole = dir.canonicalize().unwrap_or_else(|_| dir.to_owned());
    whole.file_name().map_or_else(|| whole.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Remove the link of this folder
#[derive(Args)]
pub struct Unlink {
    /// The folder (default: this one)
    #[arg(default_value = ".", hide_default_value = true)]
    path: PathBuf,
}

impl Unlink {
    pub fn run(self) -> Result {
        let link = Link::find(&self.path).ok_or_else(|| anyhow!("this folder is not linked"))?;
        link.remove()?;
        ui::success(&format!("Removed the link to {}.", or(&link.service_name, &link.service_id)));
        Ok(())
    }
}

/// How an app is built.
#[derive(Args, Default)]
pub struct Build {
    /// Folder with the site's files (static builder)
    #[arg(long, value_name = "FOLDER")]
    publish_dir: Option<String>,
    /// Command that builds the app
    #[arg(long, value_name = "COMMAND")]
    build_command: Option<String>,
    /// Command that starts the app
    #[arg(long, value_name = "COMMAND")]
    start_command: Option<String>,
}

/// The ways Serve makes an image of a folder.
const BUILDERS: [(&str, &str); 6] = [
    ("auto", "Auto: Serve picks (a Dockerfile if there is one, else it detects the language)"),
    ("dockerfile", "Dockerfile"),
    ("nixpacks", "Nixpacks"),
    ("railpack", "Railpack"),
    ("buildpacks", "Cloud Native Buildpacks"),
    ("static", "Static site (served by nginx)"),
];

/// A guess by what is in the folder, and why.
fn guess(dir: &Path) -> (&'static str, String) {
    const APPS: [&str; 11] =
        ["package.json", "go.mod", "requirements.txt", "pyproject.toml", "Gemfile", "composer.json", "Cargo.toml", "pom.xml", "build.gradle", "mix.exs", "deno.json"];
    let has = |f: &&&str| dir.join(f).exists();
    if has(&&"Dockerfile") {
        ("dockerfile", "found a Dockerfile".into())
    } else if let Some(f) = APPS.iter().find(has) {
        ("auto", format!("found {f}"))
    } else if has(&&"index.html") {
        ("static", "found index.html and no app files".into())
    } else {
        ("auto", String::new())
    }
}

impl Build {
    fn is_empty(&self) -> bool {
        self.publish_dir.is_none() && self.build_command.is_none() && self.start_command.is_none()
    }

    /// Settles on a builder: the one that is given, or a pick that starts at the guess.
    fn pick(&mut self, dir: &Path, builder: Option<String>) -> Result<String> {
        let builder = match builder.filter(|b| !b.is_empty()) {
            Some(b) if BUILDERS.iter().any(|(id, _)| *id == b) => b,
            Some(_) => return Err(usage(format!("--builder must be one of: {}", BUILDERS.map(|b| b.0).join(", ")))),
            None => {
                let (first, why) = guess(dir);
                if ui::is_interactive() {
                    let mut all: Vec<(String, &str)> = BUILDERS.iter().map(|(id, label)| ((*label).to_owned(), *id)).collect();
                    all.sort_by_key(|(_, id)| *id != first);
                    if !why.is_empty() {
                        all[0].0 += &format!("  ({why})");
                    }
                    need_choice(ui::select("Builder", all), "pass --builder")?.to_owned()
                } else {
                    first.to_owned()
                }
            }
        };
        if builder == "dockerfile" && !dir.join("Dockerfile").exists() {
            ui::warn(&format!("There is no Dockerfile in {}. Add one before you deploy, or pick another builder.", dir.display()));
        }
        if builder == "static" && self.publish_dir.is_none() {
            let found = ["dist", "build", "public", "out"].into_iter().find(|d| dir.join(d).join("index.html").exists()).unwrap_or(".");
            let typed = if ui::is_interactive() { ui::input("Folder with the site's files", found, found)? } else { String::new() };
            self.publish_dir = Some(or(&typed, found).to_owned());
        }
        Ok(builder)
    }

    /// What the API takes: what is not given stays as it is.
    fn body(&self, builder: &str) -> Value {
        let all = [
            ("builder", Some(builder)),
            ("publishDir", self.publish_dir.as_deref()),
            ("buildCommand", self.build_command.as_deref()),
            ("startCommand", self.start_command.as_deref()),
        ];
        Value::Object(all.into_iter().filter_map(|(k, v)| Some((k.to_owned(), json!(v.filter(|v| !v.is_empty())?)))).collect::<Map<_, _>>())
    }
}

/// Create an app for this folder and link it
///
/// Create a new app that is deployed from this folder with serve deploy (no git repository needed), then link the folder to
/// it. The name defaults to the folder's name.
#[derive(Args)]
pub struct Init {
    /// The folder (default: this one)
    #[arg(default_value = ".", hide_default_value = true)]
    path: PathBuf,
    /// Project name or id
    #[arg(long, short)]
    project: Option<String>,
    #[command(flatten)]
    new: NewApp,
}

#[derive(Args, Default)]
pub struct NewApp {
    /// Create a new project with this name
    #[arg(long, value_name = "NAME")]
    new_project: Option<String>,
    /// App name (default: the folder name)
    #[arg(long, short)]
    name: Option<String>,
    /// Server name or id
    #[arg(long, add = complete::for_servers())]
    server: Option<String>,
    /// Port the app listens on (optional)
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// How to build it: auto, dockerfile, nixpacks, railpack, buildpacks, static (default: a pick, or the guess from the folder)
    #[arg(long)]
    builder: Option<String>,
    #[command(flatten)]
    build: Build,
}

impl Init {
    pub fn run(self, app: &App) -> Result {
        app.set_project(&self.project);
        create(app, &self.path, self.new).map(drop)
    }
}

/// A service's name from that of a folder.
fn name_for(dir: &Path) -> String {
    let name: String = folder_name(dir).to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let parts: Vec<&str> = name.split('-').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() { "app".into() } else { parts.join("-") }
}

/// The id in an answer: its own, or that of the thing it made.
pub fn id_of(v: &Value) -> Result<String> {
    let id = [v, &v["project"], &v["service"]].into_iter().find_map(|o| o.text("id"));
    id.map(str::to_owned).ok_or_else(|| anyhow!("the new id was not in the server's answer"))
}

/// Makes an app for uploads and links a folder to it.
pub fn create(app: &App, dir: &Path, mut new: NewApp) -> Result<Link> {
    let api = app.api()?;
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    let is_named = new.name.is_some();
    let name = match new.name.take().filter(|n| !n.is_empty()) {
        Some(n) => n,
        None => {
            let usual = name_for(dir);
            let typed = if ui::is_interactive() { ui::input("App name", &usual, &usual)? } else { String::new() };
            or(&typed, &usual).to_owned()
        }
    };
    let new_project = |name: &str| Ok::<_, anyhow::Error>((id_of(&api.post("/projects", &json!({ "name": name }))?)?, name.to_owned()));
    let named = |p: &Value| (p.s("id").to_owned(), p.s("name").to_owned());
    let (project, project_name) = if let Some(n) = &new.new_project {
        new_project(n)?
    } else if let Some(p) = app.project_asked() {
        named(&app.find_project(&p)?)
    } else {
        let mut all = vec![("+ New project".to_owned(), None)];
        all.extend(api.list("/projects", "projects")?.iter().map(|p| (p.s("name").to_owned(), Some(named(p)))));
        match need_choice(ui::select("Project", all), "pass --project or --new-project")? {
            Some(p) => p,
            None => {
                let typed = ui::input("Project name", &name, &name)?;
                let made = new_project(or(&typed, &name))?;
                ui::success(&format!("Created the project {}.", ui::bold(&made.1)));
                made
            }
        }
    };
    let env = app.pick_environment(&project)?;
    let server = app.pick_server(new.server.as_deref())?;
    let port = match new.port {
        None if ui::is_interactive() && !is_named => {
            let typed = ui::input("Port the app listens on (leave empty to detect it)", "3000", "")?;
            if typed.is_empty() { None } else { Some(typed.parse().ok().filter(|p| *p > 0).ok_or_else(|| anyhow!("\"{typed}\" is not a port number"))?) }
        }
        given => given,
    };
    let builder = new.build.pick(dir, new.builder.take())?;
    let mut body = json!({ "type": "app", "projectId": project, "environmentId": env["id"], "name": name, "source": { "type": "upload" }, "build": new.build.body(&builder) });
    if !server.is_empty() {
        body["serverId"] = server.into();
    }
    if let Some(p) = port {
        body["port"] = p.into();
    }
    let mut s = api.service(&id_of(&api.post("/services", &body)?)?)?;
    if s.s("project").is_empty() {
        s["project"] = project_name.clone().into();
    }
    ui::success(&format!("Created the app {} in {project_name} / {}.", ui::bold(s.s("name")), env.s("name")));
    link(app, dir, &s)
}

/// Show or change how the app is built
///
/// Show how the linked app is built, or change it. Builders: auto, dockerfile, nixpacks, railpack, buildpacks, static. With
/// no name on a terminal, pick one from a list. The change applies from the next deploy.
#[derive(Args)]
pub struct Builder {
    /// The builder
    name: Option<String>,
    #[command(flatten)]
    build: Build,
}

impl Builder {
    pub fn run(mut self, app: &App) -> Result {
        let s = app.target(Kind::App)?;
        let current = s["build"].text("builder").unwrap_or("auto");
        let is_change = self.name.is_some() || !self.build.is_empty();
        if !is_change {
            let b = &s["build"];
            let file = if current == "dockerfile" { b.s("dockerfile") } else { "" };
            let all =
                [("Builder", current), ("Dockerfile", file), ("Build command", b.s("buildCommand")), ("Start command", b.s("startCommand")), ("Publish folder", b.s("publishDir"))];
            ui::pairs(all.map(|(k, v)| (k, v.to_owned())));
            if !ui::is_interactive() {
                return Ok(());
            }
            ui::info("");
        }
        // With only other settings the builder stays.
        let builder = if self.name.is_some() || !is_change { self.build.pick(Path::new("."), self.name.take())? } else { String::new() };
        app.api()?.patch(&format!("/services/{}", s.s("id")), &json!({ "build": self.build.body(&builder) }))?;
        ui::success(&format!("{} now builds with {}. It applies from the next deploy.", ui::bold(s.s("name")), ui::bold(or(&builder, current))));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_an_app_after_its_folder() {
        assert_eq!(["/a/My Shop_2", "/a/--x--", "/a/日本", "/"].map(|d| name_for(Path::new(d))), ["my-shop-2", "x", "app", "app"]);
    }

    #[test]
    fn guesses_how_to_build() {
        let dir = tempfile::tempdir().unwrap();
        let add = |f: &str| std::fs::write(dir.path().join(f), "").unwrap();
        assert_eq!(guess(dir.path()).0, "auto");
        add("index.html");
        assert_eq!(guess(dir.path()).0, "static");
        add("go.mod");
        assert_eq!(guess(dir.path()), ("auto", "found go.mod".into()));
        add("Dockerfile");
        assert_eq!(guess(dir.path()).0, "dockerfile");
    }

    #[test]
    fn finds_the_id_of_what_was_made() {
        assert_eq!(id_of(&json!({ "service": { "id": "s" } })).unwrap(), "s");
        assert!(id_of(&json!({ "ok": true })).is_err());
    }
}
