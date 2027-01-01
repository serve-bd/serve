//! Projects and their environments.

use std::collections::HashMap;

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{InProject, Output, confirm_name, is_list_only, names};
use crate::{
    api::{Json, empty, p},
    app::{App, is_preview, or},
    config::Link,
    errors::{Result, usage},
    text::quoted,
    ui,
};

/// Removes the link of this folder when its service is gone.
pub fn forget_links(app: &App, services: &[&str]) {
    if let Some(link) = Link::find(&app.dir.borrow())
        && services.contains(&link.service_id.as_str())
        && link.remove().is_ok()
    {
        ui::info(&format!("Removed this folder's link to {}.", or(&link.service_name, &link.service_id)));
    }
}

/// How many services each environment has, without previews.
fn counts(services: &[Value]) -> HashMap<&str, usize> {
    let mut all = HashMap::new();
    services.iter().filter(|s| !is_preview(s)).for_each(|s| *all.entry(s.s("environmentId")).or_default() += 1);
    all
}

/* Projects */

/// List projects
#[derive(Args)]
pub struct Projects {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<ProjectsCommand>,
}

#[derive(Subcommand)]
enum ProjectsCommand {
    /// List projects
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Delete a project
    ///
    /// Delete a project. A project with services is only deleted with --with-services, which deletes them first (their data
    /// volumes stay unless you pass --volumes). Asks for the project's name unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve projects rm old-site\n  serve projects rm old-site --with-services --yes")]
    Rm {
        #[arg(value_name = "PROJECT")]
        name: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
        /// Delete the project's services first
        #[arg(long)]
        with_services: bool,
        /// With --with-services: also delete their data volumes
        #[arg(long)]
        volumes: bool,
    },
    /// Create a project
    ///
    /// Create a project. It starts with one environment, production.
    #[command(visible_alias = "new", after_help = "Examples:\n  serve projects create shop\n  serve projects create shop --description \"The web shop\"")]
    Create {
        name: String,
        /// A short description
        #[arg(long, short)]
        description: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Rename a project
    ///
    /// Give a project a new name. Its services, environments and links keep working.
    #[command(visible_alias = "mv", after_help = "Examples:\n  serve projects rename shop store")]
    Rename {
        #[arg(value_name = "PROJECT")]
        name: String,
        new_name: String,
    },
    /// Show a project: its environments and how many services each has
    ///
    /// Show a project (the one named, else the linked one): its environments and how many services each has.
    #[command(visible_alias = "info", after_help = "Examples:\n  serve projects show\n  serve projects show shop --json")]
    Show {
        #[arg(value_name = "PROJECT")]
        name: Option<String>,
        #[command(flatten)]
        out: Output,
    },
}

impl Projects {
    pub fn run(self, app: &App) -> Result {
        let api = app.api()?;
        let command = match self.command {
            None => return list(app, self.out.json),
            Some(ProjectsCommand::Ls(out)) => return list(app, out.json || self.out.json),
            Some(c) => c,
        };
        match command {
            ProjectsCommand::Ls(_) => Ok(()),
            ProjectsCommand::Show { name, out } => {
                app.set_project(&name);
                show(app, out.json || self.out.json)
            }
            ProjectsCommand::Create { name, description, out } => {
                let name = name.trim();
                if name.is_empty() {
                    return Err(usage("the project name is empty"));
                }
                let mut body = json!({ "name": name });
                if let Some(d) = description {
                    body["description"] = d.into();
                }
                let r = api.post("/projects", &body)?;
                if out.json || self.out.json {
                    return ui::json(&r);
                }
                let (made, quoted) = (r["project"].s("name"), quoted(r["project"].s("name")));
                ui::success(&format!("Created the project {} (environment {}).", ui::bold(made), names(r.list("environments"))));
                ui::line(&ui::dim(&format!("Add an app with `serve services create --project {quoted}`, or link a folder with `serve init --project {quoted}`.")));
                Ok(())
            }
            ProjectsCommand::Rename { name, new_name } => {
                is_list_only(self.out.json)?;
                let (project, new_name) = (app.find_project(&name)?, new_name.trim());
                if new_name.is_empty() {
                    return Err(usage("the new name is empty"));
                }
                if new_name == project.s("name") {
                    ui::info(&format!("The project is already called {new_name}."));
                    return Ok(());
                }
                api.patch(&format!("/projects/{}", p(project.s("id"))), &json!({ "name": new_name }))?;
                ui::success(&format!("Renamed the project {} to {}.", project.s("name"), ui::bold(new_name)));
                Ok(())
            }
            ProjectsCommand::Rm { name, yes, with_services, volumes } => {
                is_list_only(self.out.json)?;
                remove(app, &name, yes, with_services, volumes)
            }
        }
    }
}

fn list(app: &App, json: bool) -> Result {
    let all = app.api()?.list("/projects", "projects")?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No projects yet. Create one with `serve init`.");
        return Ok(());
    }
    ui::table(&["NAME", "ID", "CREATED"], all.iter().map(|p| vec![p.s("name").into(), p.s("id").into(), ui::ago(p.s("createdAt"))]).collect());
    Ok(())
}

fn show(app: &App, json: bool) -> Result {
    let (found, _) = app.scope()?;
    let project = app.api()?.one(&format!("/projects/{}", p(found.s("id"))), "project")?;
    if json {
        return ui::json(&project);
    }
    let count = counts(project.list("services"));
    ui::out(&ui::out_bold(project.s("name")));
    ui::pairs([
        ("ID", project.s("id").into()),
        ("Description", project.s("description").into()),
        ("Created", ui::ago(project.s("createdAt"))),
        ("Services", count.values().sum::<usize>().to_string()),
    ]);
    ui::out("");
    let rows = project.list("environments").iter().map(|e| vec![e.s("name").into(), count.get(e.s("id")).unwrap_or(&0).to_string(), e.s("id").into()]);
    ui::table(&["ENVIRONMENT", "SERVICES", "ID"], rows.collect());
    Ok(())
}

pub fn delete_service(app: &App, id: &str, volumes: bool) -> Result {
    let query = if volumes { &[("volumes", "true".to_owned())][..] } else { &[] };
    app.api()?.delete_with(&format!("/services/{}", p(id)), query).map(drop)
}

fn remove(app: &App, name: &str, yes: bool, with_services: bool, volumes: bool) -> Result {
    let api = app.api()?;
    let project = app.find_project(name)?;
    // Previews go with the service they belong to.
    let services: Vec<Value> = api.services(project.s("id"), "")?.into_iter().filter(|s| !is_preview(s)).collect();
    if !services.is_empty() {
        if !with_services {
            return Err(usage(format!("{} has {} service(s): {}. Delete them first, or pass --with-services", project.s("name"), services.len(), names(&services))));
        }
        ui::warn(&format!("This also deletes {} service(s): {}.", services.len(), names(&services)));
    }
    confirm_name("a project", project.s("name"), yes)?;
    for s in &services {
        delete_service(app, s.s("id"), volumes).map_err(|e| anyhow!("could not delete {}: {e} (the project and the services after it are kept)", s.s("name")))?;
        ui::info(&format!("Deleted {}.", s.s("name")));
        forget_links(app, &[s.s("id")]);
    }
    api.delete(&format!("/projects/{}", p(project.s("id"))))?;
    ui::success(&format!("Deleted the project {}.", ui::bold(project.s("name"))));
    Ok(())
}

/* Environments */

/// List, create, clone, deploy and delete a project's environments
///
/// List the environments of a project: the linked one, or --project. Each environment has its own copy of the services,
/// variables and domains.
///
/// Variables of a service are under serve env; this command is about the environments themselves.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve environments\n  serve envs create staging\n  serve envs clone production staging\n  serve envs deploy staging\n  serve envs rm staging")]
pub struct Environments {
    #[command(flatten)]
    project: InProject,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<EnvironmentsCommand>,
}

#[derive(Subcommand)]
enum EnvironmentsCommand {
    /// List the environments
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Create an empty environment
    ///
    /// Create an empty environment in the project. To start from a copy of another one, use `serve environments clone`.
    #[command(visible_aliases = ["new", "add"], after_help = "Examples:\n  serve environments create staging\n  serve envs create qa --project shop")]
    Create {
        name: String,
        #[command(flatten)]
        out: Output,
    },
    /// Delete an environment with its services and their data
    ///
    /// Delete an environment. Its services go with it, data volumes included. A project keeps at least one environment. Asks
    /// for the environment's name unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve environments rm staging\n  serve envs rm pr-12 --yes")]
    Rm {
        name: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
    /// Copy an environment and all its services into a new one
    ///
    /// Make a new environment with a copy of every service of another one: settings, variables and shared variables. The copies
    /// get generated addresses of their own (unless --no-domains); custom domains stay with the original. Databases start empty
    /// unless --copy-data. Nothing is deployed: run serve environments deploy <new name> when you are ready.
    #[command(visible_alias = "copy", after_help = "Examples:\n  serve environments clone production staging\n  serve envs clone production qa --copy-data")]
    Clone {
        from: String,
        new_name: String,
        /// Do not give the copies generated addresses
        #[arg(long)]
        no_domains: bool,
        /// Copy the data of databases too
        #[arg(long)]
        copy_data: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Deploy every service of an environment
    ///
    /// Queue a deployment of every service of an environment (after a clone, for example). Preview deployments are left alone.
    /// The deployments run on the server; follow one with serve logs --build -f --service <id>.
    #[command(after_help = "Examples:\n  serve environments deploy staging")]
    Deploy { name: String },
}

impl Environments {
    pub fn run(self, app: &App) -> Result {
        app.set_project(&self.project.project);
        let api = app.api()?;
        let (project, link) = app.scope()?;
        let id = project.s("id");
        match self.command {
            None => list_environments(app, &project, link.as_ref(), self.out.json),
            Some(EnvironmentsCommand::Ls(out)) => list_environments(app, &project, link.as_ref(), out.json || self.out.json),
            Some(EnvironmentsCommand::Create { name, out }) => {
                let r = api.post(&format!("/projects/{}/environments", p(id)), &json!({ "name": name }))?;
                if out.json || self.out.json {
                    return ui::json(&r["environment"]);
                }
                ui::success(&format!("Created the environment {} in {}.", ui::bold(r["environment"].s("name")), project.s("name")));
                Ok(())
            }
            Some(EnvironmentsCommand::Rm { name, yes }) => {
                is_list_only(self.out.json)?;
                let env = app.find_environment(id, &name)?;
                let services = api.services(id, env.s("id"))?;
                let own: Vec<Value> = services.iter().filter(|s| !is_preview(s)).cloned().collect();
                if !own.is_empty() {
                    ui::warn(&format!("This also deletes {} service(s) and their data: {}.", own.len(), names(&own)));
                }
                confirm_name("an environment", env.s("name"), yes)?;
                api.delete(&format!("/environments/{}", p(env.s("id"))))?;
                ui::success(&format!("Deleted the environment {} of {}.", ui::bold(env.s("name")), project.s("name")));
                forget_links(app, &services.iter().map(|s| s.s("id")).collect::<Vec<_>>());
                Ok(())
            }
            Some(EnvironmentsCommand::Clone { from, new_name, no_domains, copy_data, out }) => {
                let from = app.find_environment(id, &from)?;
                let body = json!({ "name": new_name, "generatedDomains": !no_domains, "copyData": copy_data });
                let r = api.post(&format!("/environments/{}/clone", p(from.s("id"))), &body)?;
                if out.json || self.out.json {
                    return ui::json(&r);
                }
                ui::success(&format!(
                    "Cloned {} into {}: {} service(s), {} variable(s), {} shared variable(s), {} domain(s).",
                    from.s("name"),
                    ui::bold(&new_name),
                    r.list("services").len(),
                    r.int("variables"),
                    r.int("sharedVariables"),
                    r.int("domains")
                ));
                r.texts("notes").iter().for_each(|n| ui::info(&format!("  {n}")));
                if r.yes("copyingData") {
                    ui::info("The databases are copying their data now.");
                }
                ui::line(&ui::dim(&format!("Nothing is deployed yet. Deploy it with `serve environments deploy {}`.", quoted(&new_name))));
                Ok(())
            }
            Some(EnvironmentsCommand::Deploy { name }) => {
                is_list_only(self.out.json)?;
                let env = app.find_environment(id, &name)?;
                let count = api.post(&format!("/environments/{}/deploy", p(env.s("id"))), &empty())?.int("count");
                if count == 0 {
                    ui::info(&format!("{} has no services to deploy.", env.s("name")));
                    return Ok(());
                }
                ui::success(&format!("Queued {count} deployment(s) in {}.", ui::bold(env.s("name"))));
                ui::line(&ui::dim(&format!("See them with `serve services --project {}`, and follow one with `serve logs --build -f --service <id>`.", quoted(project.s("name")))));
                Ok(())
            }
        }
    }
}

fn list_environments(app: &App, project: &Value, link: Option<&Link>, json: bool) -> Result {
    let all = app.api()?.environments(project.s("id"))?;
    if json {
        return ui::json(&all.into());
    }
    let services = app.api()?.services(project.s("id"), "")?;
    let count = counts(&services);
    ui::line(&ui::dim(&format!("Project {}", project.s("name"))));
    let rows = all.iter().map(|e| {
        let linked = if link.is_some_and(|l| l.environment_id == e.s("id")) { ui::out_dim(" (linked)") } else { String::new() };
        vec![format!("{}{linked}", e.s("name")), count.get(e.s("id")).unwrap_or(&0).to_string(), e.s("id").into()]
    });
    ui::table(&["NAME", "SERVICES", "ID"], rows.collect());
    Ok(())
}

/// An environment by its name or id in a project, or as project/environment: then the other project's name comes along.
pub fn find_place(app: &App, project: &str, name: &str) -> Result<(Value, Option<String>)> {
    match (app.find_environment(project, name), name.split_once('/')) {
        (Ok(env), _) => Ok((env, None)),
        (Err(_), Some((p, e))) if !p.is_empty() && !e.is_empty() => {
            let other = app.find_project(p)?;
            Ok((app.find_environment(other.s("id"), e)?, Some(other.s("name").to_owned())))
        }
        (Err(e), _) => bail!(e),
    }
}
