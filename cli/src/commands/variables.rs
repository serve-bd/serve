//! Variables: those of a service, of its previews and replicas, and the shared ones.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

use super::{InProject, confirm_yes, deploy, is_list_only, read_text, write_new};
use crate::{
    api::{Json, p},
    app::{App, Kind, or},
    dotenv,
    errors::{Result, usage},
    ui,
};

pub const NO_SECRETS: &str = "this login cannot read variable values (it needs the variables.view-secrets permission)";

/* Showing them */

#[derive(Args, Clone, Copy)]
pub struct Look {
    /// Print JSON
    #[arg(long)]
    json: bool,
    /// Show the values
    #[arg(long)]
    reveal: bool,
}

impl Look {
    fn or(self, group: Self) -> Self {
        Self { json: self.json || group.json, reveal: self.reveal || group.reveal }
    }

    fn cell(self, v: &Value) -> String {
        match v["value"].as_str() {
            None => ui::out_dim("(hidden)"),
            Some(text) if self.reveal => text.replace('\n', r"\n"),
            Some("") => ui::out_dim("(empty)"),
            Some(text) => "•".repeat(text.chars().count().min(8)),
        }
    }

    /// --json without --reveal has no values.
    fn hide(self, all: &mut [Value]) {
        if !self.reveal {
            all.iter_mut().filter_map(Value::as_object_mut).for_each(|v| drop(v.remove("value")));
        }
    }

    fn say(self, all: &[Value]) {
        if all.iter().any(|v| !v["value"].is_string()) {
            ui::line(&ui::dim(&format!("Values are hidden: {NO_SECRETS}.")));
        } else if !self.reveal {
            ui::line(&ui::dim("Pass --reveal to show the values."));
        }
    }
}

/* Of a service */

/// Read and change the service's environment variables
///
/// Read and change the service's environment variables. Changes apply on the next deploy, or right away with --redeploy.
///
/// push and unset also take --preview (the variables pull request previews use) and --replica N (the variables only replica N
/// gets).
#[derive(Args)]
pub struct Env {
    #[command(flatten)]
    look: Look,
    #[command(subcommand)]
    command: Option<EnvCommand>,
}

#[derive(Subcommand)]
enum EnvCommand {
    /// List the variables (values masked unless --reveal)
    #[command(visible_alias = "list")]
    Ls(Look),
    /// Print the value of a variable
    Get { key: String },
    /// Set one or more variables
    #[command(after_help = "Examples:\n  serve env set API_URL=https://api.example.com DEBUG=0\n  serve env set SECRET=abc --redeploy")]
    Set {
        #[arg(required = true, value_name = "KEY=VALUE")]
        variables: Vec<String>,
        /// Deploy again so the change applies now
        #[arg(long)]
        redeploy: bool,
    },
    /// Remove one or more variables
    ///
    /// Remove variables of the service. With --preview or --replica N, remove every preview variable or every variable of
    /// replica N (those are replaced as a whole: they cannot be read back to remove only some). Asks first unless --yes.
    #[command(visible_alias = "rm", after_help = "Examples:\n  serve env unset OLD_KEY --redeploy\n  serve env unset --preview\n  serve env unset --replica 2 --yes")]
    Unset {
        #[arg(value_name = "KEY")]
        keys: Vec<String>,
        #[command(flatten)]
        of: Of,
    },
    /// Write the variables to a .env file (- for stdout)
    Pull {
        #[arg(default_value = ".env")]
        file: String,
        /// Overwrite the file
        #[arg(long)]
        force: bool,
    },
    /// Set the variables of a .env file (- for stdin); others stay
    ///
    /// Set the variables of a .env file (- for standard input) on the service; the others stay.
    ///
    /// --preview sets the variables that pull request previews use instead of the service's ones of the same name. --replica N
    /// sets the variables only replica N (1, 2, ...) gets on top of the service's. Both replace what was set before as a whole
    /// (the values cannot be read back), so they ask first unless --yes.
    #[command(
        after_help = "Examples:\n  serve env push\n  serve env push .env.production --redeploy\n  serve env push .env.preview --preview\n  serve env push replica2.env --replica 2 --redeploy"
    )]
    Push {
        #[arg(default_value = ".env")]
        file: String,
        #[command(flatten)]
        of: Of,
    },
}

/// Whose variables: the service's own, or a set that can only be replaced as a whole.
#[derive(Args)]
struct Of {
    /// Deploy again so the change applies now
    #[arg(long)]
    redeploy: bool,
    /// The variables pull request previews use (replaced as a whole)
    #[arg(long, conflicts_with = "replica")]
    preview: bool,
    /// The variables only replica N gets (replaced as a whole)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    replica: Option<u32>,
    /// With --preview or --replica: do not ask first
    #[arg(long, short)]
    yes: bool,
}

impl Of {
    /// The set's path below its service, and its name.
    fn set(&self) -> Result<Option<(String, String)>> {
        match self.replica {
            _ if self.preview && self.redeploy => Err(usage("--redeploy does not go with --preview: open previews use the variables from their next deploy")),
            _ if self.preview => Ok(Some(("preview-variables".into(), "preview variables".into()))),
            Some(n) => Ok(Some((format!("replicas/{n}/variables"), format!("variables of replica {n}")))),
            None if self.yes => Err(usage("--yes goes with --preview or --replica")),
            None => Ok(None),
        }
    }
}

impl Env {
    /// Whether a newer serve is worth a word.
    pub fn hints(&self) -> bool {
        matches!(self.command, Some(EnvCommand::Pull { .. } | EnvCommand::Push { .. }))
    }

    pub fn run(self, app: &App) -> Result {
        match self.command {
            None => list(app, self.look),
            Some(EnvCommand::Ls(look)) => list(app, look.or(self.look)),
            Some(other) => {
                is_list_only(self.look.json)?;
                other.run(app)
            }
        }
    }
}

fn of_service(app: &App, s: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&format!("/services/{}/variables", p(s.s("id"))), "variables")
}

fn list(app: &App, look: Look) -> Result {
    let s = app.target(Kind::Any)?;
    let mut all = of_service(app, &s)?;
    if look.json {
        look.hide(&mut all);
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("{} has no variables. Add one with `serve env set KEY=value`.", s.s("name")));
        return Ok(());
    }
    let used = |v: &Value| {
        let (build, run) = (v["buildTime"].as_bool() == Some(false), v["runtime"].as_bool() == Some(false));
        [(build, "runtime only"), (run, "build only")].into_iter().filter(|(on, _)| *on).map(|(_, t)| t).collect::<Vec<_>>().join(", ")
    };
    let has_used = all.iter().any(|v| !used(v).is_empty());
    let count = if has_used { 3 } else { 2 };
    let rows = all.iter().map(|v| [v.s("key").to_owned(), look.cell(v), ui::out_dim(&used(v))][..count].to_vec()).collect();
    ui::table(&["KEY", "VALUE", "USED"][..count], rows);
    look.say(&all);
    Ok(())
}

/// KEY=value, as it was typed.
fn assignments(typed: &[String]) -> Result<BTreeMap<String, String>> {
    let one =
        |t: &String| t.split_once('=').filter(|(k, _)| dotenv::is_key(k)).map(|(k, v)| (k.to_owned(), v.to_owned())).ok_or_else(|| usage(format!("\"{t}\" is not KEY=value")));
    typed.iter().map(one).collect()
}

fn keys<'a>(all: impl IntoIterator<Item = &'a String>) -> String {
    let all: BTreeSet<&str> = all.into_iter().map(String::as_str).collect();
    if all.len() > 3 { format!("{} variables", all.len()) } else { all.into_iter().collect::<Vec<_>>().join(", ") }
}

impl EnvCommand {
    fn run(self, app: &App) -> Result {
        match self {
            Self::Ls(look) => list(app, look),
            Self::Get { key } => {
                let s = app.target(Kind::Any)?;
                let all = of_service(app, &s)?;
                let found = all.iter().find(|v| v.s("key") == key).ok_or_else(|| anyhow!("{} has no variable {key}", s.s("name")))?;
                ui::out(found["value"].as_str().ok_or_else(|| anyhow!(NO_SECRETS))?);
                Ok(())
            }
            Self::Set { variables, redeploy } => {
                let changes = assignments(&variables)?;
                change(app, &json!(changes), redeploy, &format!("Set {}", keys(changes.keys())))
            }
            Self::Unset { keys: names, of } => match of.set()? {
                Some(_) if !names.is_empty() => Err(usage(
                    "preview and replica variables are removed all at once: run it without keys, or replace them with `serve env push <file> --preview` (or --replica N)",
                )),
                Some(set) => replace(app, &set, Vec::new(), &of),
                None if names.is_empty() => Err(usage("name at least one variable to remove")),
                None => {
                    let changes: BTreeMap<&String, Value> = names.iter().map(|k| (k, Value::Null)).collect();
                    change(app, &json!(changes), of.redeploy, &format!("Removed {}", keys(&names)))
                }
            },
            Self::Pull { file, force } => {
                let path = std::path::Path::new(&file);
                if file != "-" && !force && path.exists() {
                    bail!("{file} already exists. Pass --force to overwrite it");
                }
                let s = app.target(Kind::Any)?;
                let mut all = BTreeMap::new();
                for v in of_service(app, &s)? {
                    all.insert(v.s("key").to_owned(), v["value"].as_str().ok_or_else(|| anyhow!(NO_SECRETS))?.to_owned());
                }
                let text = dotenv::format(&all);
                if file == "-" {
                    ui::out_raw(&text);
                    return Ok(());
                }
                write_new(path, text.as_bytes(), force)?;
                ui::success(&format!("Wrote {} variable(s) of {} to {file}.", all.len(), s.s("name")));
                Ok(())
            }
            Self::Push { file, of } => {
                let set = of.set()?;
                let all = dotenv::parse(&read_text(&file)?).map_err(|e| anyhow!("{file}: {e}"))?;
                match set {
                    Some(_) if all.is_empty() => bail!("{file} has no variables. To remove them all, run `serve env unset` with the same flag"),
                    None if all.is_empty() => bail!("{file} has no variables"),
                    Some(set) => replace(app, &set, all, &of),
                    None => {
                        let changes: BTreeMap<String, String> = all.into_iter().collect();
                        change(app, &json!(changes), of.redeploy, &format!("Set {} variable(s) from {file}", changes.len()))
                    }
                }
            }
        }
    }
}

fn say_when(answer: &Value, redeploy: bool) {
    let id = deploy::started_id(answer);
    if !redeploy {
        ui::line(&ui::dim("This applies on the next deploy. Pass --redeploy to apply it now."));
    } else if !id.is_empty() {
        ui::line(&ui::dim(&format!("Redeploying: serve logs --build {id} -f")));
    }
}

/// Changes some: null removes one, and the others stay.
fn change(app: &App, changes: &Value, redeploy: bool, done: &str) -> Result {
    let s = app.target(Kind::Any)?;
    let r = app.api()?.patch(&format!("/services/{}/variables", p(s.s("id"))), &json!({ "variables": changes, "redeploy": redeploy }))?;
    ui::success(&format!("{done} on {}.", ui::bold(s.s("name"))));
    say_when(&r, redeploy);
    Ok(())
}

/// Replaces a whole set. None: removes it.
fn replace(app: &App, (path, label): &(String, String), variables: Vec<(String, String)>, of: &Of) -> Result {
    let s = app.target(Kind::Any)?;
    // The last value of a key counts, as in a .env file. The API refuses a key that comes twice.
    let mut list: Vec<(String, String)> = Vec::new();
    for (key, value) in variables {
        match list.iter_mut().find(|(k, _)| *k == key) {
            Some(old) => old.1 = value,
            None => list.push((key, value)),
        }
    }
    let question = if list.is_empty() {
        format!("Remove every one of the {label} of {}?", s.s("name"))
    } else {
        format!("Replace the {label} of {} with these {}? Ones not in the file are removed.", s.s("name"), list.len())
    };
    confirm_yes(&question, &format!("replace the {label}"), of.yes)?;
    let mut body = json!({ "variables": list.iter().map(|(key, value)| json!({ "key": key, "value": value })).collect::<Vec<_>>() });
    if !of.preview {
        body["redeploy"] = of.redeploy.into();
    }
    let r = app.api()?.put(&format!("/services/{}/{path}", p(s.s("id"))), &body)?;
    let name = ui::bold(s.s("name"));
    ui::success(&if list.is_empty() { format!("Removed the {label} of {name}.") } else { format!("Set the {label} of {name} ({}).", list.len()) });
    if of.preview {
        ui::line(&ui::dim("New previews start with them; open previews use them from their next deploy."));
    } else {
        say_when(&r, of.redeploy);
    }
    Ok(())
}

/* Shared ones */

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
enum Scope {
    #[value(alias = "org")]
    Organization,
    #[value(alias = "proj")]
    Project,
    #[value(alias = "env")]
    Environment,
}

/// Read and change shared variables (organization, project, environment)
///
/// Read and change shared variables: ones every service of the organization, a project or an environment can use, as
/// ${{org.KEY}}, ${{project.KEY}} or ${{shared.KEY}}. The service's own variables are under `serve env`.
///
/// --scope picks where: organization, project or environment (of the linked folder, or --project and --env). Without --scope,
/// ls shows all three. Values are hidden unless --reveal.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve vars\n  serve vars set API_URL=https://api.example.com --scope project\n  serve vars unset OLD_KEY --scope environment --env staging\n  serve vars ls --scope organization --reveal"
)]
pub struct Vars {
    /// Where they are
    #[arg(long, global = true, ignore_case = true)]
    scope: Option<Scope>,
    #[command(flatten)]
    project: InProject,
    #[command(flatten)]
    look: Look,
    #[command(subcommand)]
    command: Option<VarsCommand>,
}

#[derive(Subcommand)]
enum VarsCommand {
    /// List shared variables (values masked unless --reveal)
    #[command(visible_alias = "list")]
    Ls(Look),
    /// Set one or more shared variables
    ///
    /// Set one or more shared variables in the --scope. The others stay.
    #[command(
        after_help = "Examples:\n  serve vars set API_URL=https://api.example.com --scope project\n  serve vars set LOG_LEVEL=debug --scope environment --env staging --redeploy"
    )]
    Set {
        #[arg(required = true, value_name = "KEY=VALUE")]
        variables: Vec<String>,
        /// With --scope environment: deploy its services again so the change applies now
        #[arg(long)]
        redeploy: bool,
    },
    /// Remove one or more shared variables
    ///
    /// Remove shared variables from the --scope. Services that still use them get an empty value on their next deploy.
    #[command(visible_alias = "rm", after_help = "Examples:\n  serve vars unset OLD_KEY --scope project")]
    Unset {
        #[arg(required = true, value_name = "KEY")]
        keys: Vec<String>,
        /// With --scope environment: deploy its services again so the change applies now
        #[arg(long)]
        redeploy: bool,
    },
}

/// One place where shared variables are.
struct Place {
    scope: Scope,
    /// The project's or the environment's.
    name: String,
    path: String,
}

impl Place {
    fn label(&self) -> String {
        match self.scope {
            Scope::Organization => "the organization".into(),
            Scope::Project => format!("the project {}", self.name),
            Scope::Environment => format!("the environment {}", self.name),
        }
    }

    fn kind(&self) -> &'static str {
        match self.scope {
            Scope::Organization => "organization",
            Scope::Project => "project",
            Scope::Environment => "environment",
        }
    }
}

/// `ask`: a project that was not named may be picked. Without it, no place is the answer.
fn place(app: &App, scope: Scope, ask: bool) -> Result<Option<Place>> {
    app.api()?;
    if scope == Scope::Organization {
        return Ok(Some(Place { scope, name: String::new(), path: "/variables".into() }));
    }
    let (project, project_name, env, env_name);
    if app.service_asked().is_some() {
        let s = app.target(Kind::Any)?;
        (project, project_name, env, env_name) = (s.s("projectId").to_owned(), s.s("project").to_owned(), s.s("environmentId").to_owned(), app.environment_name(&s));
    } else if let Some(name) = app.project_asked() {
        let found = app.find_project(&name)?;
        (project, project_name, env, env_name) = (found.s("id").to_owned(), found.s("name").to_owned(), String::new(), String::new());
    } else if let Some(l) = app.link(&app.dir.borrow())? {
        (project, project_name, env, env_name) = (l.project_id, l.project_name, l.environment_id, l.environment_name);
    } else if !ask {
        return Ok(None);
    } else if !ui::is_interactive() {
        return Err(usage("this folder is not linked to a project. Pass --project (and --env), or run `serve link`"));
    } else {
        let found = app.pick_project()?;
        (project, project_name, env, env_name) = (found.s("id").to_owned(), found.s("name").to_owned(), String::new(), String::new());
    }
    if scope == Scope::Project {
        return Ok(Some(Place { scope, name: or(&project_name, &project).into(), path: format!("/projects/{}/variables", p(&project)) }));
    }
    if app.service_asked().is_none() && (env.is_empty() || app.environment_asked().is_some()) {
        if !ask && app.environment_asked().is_none() {
            return Ok(None);
        }
        let e = app.pick_environment(&project)?;
        return Ok(Some(Place { scope, name: e.s("name").into(), path: format!("/environments/{}/variables", p(e.s("id"))) }));
    }
    Ok(Some(Place { scope, name: or(&env_name, &env).into(), path: format!("/environments/{}/variables", p(&env)) }))
}

impl Vars {
    pub fn run(self, app: &App) -> Result {
        app.set_project(&self.project.project);
        let (look, command) = match self.command {
            None => (self.look, None),
            Some(VarsCommand::Ls(look)) => (look.or(self.look), None),
            other => (self.look, other),
        };
        let Some(command) = command else { return list_shared(app, self.scope, look) };
        is_list_only(look.json)?;
        let scope = self.scope.ok_or_else(|| usage("pass --scope organization, project or environment"))?;
        match command {
            VarsCommand::Ls(_) => Ok(()),
            VarsCommand::Set { variables, redeploy } => {
                let new = assignments(&variables)?;
                let done = format!("Set {}", keys(new.keys()));
                change_shared(app, scope, redeploy, |all| {
                    all.extend(new);
                    Ok(done)
                })
            }
            VarsCommand::Unset { keys: names, redeploy } => change_shared(app, scope, redeploy, |all| {
                let (gone, missing): (Vec<String>, Vec<String>) = names.into_iter().partition(|k| all.remove(k).is_some());
                if gone.is_empty() {
                    bail!("there is no shared variable {} there", missing.join(", "));
                }
                if !missing.is_empty() {
                    ui::warn(&format!("Not there, so skipped: {}", missing.join(", ")));
                }
                Ok(format!("Removed {}", keys(&gone)))
            }),
        }
    }
}

fn list_shared(app: &App, scope: Option<Scope>, look: Look) -> Result {
    let places: Vec<Place> = match scope {
        Some(s) => place(app, s, true)?.into_iter().collect(),
        None => {
            let mut all = Vec::new();
            for s in [Scope::Organization, Scope::Project, Scope::Environment] {
                all.extend(place(app, s, false)?);
            }
            all
        }
    };
    let mut all = Vec::new();
    for place in places {
        let variables = app.api()?.list(&place.path, "variables").map_err(|e| e.context(place.label())).map_err(|e| anyhow!("{e:#}"))?;
        all.push((place, variables));
    }
    if look.json {
        all.iter_mut().for_each(|(_, v)| look.hide(v));
        if scope.is_some() {
            return ui::json(&all.into_iter().next().map(|(_, v)| v).unwrap_or_default().into());
        }
        let one = |(place, variables): (Place, Vec<Value>)| json!({ "scope": place.kind(), "name": place.name, "variables": variables });
        return ui::json(&all.into_iter().map(one).collect());
    }
    let mut rows = Vec::new();
    for (place, variables) in &all {
        let used = match place.scope {
            Scope::Organization => "org",
            Scope::Project => "project",
            Scope::Environment => "shared",
        };
        rows.extend(variables.iter().map(|v| {
            vec![v.s("key").to_owned(), look.cell(v), format!("{} {}", place.kind(), place.name).trim().to_owned(), ui::out_dim(&format!("${{{{{used}.{}}}}}", v.s("key")))]
        }));
    }
    if rows.is_empty() {
        let labels = all.iter().map(|(p, _)| p.label()).collect::<Vec<_>>().join(", ");
        let hint = if scope.is_some() { all.first().map_or("project", |(p, _)| p.kind()) } else { "project" };
        ui::info(&format!("No shared variables in {labels}. Add one with `serve vars set KEY=value --scope {hint}`."));
        return Ok(());
    }
    ui::table(&["KEY", "VALUE", "SCOPE", "USE AS"], rows);
    look.say(&all.into_iter().flat_map(|(_, v)| v).collect::<Vec<_>>());
    Ok(())
}

/// The API replaces the whole list, so it is read, changed and written back.
fn change_shared(app: &App, scope: Scope, redeploy: bool, apply: impl FnOnce(&mut BTreeMap<String, String>) -> Result<String>) -> Result {
    if redeploy && scope != Scope::Environment {
        return Err(usage("--redeploy works with --scope environment only; redeploy the services with `serve redeploy`"));
    }
    let Some(place) = place(app, scope, true)? else { return Ok(()) };
    let api = app.api()?;
    let mut all = BTreeMap::new();
    for v in api.list(&place.path, "variables")? {
        let Some(value) = v["value"].as_str() else {
            bail!("this login cannot read the values of shared variables (it needs the variables.view-secrets permission), so it cannot change them without losing the others");
        };
        all.insert(v.s("key").to_owned(), value.to_owned());
    }
    let done = apply(&mut all)?;
    let mut body = json!({ "variables": all.iter().map(|(key, value)| json!({ "key": key, "value": value })).collect::<Vec<_>>() });
    if scope == Scope::Environment {
        body["redeploy"] = redeploy.into();
    }
    let r = api.put(&place.path, &body)?;
    ui::success(&format!("{done} in {}.", place.label()));
    ui::line(&ui::dim(&if redeploy { format!("Redeploying {} service(s) that use them.", r.int("redeployed")) } else { "Services pick this up on their next deploy.".into() }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_values() {
        let (v, none) = (json!({ "key": "A", "value": "secret" }), json!({ "key": "A" }));
        let (shut, open) = (Look { json: false, reveal: false }, Look { json: false, reveal: true });
        assert_eq!((shut.cell(&v), open.cell(&v)), ("••••••".into(), "secret".into()));
        assert!(!open.cell(&none).contains("null"));
        let mut all = [v];
        shut.hide(&mut all);
        assert_eq!(all[0], json!({ "key": "A" }));
    }

    #[test]
    fn reads_what_was_typed() {
        let read = |t: &str| assignments(&[t.to_owned()]);
        assert_eq!(read("A=b=c").unwrap()["A"], "b=c");
        assert_eq!(read("A=").unwrap()["A"], "");
        assert!(read("A").is_err() && read("1A=x").is_err() && read("=x").is_err());
    }
}
