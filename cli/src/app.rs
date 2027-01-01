//! What the commands of one run share: the login, and the service, environment or project they work on.

use std::{
    cell::{Cell, OnceCell, RefCell},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail};
use clap::Args;
use clap_complete::ArgValueCompleter;
use serde_json::Value;

use crate::{
    api::{Client, Json, is_status, p},
    complete,
    config::{Config, Context, Link, NoLogin, var},
    errors::{Result, need_choice, usage},
    ui,
};

/// Flags that every command takes.
#[derive(Debug, Clone, Default, Args)]
pub struct Flags {
    /// Use the login (context) of this name
    #[arg(long, global = true, value_name = "NAME", help_heading = "Global options", add = ArgValueCompleter::new(complete::contexts))]
    pub context: Option<String>,
    /// The service (name or id) to use instead of the linked one
    #[arg(long, short, global = true, value_name = "NAME", help_heading = "Global options", add = ArgValueCompleter::new(complete::services))]
    pub service: Option<String>,
    /// The environment (name or id) to use instead of the linked one
    #[arg(long = "env", short = 'e', global = true, value_name = "NAME", help_heading = "Global options")]
    pub environment: Option<String>,
    /// Print without colors
    #[arg(long, global = true, help_heading = "Global options")]
    pub no_color: bool,
    /// Skip HTTPS certificate checks (a self-signed dashboard; also SERVE_INSECURE=1)
    #[arg(long, global = true, help_heading = "Global options")]
    pub insecure: bool,
}

/// Which services a command can work on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Any,
    App,
    Database,
}

impl Kind {
    fn takes(self, s: &Value) -> bool {
        match self {
            Self::Any => true,
            Self::App => s.s("type") == "app",
            Self::Database => s.s("type") == "database",
        }
    }
}

/// What a service is, for messages: "postgres", "upload app", "compose".
pub fn kind_of(s: &Value) -> String {
    match s.s("type") {
        "database" => s["database"].text("engine").unwrap_or("database").to_owned(),
        "app" => s["source"].text("type").map_or_else(|| "app".into(), |t| format!("{t} app")),
        other => other.to_owned(),
    }
}

pub fn is_preview(s: &Value) -> bool {
    s["parentServiceId"].is_string()
}

/// The first that is not empty.
pub fn or<'a>(name: &'a str, id: &'a str) -> &'a str {
    if name.is_empty() { id } else { name }
}

pub struct App {
    pub flags: Flags,
    /// --service and --env, unless the command names them in another way.
    service: RefCell<Option<String>>,
    environment: RefCell<Option<String>>,
    insecure: Cell<bool>,
    /// --project, of the commands that have it.
    pub project: RefCell<Option<String>>,
    /// The folder whose link counts.
    pub dir: RefCell<PathBuf>,
    config: OnceCell<RefCell<Config>>,
    session: OnceCell<(Client, Context)>,
    warned: Cell<bool>,
    stop: OnceCell<Stop>,
}

impl App {
    pub fn new(flags: Flags) -> Self {
        Self {
            service: RefCell::new(flags.service.clone().filter(|s| !s.is_empty())),
            environment: RefCell::new(flags.environment.clone().filter(|s| !s.is_empty())),
            insecure: Cell::new(flags.insecure),
            flags,
            project: RefCell::default(),
            dir: RefCell::new(".".into()),
            config: OnceCell::new(),
            session: OnceCell::new(),
            warned: Cell::new(false),
            stop: OnceCell::new(),
        }
    }

    /// From here on, Ctrl+C only sets this.
    pub fn stop(&self) -> &Stop {
        self.stop.get_or_init(Stop::new)
    }

    pub fn set_project(&self, name: &Option<String>) {
        *self.project.borrow_mut() = name.clone().filter(|p| !p.is_empty());
    }

    /// The service that a command takes as its argument, in place of --service.
    pub fn set_service(&self, name: Option<String>) -> Result {
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            if let Some(other) = self.service_asked().filter(|s| *s != name) {
                return Err(usage(format!("name the service once: \"{name}\" or --service \"{other}\"")));
            }
            *self.service.borrow_mut() = Some(name);
        }
        Ok(())
    }

    pub fn service_asked(&self) -> Option<String> {
        self.service.borrow().clone()
    }

    pub fn environment_asked(&self) -> Option<String> {
        self.environment.borrow().clone()
    }

    /// For a command whose --insecure is about another server than the dashboard.
    pub fn take_insecure(&self) -> bool {
        self.insecure.take()
    }

    /// For a command whose --env is where something goes, and not where the service is.
    pub fn take_environment(&self) -> Option<String> {
        self.environment.take()
    }

    pub fn set_environment(&self, name: &str) {
        *self.environment.borrow_mut() = Some(name.to_owned());
    }

    pub fn project_asked(&self) -> Option<String> {
        self.project.borrow().clone()
    }

    pub fn config(&self) -> Result<&RefCell<Config>> {
        if self.config.get().is_none() {
            let _ = self.config.set(RefCell::new(Config::load()?));
        }
        Ok(self.config.get().expect("it was just set"))
    }

    pub fn is_insecure(&self) -> bool {
        self.insecure.get() || var("SERVE_INSECURE").is_some_and(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
    }

    /// A client for a login that is not the one in use.
    pub fn client_for(&self, url: &str, token: &str, insecure: bool) -> Result<Client> {
        if insecure && !self.warned.replace(true) {
            ui::warn("HTTPS certificate checks are off. Use this only with a dashboard you trust.");
        }
        Client::new(url, token, insecure)
    }

    fn session(&self) -> Result<&(Client, Context)> {
        if self.session.get().is_none() {
            let login = self.find_login()?;
            let mut client = self.client_for(&login.url, &login.token, login.insecure || self.is_insecure())?;
            if login.from_host {
                client.down = Some(format!("Serve on this machine is not answering at {}. Is it running?", login.url));
                ui::line(&ui::dim(&format!("Using this server's Serve (signed in as {})", or(&login.user_email, &login.user_name))));
            }
            let _ = self.session.set((client, login));
        }
        Ok(self.session.get().expect("it was just set"))
    }

    /// The link of the folder helps to pick: a login for the linked dashboard is used, and without one it is offered.
    fn find_login(&self) -> Result<Context> {
        let link = Link::find(&self.dir.borrow()).map(|l| l.url).filter(|u| !u.is_empty());
        let found = self.config()?.borrow().resolve(self.flags.context.as_deref(), link.as_deref());
        match (found, link) {
            (Err(e), Some(url)) if e.is::<NoLogin>() => self.offer_login(&url),
            (Ok(login), Some(url)) if !login.is_for(&url) && !login.explicit => self.offer_login(&url),
            (found, _) => found,
        }
    }

    fn offer_login(&self, url: &str) -> Result<Context> {
        if !ui::is_interactive() {
            bail!("this folder is linked to {url}, where you are not logged in. Run `serve login {url}`, or pass --context");
        }
        if !ui::confirm(&format!("This folder is linked to {url}, where you are not logged in. Log in now?"), true)? {
            bail!("not logged in to {url}. Run `serve login {url}`, or `serve unlink`");
        }
        crate::commands::login::sign_in(self, url, None, None, false)
    }

    /// The client of the login in use.
    pub fn api(&self) -> Result<&Client> {
        Ok(&self.session()?.0)
    }

    pub fn login(&self) -> Result<&Context> {
        Ok(&self.session()?.1)
    }

    /// The link of a folder, when it is for the login in use.
    pub fn link(&self, dir: &Path) -> Result<Option<Link>> {
        let login = self.login()?;
        let Some(link) = Link::find(dir) else { return Ok(None) };
        if !login.is_for(&link.url) {
            ui::warn(&format!("This folder is linked to {}, but you are using {}. The link is not used.", link.url, login.url));
            return Ok(None);
        }
        Ok(Some(link))
    }

    /* The service */

    /// The service of this folder, or the one that was asked for.
    pub fn target(&self, kind: Kind) -> Result<Value> {
        let dir = self.dir.borrow().clone();
        self.target_in(&dir, kind)
    }

    pub fn target_in(&self, dir: &Path, kind: Kind) -> Result<Value> {
        let api = self.api()?;
        let link = self.link(dir)?;
        let (asked, env) = (self.service_asked(), self.environment_asked());
        if let Some(name) = &asked {
            let (project, mut env_id) = link.map(|l| (l.project_id, l.environment_id)).unwrap_or_default();
            if let Some(env) = &env {
                if project.is_empty() {
                    return Err(usage("--env needs a linked project. Pass --service with a service id instead"));
                }
                self.find_environment(&project, env)?.s("id").clone_into(&mut env_id);
            }
            return self.find_service(name, &project, &env_id);
        }
        let Some(link) = link else {
            if !ui::is_interactive() {
                return Err(usage("this folder is not linked to a service. Run `serve link`, or pass --service"));
            }
            let project = self.pick_project()?;
            let env = self.pick_environment(project.s("id"))?;
            let s = self.pick_service(project.s("id"), env.s("id"), kind)?;
            if kind != Kind::Database {
                ui::line(&ui::dim("Tip: run `serve link` to remember this choice for this folder."));
            }
            return Ok(s);
        };
        if let Some(env) = &env {
            let env = self.find_environment(&link.project_id, env)?;
            let name = api.service(&link.service_id).map_or(link.service_name, |s| s.s("name").to_owned());
            let all = api.services(&link.project_id, env.s("id"))?;
            return match all.iter().find(|s| is_named(s, &name)) {
                Some(s) => api.service(s.s("id")),
                None => bail!("there is no service named \"{name}\" in the {} environment", env.s("name")),
            };
        }
        match api.service(&link.service_id) {
            // The folder is linked to an app: one of the databases next to it.
            Ok(s) if kind == Kind::Database && !kind.takes(&s) => self.pick_service(&link.project_id, &link.environment_id, kind),
            Err(e) if is_status(&e, 404) => self.linked_is_gone(&link, kind),
            found => found,
        }
    }

    /// The linked service is another organization's, or was deleted.
    fn linked_is_gone(&self, link: &Link, kind: Kind) -> Result<Value> {
        let (api, login) = (self.api()?, self.login()?);
        let (mut id, mut name) = (login.org_id.clone(), login.org_name.clone());
        if id.is_empty()
            && let Ok(me) = api.me()
        {
            (id, name) = (me["organization"].s("id").into(), me["organization"].s("name").into());
        }
        if !link.org_id.is_empty() && !id.is_empty() && link.org_id != id {
            let theirs = or(&link.org_name, &link.org_id);
            bail!(
                "this folder is linked to a service of the organization {theirs}, but you are logged in to {}. Log in to {theirs} (serve login {}) or switch with `serve context use`",
                or(&name, &id),
                link.url
            );
        }
        let what = or(&link.service_name, &link.service_id);
        if !ui::is_interactive() {
            bail!("the linked service {what} no longer exists (or this login cannot see it). Run `serve link` to link the folder again");
        }
        ui::warn(&format!("The linked service {what} no longer exists (or this login cannot see it)."));
        if !ui::confirm("Link this folder to another service now?", true)? {
            bail!("run `serve link` to link the folder again");
        }
        let link = crate::commands::link::pick_and_link(self, &link.dir, kind)?;
        api.service(&link.service_id)
    }

    /// By id, or by name: in the project and the environment first, then wherever this login can see.
    pub fn find_service(&self, name: &str, project: &str, env: &str) -> Result<Value> {
        let api = self.api()?;
        let all = api.services("", "")?;
        if all.iter().any(|s| s.s("id") == name) {
            return api.service(name);
        }
        let named: Vec<&Value> = all.iter().filter(|s| !is_preview(s) && (is_named(s, name) || s.s("slug") == name)).collect();
        let mut found: Vec<&Value> =
            named.iter().copied().filter(|s| (project.is_empty() || s.s("projectId") == project) && (env.is_empty() || s.s("environmentId") == env)).collect();
        if found.is_empty() {
            if !env.is_empty() {
                bail!("there is no service named \"{name}\" in that environment");
            }
            found = named;
        }
        match found[..] {
            [] => bail!("there is no service named \"{name}\". See `serve services ls`"),
            [one] => api.service(one.s("id")),
            _ => {
                let lines: Vec<String> = found.iter().map(|s| format!("\n  {}  (project {})", s.s("id"), s.s("project"))).collect();
                bail!("{} services are named \"{name}\". Pass the id instead:{}", found.len(), lines.concat())
            }
        }
    }

    pub fn find_environment(&self, project: &str, name: &str) -> Result<Value> {
        let all = self.api()?.environments(project)?;
        let names: Vec<&str> = all.iter().map(|e| e.s("name")).collect();
        let why = anyhow!("there is no environment \"{name}\" in this project. It has: {}", names.join(", "));
        all.into_iter().find(|e| e.s("id") == name || is_named(e, name)).ok_or(why)
    }

    pub fn find_project(&self, name: &str) -> Result<Value> {
        let all = self.api()?.list("/projects", "projects")?;
        all.into_iter().find(|p| p.s("id") == name || is_named(p, name)).ok_or_else(|| anyhow!("there is no project \"{name}\". See `serve projects ls`"))
    }

    /* Questions. The only one is not asked about */

    pub fn pick_project(&self) -> Result<Value> {
        if let Some(name) = self.project_asked() {
            return self.find_project(&name);
        }
        let mut all = self.api()?.list("/projects", "projects")?;
        match all.len() {
            0 => bail!("this organization has no projects yet. Create one with `serve init`, or in the dashboard"),
            1 => Ok(all.remove(0)),
            _ => need_choice(ui::select("Project", all.into_iter().map(|p| (p.s("name").to_owned(), p)).collect()), "pass --project"),
        }
    }

    pub fn pick_environment(&self, project: &str) -> Result<Value> {
        if let Some(name) = self.environment_asked() {
            return self.find_environment(project, &name);
        }
        let mut all = self.api()?.environments(project)?;
        match all.len() {
            0 => bail!("this project has no environments"),
            1 => Ok(all.remove(0)),
            _ => need_choice(ui::select("Environment", all.into_iter().map(|e| (e.s("name").to_owned(), e)).collect()), "pass --env"),
        }
    }

    pub fn pick_service(&self, project: &str, env: &str, kind: Kind) -> Result<Value> {
        let api = self.api()?;
        let mut all: Vec<(String, String)> = api
            .services(project, env)?
            .iter()
            .filter(|s| !is_preview(s) && kind.takes(s))
            .map(|s| (format!("{}  {}", s.s("name"), ui::dim(&kind_of(s))), s.s("id").to_owned()))
            .collect();
        all.sort();
        let id = match all.len() {
            0 => bail!(
                "there are no {} in this environment",
                match kind {
                    Kind::Any => "services",
                    Kind::App => "apps",
                    Kind::Database => "databases",
                }
            ),
            1 if kind == Kind::Database => all.remove(0).1,
            _ => need_choice(ui::select("Service", all), "pass --service")?,
        };
        api.service(&id)
    }

    /* The project */

    /// The project a command works on: --project, the linked one, or a pick. The link comes along when it was used.
    pub fn scope(&self) -> Result<(Value, Option<Link>)> {
        if let Some(name) = self.project_asked() {
            return Ok((self.find_project(&name)?, None));
        }
        let dir = self.dir.borrow().clone();
        let Some(link) = self.link(&dir)? else { return Ok((self.pick_project()?, None)) };
        match self.find_project(&link.project_id) {
            Ok(p) => Ok((p, Some(link))),
            Err(_) => {
                bail!("the linked project {} no longer exists (or this login cannot see it). Pass --project, or run `serve link` again", or(&link.project_name, &link.project_id))
            }
        }
    }

    /// --env, the linked environment of the linked project, production, or else the first.
    pub fn default_environment(&self, project: &str, link: Option<&Link>) -> Result<Value> {
        if let Some(name) = self.environment_asked() {
            return self.find_environment(project, &name);
        }
        let mut all = self.api()?.environments(project)?;
        if all.is_empty() {
            bail!("this project has no environments. Create one with `serve environments create <name>`");
        }
        let linked = link.filter(|l| l.project_id == project).and_then(|l| all.iter().position(|e| e.s("id") == l.environment_id));
        let at = linked.or_else(|| all.iter().position(|e| is_named(e, "production"))).unwrap_or(0);
        Ok(all.swap_remove(at))
    }

    pub fn environment_name(&self, s: &Value) -> String {
        let all = self.api().and_then(|api| api.environments(s.s("projectId"))).unwrap_or_default();
        all.iter().find(|e| e.s("id") == s.s("environmentId")).map(|e| e.s("name").to_owned()).unwrap_or_default()
    }

    /// The address of a service's main domain. Empty: it has none.
    pub fn url_of(&self, s: &Value) -> String {
        let all = self.api().and_then(|api| api.list(&format!("/services/{}/domains", p(s.s("id"))), "domains")).unwrap_or_default();
        let best = all.iter().find(|d| d.yes("primary")).or_else(|| all.iter().find(|d| !d.yes("generated"))).or(all.first());
        best.map(|d| d.s("url").to_owned()).or_else(|| s.texts("domains").into_iter().next()).unwrap_or_default()
    }

    /// Its page in the dashboard.
    pub fn page_of(&self, s: &Value) -> Result<String> {
        Ok(format!("{}/projects/{}/services/{}", self.login()?.url, s.s("projectId"), s.s("id")))
    }

    /// The server that was named, the only one, or a pick. Empty: the dashboard takes its usual one.
    pub fn pick_server(&self, name: Option<&str>) -> Result<String> {
        let all = self.api()?.list("/servers", "servers")?;
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            return find_server(&all, name).map(|s| s.s("id").to_owned());
        }
        match &all[..] {
            [] => Ok(String::new()),
            [one] => Ok(one.s("id").to_owned()),
            _ => {
                let label = |s: &Value| match s.s("status") {
                    "" | "ready" => s.s("name").to_owned(),
                    other => format!("{}  {}", s.s("name"), ui::dim(other)),
                };
                need_choice(ui::select("Server", all.iter().map(|s| (label(s), s.s("id").to_owned())).collect()), "pass --server")
            }
        }
    }
}

pub fn is_named(v: &Value, name: &str) -> bool {
    v.s("name").to_lowercase() == name.to_lowercase()
}

pub fn find_server<'a>(all: &'a [Value], name: &str) -> Result<&'a Value> {
    crate::commands::pick(all, name, "server", "serve servers ls", &["name"])
}

/// Ctrl+C for a command that wants to end in its own way. A second one ends at once.
#[derive(Clone)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    fn new() -> Self {
        let stop = Self(Arc::default());
        let flag = stop.0.clone();
        let _ = ctrlc::set_handler(move || {
            if flag.swap(true, Relaxed) {
                std::process::exit(130);
            }
        });
        stop
    }

    /// It was heard: the next one counts again.
    pub fn reset(&self) {
        self.0.store(false, Relaxed);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Relaxed)
    }

    /// Waits, and no longer than until Ctrl+C. True: it was pressed.
    pub fn wait(&self, time: Duration) -> bool {
        let until = Instant::now() + time;
        while !self.is_set() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20).min(time));
        }
        self.is_set()
    }
}
