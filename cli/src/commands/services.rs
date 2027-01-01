//! All services: the list, new ones, and the settings and the place of one.

use std::{collections::HashMap, path::Path};

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use super::{
    InProject, Output, confirm_name, deploy, is_list_only, names,
    projects::{delete_service, find_place, forget_links},
    read_text,
};
use crate::{
    api::{Json, is_status, p},
    app::{App, Kind, is_named, is_preview, kind_of, or},
    complete,
    config::{Link, home},
    errors::{Result, usage},
    ui,
};

/// List services (of the linked project, or --all)
#[derive(Args)]
pub struct Services {
    #[command(flatten)]
    project: InProject,
    /// Every project, not only the linked one
    #[arg(long, short)]
    all: bool,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<ServicesCommand>,
}

#[derive(Subcommand)]
enum ServicesCommand {
    /// List services (of the linked project, or --all)
    #[command(visible_alias = "list")]
    Ls {
        /// Every project, not only the linked one
        #[arg(long, short)]
        all: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Delete a service: its containers, domains and the DNS records Serve made
    ///
    /// Delete a service: the linked one, the one you name, or --service. Its containers, domains and the DNS records Serve made
    /// go. Its data volumes stay unless you pass --volumes. Asks for the service's name unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve services rm web\n  serve services rm web --volumes --yes")]
    Rm {
        #[arg(value_name = "SERVICE")]
        name: Option<String>,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
        /// Also delete the service's data volumes
        #[arg(long)]
        volumes: bool,
    },
    Create(Create),
    /// Rename a service
    ///
    /// Give a service a new name: the linked one, the one named first, or --service. Names use letters, numbers and hyphens.
    /// Variables of other services that refer to it by name (${{name.KEY}}) need the new name too.
    #[command(
        visible_alias = "mv",
        override_usage = "serve services rename [SERVICE] <NEW_NAME>",
        after_help = "Examples:\n  serve services rename api-v2\n  serve services rename web frontend"
    )]
    Rename {
        #[arg(num_args = 1..=2, required = true, value_name = "NAMES")]
        names: Vec<String>,
    },
    /// Copy a service, into its environment or another one
    ///
    /// Copy a service (the linked one, the one named, or --service): its settings, variables, scheduled tasks (turned off) and a
    /// generated domain. The copy goes into the same environment, or --env (a name of the same project, or project/environment),
    /// on the same server unless --server. Nothing is deployed. --copy-data also copies a database's data.
    #[command(
        visible_alias = "copy",
        after_help = "Examples:\n  serve services clone\n  serve services clone api --env staging\n  serve services clone postgres --env shop/qa --copy-data --name pg-qa"
    )]
    Clone {
        #[arg(value_name = "SERVICE")]
        name: Option<String>,
        /// The copy's name (default: a free name based on the service's)
        #[arg(long = "name", short = 'n', value_name = "NAME")]
        new_name: Option<String>,
        /// The server (name or id) for the copy (default: the service's)
        #[arg(long, value_name = "NAME", add = complete::for_servers())]
        server: Option<String>,
        /// Also copy a database's data
        #[arg(long)]
        copy_data: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Move a service to another server or environment
    ///
    /// Move a service (the linked one, the one named, or --service).
    ///
    /// --server: its containers on the old server are removed and it is deployed fresh on the new one. Data volumes stay on the
    /// old server, so a database starts empty there: that needs --force (back it up first and restore it after the move).
    ///
    /// --env: it moves to another environment (of this project, or project/environment), with its variables and domains.
    /// References to it are rewritten.
    #[command(after_help = "Examples:\n  serve services move --server worker-2\n  serve services move api --env staging\n  serve services move postgres --server db-box --force")]
    Move {
        #[arg(value_name = "SERVICE")]
        name: Option<String>,
        /// The server (name or id) to move it to
        #[arg(long, value_name = "NAME", add = complete::for_servers())]
        server: Option<String>,
        /// Move a database although it starts empty on the new server
        #[arg(long)]
        force: bool,
        /// With --server: do not wait for the deployment on the new server
        #[arg(long)]
        no_wait: bool,
    },
    Set(Set),
}

impl Services {
    pub fn run(self, app: &App) -> Result {
        app.set_project(&self.project.project);
        let command = match self.command {
            None => return list(app, self.all, self.out.json),
            Some(ServicesCommand::Ls { all, out }) => return list(app, all || self.all, out.json || self.out.json),
            Some(c) => c,
        };
        if !matches!(command, ServicesCommand::Create(_) | ServicesCommand::Clone { .. }) {
            is_list_only(self.out.json)?;
        }
        match command {
            ServicesCommand::Ls { .. } => Ok(()),
            ServicesCommand::Create(c) => c.run(app, self.out.json),
            ServicesCommand::Set(c) => c.run(app),
            ServicesCommand::Rename { names } => rename(app, names),
            ServicesCommand::Clone { name, new_name, server, copy_data, out } => {
                let to = app.take_environment();
                app.set_service(name)?;
                copy(app, to, new_name, server, copy_data, out.json || self.out.json)
            }
            ServicesCommand::Move { name, server, force, no_wait } => {
                let to = app.take_environment();
                app.set_service(name)?;
                move_to(app, to, server.filter(|s| !s.is_empty()), force, no_wait)
            }
            ServicesCommand::Rm { name, yes, volumes } => {
                app.set_service(name)?;
                let s = app.target(Kind::Any)?;
                confirm_name("a service", s.s("name"), yes)?;
                delete_service(app, s.s("id"), volumes)?;
                ui::success(&format!("Deleted {}{}.", ui::bold(s.s("name")), if volumes { " and its data" } else { "" }));
                forget_links(app, &[s.s("id")]);
                Ok(())
            }
        }
    }
}

/// A folder with the home folder as ~.
fn short_path(dir: &Path) -> String {
    match home().and_then(|h| dir.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => dir.display().to_string(),
    }
}

fn list(app: &App, everywhere: bool, json: bool) -> Result {
    let api = app.api()?;
    let (mut project, mut why) = (String::new(), None);
    if let Some(name) = app.project_asked() {
        app.find_project(&name)?.s("id").clone_into(&mut project);
    } else if !everywhere && let Some(l) = app.link(&app.dir.borrow())? {
        // Said above the list: a link of a folder above this one is easy to miss.
        why = Some(format!("Project {} (this folder is linked in {}). Use --all for every project.", l.project_name, short_path(&l.dir)));
        project = l.project_id;
    }
    let mut all: Vec<Value> = api.services(&project, "")?.into_iter().filter(|s| !is_preview(s)).collect();
    if json {
        return ui::json(&all.into());
    }
    if let Some(t) = why {
        ui::line(&ui::dim(&t));
    }
    if all.is_empty() {
        ui::info("No services.");
        return Ok(());
    }
    let mut environments: HashMap<String, String> = HashMap::new();
    let mut projects: Vec<&str> = all.iter().map(|s| s.s("projectId")).collect();
    projects.sort_unstable();
    projects.dedup();
    for id in projects {
        environments.extend(api.environments(id).unwrap_or_default().iter().map(|e| (e.s("id").to_owned(), e.s("name").to_owned())));
    }
    let place = |s: &Value| format!("{} / {}", s.s("project"), environments.get(s.s("environmentId")).map_or("", String::as_str));
    all.sort_by_cached_key(|s| (place(s), s.s("name").to_owned()));
    let rows = all.iter().map(|s| vec![s.s("name").into(), kind_of(s), ui::status(s.s("status")), place(s), s.s("id").into()]);
    ui::table(&["NAME", "TYPE", "STATUS", "PROJECT", "ID"], rows.collect());
    Ok(())
}

/* A new one */

/// Create an app from an image, a Git repository, a Dockerfile, or for serve deploy
///
/// Create an app in the linked project (or --project) and its environment: the linked one, --env, or else production. Pick where its code comes from:
///
///   --image nginx:latest          a Docker image the server pulls
///   --repo <url> [--branch main]  a Git repository the server builds (--git-connection for a private one: the name or id of a Git connection)
///   --dockerfile <file>           a Dockerfile (- reads it from stdin), built on every deploy
///   --upload                      an empty app you deploy a folder to with serve deploy
///
/// Nothing is deployed unless you pass --deploy. The name defaults to the image's or the repository's name.
#[derive(Args)]
#[command(
    visible_aliases = ["new", "add"],
    verbatim_doc_comment,
    group(clap::ArgGroup::new("from").required(true).args(["image", "repo", "dockerfile", "upload"])),
    after_help = "Examples:\n  serve services create --image nginx:latest --port 80 --deploy\n  serve services create --repo https://github.com/acme/api --branch main --name api\n  serve services create --dockerfile ./Dockerfile --name worker\n  serve services create --upload --name site --env staging"
)]
struct Create {
    /// The app's name (default: from the image or the repository)
    #[arg(long, short)]
    name: Option<String>,
    /// A Docker image, like nginx:latest
    #[arg(long)]
    image: Option<String>,
    /// A Git repository URL
    #[arg(long, value_name = "URL")]
    repo: Option<String>,
    /// The branch to deploy (with --repo; default main)
    #[arg(long)]
    branch: Option<String>,
    /// The Git connection (name or id) for a private repository
    #[arg(long, value_name = "NAME")]
    git_connection: Option<String>,
    /// A Dockerfile to build (- reads stdin)
    #[arg(long, value_name = "FILE")]
    dockerfile: Option<String>,
    /// An empty app for serve deploy
    #[arg(long, conflicts_with = "deploy")]
    upload: bool,
    /// The port the app listens on
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// The server (name or id) to run it on (default: the one Serve runs on)
    #[arg(long, value_name = "NAME", add = complete::for_servers())]
    server: Option<String>,
    /// The command the container runs (overrides the image's)
    #[arg(long, value_name = "COMMAND")]
    start_command: Option<String>,
    /// Deploy it right away
    #[arg(long)]
    deploy: bool,
    /// With --deploy: do not wait for the deployment to end
    #[arg(long)]
    no_wait: bool,
    #[command(flatten)]
    out: Output,
}

/// ghcr.io/acme/web:1.2 is web.
fn image_name(image: &str) -> &str {
    let last = image.trim().rsplit('/').next().unwrap_or_default();
    last.split(['@', ':']).next().unwrap_or_default()
}

/// https://github.com/acme/api.git and git@github.com:acme/api.git are api.
fn repo_name(repo: &str) -> &str {
    let repo = repo.trim().trim_end_matches('/');
    repo.strip_suffix(".git").unwrap_or(repo).rsplit(['/', ':']).next().unwrap_or_default()
}

/// Follows the deployment that came with a new service.
pub fn follow_first(app: &App, s: &Value, no_wait: bool) -> Result {
    match deploy::list(app.api()?, s.s("id"), 1).ok().and_then(|l| l.into_iter().next()) {
        Some(d) => deploy::started(app, s, d.s("id"), "Deploying", no_wait),
        None => {
            ui::info(&format!("Deploying {}. See it with `serve status --service {}`.", ui::bold(s.s("name")), s.s("id")));
            Ok(())
        }
    }
}

/// The id of what an answer says was made.
pub fn made(answer: &Value, what: &str) -> Result<String> {
    let id = answer.text("id").or_else(|| answer["service"].text("id")).or_else(|| answer.text("serviceId"));
    id.map(str::to_owned).ok_or_else(|| anyhow!("the new {what}'s id was not in the server's answer"))
}

/// Puts the server in a request for a new service. Without --server a script gets the usual one.
pub fn set_server(app: &App, body: &mut Value, server: Option<&str>) -> Result {
    if server.is_some() || ui::is_interactive() {
        let id = app.pick_server(server)?;
        if !id.is_empty() {
            body["serverId"] = id.into();
        }
    }
    Ok(())
}

impl Create {
    fn run(self, app: &App, json: bool) -> Result {
        if self.repo.is_none() && (self.branch.is_some() || self.git_connection.is_some()) {
            return Err(usage("--branch and --git-connection go with --repo"));
        }
        let (mut source, named) = if let Some(image) = &self.image {
            (json!({ "type": "image", "image": image }), image_name(image))
        } else if let Some(repo) = &self.repo {
            (json!({ "type": "git", "repository": repo, "branch": self.branch.as_deref().unwrap_or("main") }), repo_name(repo))
        } else if let Some(file) = &self.dockerfile {
            let content = read_text(file)?;
            if content.trim().is_empty() {
                bail!("the Dockerfile {file} is empty");
            }
            (json!({ "type": "dockerfile", "content": content }), "")
        } else {
            (json!({ "type": "upload" }), "")
        };
        let name = self.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(named);
        if name.is_empty() {
            return Err(usage("name the app with --name"));
        }
        let (project, link) = app.scope()?;
        let api = app.api()?;
        if let Some(c) = &self.git_connection {
            source["credentialId"] = git_connection(app, c)?.into();
        }
        let env = app.default_environment(project.s("id"), link.as_ref())?;
        let mut body = json!({ "type": "app", "projectId": project.s("id"), "environmentId": env.s("id"), "name": name, "source": source, "deploy": self.deploy });
        set_server(app, &mut body, self.server.as_deref())?;
        if let Some(n) = self.port {
            body["port"] = n.into();
        }
        let id = made(&api.post("/services", &body)?, "app")?;
        // The form for a new app has no field for it.
        if let Some(c) = self.start_command.filter(|c| !c.is_empty())
            && let Err(e) = api.patch(&format!("/services/{}", p(&id)), &json!({ "runtime": { "command": c } }))
        {
            ui::warn(&format!("The app was created, but its start command was not saved: {e}"));
        }
        let s = api.service(&id)?;
        if self.out.json || json {
            return ui::json(&s);
        }
        ui::success(&format!("Created the {} {} in {} / {}.", kind_of(&s), ui::bold(s.s("name")), project.s("name"), env.s("name")));
        if self.deploy {
            return follow_first(app, &s, self.no_wait);
        }
        ui::line(&ui::dim(&if self.upload {
            format!("Deploy a folder to it: `serve link --service {id}`, then `serve deploy`.")
        } else {
            format!("Nothing is deployed yet. Deploy it with `serve deploy --git --service {id}`.")
        }));
        Ok(())
    }
}

fn git_connection(app: &App, name: &str) -> Result<String> {
    let all = app.api()?.list("/git/credentials", "credentials")?;
    match all.iter().find(|g| g.s("id") == name || is_named(g, name)) {
        Some(g) => Ok(g.s("id").to_owned()),
        None if all.is_empty() => bail!("there is no Git connection \"{name}\": this organization has none. Add one in the dashboard under Integrations"),
        None => bail!("there is no Git connection \"{name}\". There are: {}", names(&all)),
    }
}

/* Another name, or another place */

/// Keeps the link of this folder right.
fn relink(app: &App, s: &Value, project_name: Option<&str>, env_name: Option<&str>) {
    let Some(mut l) = Link::find(&app.dir.borrow()).filter(|l| l.service_id == s.s("id")) else { return };
    s.s("name").clone_into(&mut l.service_name);
    for (to, new) in
        [(&mut l.project_id, s.text("projectId")), (&mut l.project_name, project_name), (&mut l.environment_id, s.text("environmentId")), (&mut l.environment_name, env_name)]
    {
        if let Some(new) = new {
            new.clone_into(to);
        }
    }
    if let Err(e) = l.save() {
        ui::warn(&format!("Could not update this folder's link: {e}"));
    }
}

fn rename(app: &App, mut names: Vec<String>) -> Result {
    let name = names.pop().unwrap_or_default();
    let name = name.trim();
    app.set_service(names.pop())?;
    if name.is_empty() {
        return Err(usage("the new name is empty"));
    }
    let mut s = app.target(Kind::Any)?;
    if s.s("name") == name {
        ui::info(&format!("The service is already called {name}."));
        return Ok(());
    }
    let r = app.api()?.patch(&format!("/services/{}", p(s.s("id"))), &json!({ "name": name }))?;
    let new = or(r["service"].s("name"), name);
    ui::success(&format!("Renamed {} to {}.", s.s("name"), ui::bold(new)));
    s["name"] = new.into();
    relink(app, &s, None, None);
    Ok(())
}

fn copy(app: &App, to: Option<String>, name: Option<String>, server: Option<String>, copy_data: bool, json: bool) -> Result {
    let s = app.target(Kind::Any)?;
    let (env, env_name, project_name) = match to {
        Some(name) => {
            let (env, other) = find_place(app, s.s("projectId"), &name)?;
            (env.s("id").to_owned(), env.s("name").to_owned(), other)
        }
        None => (s.s("environmentId").to_owned(), app.environment_name(&s), None),
    };
    let server = match server {
        Some(name) => app.pick_server(Some(&name))?,
        None => s.s("serverId").to_owned(),
    };
    let mut body = json!({ "environmentId": env, "serverId": server });
    if let Some(n) = name.filter(|n| !n.is_empty()) {
        body["name"] = n.into();
    }
    if copy_data {
        body["copyData"] = true.into();
    }
    let r = app.api()?.post(&format!("/services/{}/clone", p(s.s("id"))), &body)?;
    if json {
        return ui::json(&r);
    }
    ui::success(&format!("Cloned {} as {} in {} / {env_name}.", s.s("name"), ui::bold(r.s("name")), project_name.as_deref().unwrap_or(s.s("project"))));
    r.texts("notes").iter().for_each(|n| ui::info(&format!("  {n}")));
    if r.yes("copyingData") {
        ui::info("Its data is being copied now.");
    }
    ui::line(&ui::dim("Nothing is deployed yet."));
    Ok(())
}

fn move_to(app: &App, env: Option<String>, server: Option<String>, force: bool, no_wait: bool) -> Result {
    if env.is_some() == server.is_some() {
        return Err(usage("pass --server or --env (one of them)"));
    }
    let mut s = app.target(Kind::Any)?;
    let api = app.api()?;
    if let Some(server) = server {
        let id = app.pick_server(Some(&server))?;
        if id == s.s("serverId") {
            ui::info(&format!("{} already runs on that server.", s.s("name")));
            return Ok(());
        }
        let r = api
            .post(&format!("/services/{}/move", p(s.s("id"))), &json!({ "serverId": id, "force": force }))
            .map_err(|e| if s.s("type") == "database" && !force && is_status(&e, 400) { anyhow!("{e} Pass --force to move it anyway") } else { e })?;
        return deploy::started(app, &s, &deploy::started_id(&r), "Moving", no_wait);
    }
    let (env, project_name) = find_place(app, s.s("projectId"), &env.unwrap_or_default())?;
    if env["id"] == s["environmentId"] {
        ui::info(&format!("{} is already in {}.", s.s("name"), env.s("name")));
        return Ok(());
    }
    let r = api.post("/services/move", &json!({ "serviceIds": [s["id"]], "environmentId": env["id"] }))?;
    r.texts("warnings").iter().for_each(|w| ui::warn(w));
    ui::success(&format!("Moved {} to {}.", ui::bold(s.s("name")), or(r.s("environmentName"), env.s("name"))));
    s["environmentId"] = env["id"].clone();
    if let Some(id) = r.text("projectId") {
        s["projectId"] = id.into();
    }
    relink(app, &s, project_name.as_deref(), Some(env.s("name")));
    Ok(())
}

/* Settings */

/// Change common settings: port, start command, health check path, replicas
///
/// Change settings of a service (the linked one, the one named, or --service). Only the flags you pass change. An empty value
/// (--start-command "", --healthcheck-path "") or --port 0 clears the setting. The changes apply on the next deploy (serve
/// redeploy). Other settings are in the dashboard.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve services set --port 8080\n  serve services set api --replicas 3 --healthcheck-path /health\n  serve services set --start-command \"node server.js\"\n  serve services set --auto-deploy=false"
)]
struct Set {
    #[arg(value_name = "SERVICE")]
    name: Option<String>,
    /// The port the app listens on (0 clears it)
    #[arg(long)]
    port: Option<u16>,
    /// How many copies run
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    replicas: Option<u32>,
    /// The command the container runs (overrides the image's)
    #[arg(long, value_name = "COMMAND")]
    start_command: Option<String>,
    /// The path checked before traffic moves to a new deployment, like /health
    #[arg(long, value_name = "PATH")]
    healthcheck_path: Option<String>,
    /// Deploy on every push (git apps)
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    auto_deploy: Option<bool>,
}

fn or_null(text: &str) -> Value {
    if text.trim().is_empty() { Value::Null } else { text.trim().into() }
}

impl Set {
    fn run(self, app: &App) -> Result {
        let (mut runtime, mut body, mut done) = (Map::new(), json!({}), Vec::new());
        if let Some(n) = self.port {
            runtime.insert("port".into(), if n == 0 { Value::Null } else { n.into() });
            done.push(if n == 0 { "port: none".into() } else { format!("port {n}") });
        }
        if let Some(n) = self.replicas {
            runtime.insert("replicas".into(), n.into());
            done.push(format!("{n} replica(s)"));
        }
        if let Some(c) = &self.start_command {
            runtime.insert("command".into(), or_null(c));
            done.push(format!("start command {}", or(c.trim(), "(the image's)")));
        }
        if let Some(path) = &self.healthcheck_path {
            runtime.insert("healthcheckPath".into(), or_null(path));
            done.push(format!("health check path {}", or(path.trim(), "(none)")));
        }
        if let Some(on) = self.auto_deploy {
            body["autoDeploy"] = on.into();
            done.push(format!("deploy on push {}", if on { "on" } else { "off" }));
        }
        if done.is_empty() {
            return Err(usage("pass a setting to change, like --port 8080 (see --help)"));
        }
        app.set_service(self.name)?;
        let s = app.target(Kind::Any)?;
        let needs_deploy = !runtime.is_empty();
        if needs_deploy {
            if s.s("type") == "compose" {
                bail!("{} is a compose stack: its ports, commands and replicas are in its compose file", s.s("name"));
            }
            body["runtime"] = runtime.into();
        }
        app.api()?.patch(&format!("/services/{}", p(s.s("id"))), &body)?;
        ui::success(&format!("Saved {}: {}.", ui::bold(s.s("name")), done.join(", ")));
        if needs_deploy {
            ui::line(&ui::dim("The changes apply on the next deploy: `serve redeploy`."));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_an_app_after_its_source() {
        assert_eq!(["nginx", "ghcr.io/acme/web:1.2", "localhost:5000/api@sha256:ab"].map(image_name), ["nginx", "web", "api"]);
        assert_eq!(["https://github.com/acme/api.git", "git@github.com:acme/api.git", "git@host:one", "https://h/a/b/"].map(repo_name), ["api", "api", "one", "b"]);
    }
}
