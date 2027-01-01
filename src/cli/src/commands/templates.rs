//! One-click templates.

use std::collections::BTreeMap;

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{
    InProject, Output, is_list_only,
    services::{follow_first, made, set_server},
};
use crate::{
    api::{Json, is_status, p},
    app::{App, or},
    complete,
    errors::{Result, usage},
    ui,
};

/// Browse one-click templates and deploy one
///
/// List the one-click templates: ready-made Docker Compose stacks. A search word keeps the templates whose name, id, category or
/// description has it.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve templates\n  serve templates analytics\n  serve templates show plausible\n  serve templates deploy plausible --env staging")]
pub struct Templates {
    search: Option<String>,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<TemplatesCommand>,
}

#[derive(Subcommand)]
enum TemplatesCommand {
    /// List the templates
    #[command(visible_alias = "list")]
    Ls {
        search: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Show a template: its values and, with --compose, its compose file
    #[command(visible_alias = "info", after_help = "Examples:\n  serve templates show plausible\n  serve templates show plausible --compose")]
    Show {
        id: String,
        /// Print only the compose file
        #[arg(long)]
        compose: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Create a stack from a template and deploy it
    ///
    /// Create a Docker Compose stack from a template in the linked project (or --project) and its environment (the linked one, --env,
    /// or production), then deploy it and follow the log.
    ///
    /// Passwords and secrets are generated, and addresses follow the stack's generated domain. --set KEY=value sets a value yourself;
    /// values the template leaves empty are asked for when there is a terminal.
    #[command(
        after_help = "Examples:\n  serve templates deploy plausible\n  serve templates deploy n8n --name automations --env staging\n  serve templates deploy umami --set APP_SECRET=... --no-wait"
    )]
    Deploy {
        id: String,
        #[command(flatten)]
        project: InProject,
        /// The stack's name (default: the template's)
        #[arg(long, short)]
        name: Option<String>,
        /// The server (name or id) to run it on (default: the one Serve runs on)
        #[arg(long, value_name = "NAME", add = complete::for_servers())]
        server: Option<String>,
        /// Set a value (repeat it for more)
        #[arg(long, value_name = "KEY=VALUE")]
        set: Vec<String>,
        /// Do not wait for the deployment to end
        #[arg(long)]
        no_wait: bool,
    },
}

/// How Serve fills in a value.
fn default_of(v: &Value) -> String {
    match v {
        _ if v.yes("publicUrl") => "the service's URL".into(),
        _ if v.yes("publicHost") => "the service's domain".into(),
        _ if v.text("serviceUrl").is_some() => format!("the URL of {}", v.s("serviceUrl")),
        _ if v.text("serviceHost").is_some() => format!("the domain of {}", v.s("serviceHost")),
        _ if v.text("generate").is_some() => "generated".into(),
        _ => or(v.s("value"), "(empty)").to_owned(),
    }
}

fn find(app: &App, id: &str) -> Result<Value> {
    match app.api()?.one(&format!("/templates/{}", p(id)), "template") {
        Err(e) if is_status(&e, 404) => bail!("there is no template \"{id}\". See `serve templates`"),
        other => other,
    }
}

impl Templates {
    pub fn run(self, app: &App) -> Result {
        match self.command {
            None => list(app, self.search, self.out.json),
            Some(TemplatesCommand::Ls { search, out }) => list(app, search, out.json || self.out.json),
            Some(TemplatesCommand::Show { id, compose, out }) => show(&find(app, &id)?, compose, out.json || self.out.json),
            Some(TemplatesCommand::Deploy { id, project, name, server, set, no_wait }) => {
                is_list_only(self.out.json)?;
                app.set_project(&project.project);
                deploy(app, &id, name, server, &set, no_wait)
            }
        }
    }
}

fn list(app: &App, search: Option<String>, json: bool) -> Result {
    let search = search.unwrap_or_default().trim().to_lowercase();
    let mut all = app.api()?.list("/templates", "templates")?;
    all.retain(|t| ["id", "name", "category", "description"].iter().any(|k| t.s(k).to_lowercase().contains(&search)));
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&if search.is_empty() { "No templates.".into() } else { format!("No template matches \"{search}\".") });
        return Ok(());
    }
    all.sort_by_cached_key(|t| t.s("name").to_lowercase());
    let about = |t: &str| if t.chars().count() > 60 { format!("{}…", t.chars().take(59).collect::<String>().trim()) } else { t.to_owned() };
    ui::table(
        &["ID", "NAME", "CATEGORY", "DESCRIPTION"],
        all.iter().map(|t| vec![t.s("id").into(), t.s("name").into(), t.s("category").into(), about(t.s("description"))]).collect(),
    );
    ui::line(&ui::dim("Deploy one with `serve templates deploy <id>`."));
    Ok(())
}

fn show(t: &Value, compose: bool, json: bool) -> Result {
    if json {
        return ui::json(t);
    }
    if compose {
        ui::out(t.s("compose").strip_suffix('\n').unwrap_or(t.s("compose")));
        return Ok(());
    }
    ui::out(&format!("{}  {}", ui::out_bold(t.s("name")), ui::out_dim(t.s("id"))));
    ui::out(t.s("description"));
    let access = if t.yes("hostAccess") { "uses the Docker socket or host paths: only admins of the Root organization can create it" } else { "" };
    ui::pairs([("Category", t.s("category").into()), ("Website", t.s("website").into()), ("Server access", access.into()), ("Note", t.s("note").into())]);
    if !t.list("vars").is_empty() {
        ui::out("");
        ui::table(&["VALUE", "DEFAULT", "ABOUT"], t.list("vars").iter().map(|v| vec![v.s("key").into(), default_of(v), v.s("label").into()]).collect());
    }
    ui::line(&ui::dim(&format!("Deploy it with `serve templates deploy {}` (--set KEY=value changes a value).", t.s("id"))));
    Ok(())
}

fn deploy(app: &App, id: &str, name: Option<String>, server: Option<String>, set: &[String], no_wait: bool) -> Result {
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for one in set {
        match one.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => values.insert(k.trim().into(), v.into()),
            _ => return Err(usage(format!("--set takes KEY=value, got \"{one}\""))),
        };
    }
    let t = find(app, id)?;
    let variables = t.list("vars");
    if let Some(k) = values.keys().find(|k| variables.iter().all(|v| v.s("key") != *k)) {
        let all = variables.iter().map(|v| v.s("key")).collect::<Vec<_>>().join(", ");
        return Err(usage(format!("{} has no value {k}. It has: {all}", t.s("name"))));
    }
    // What the template leaves empty is asked, as in the dashboard.
    for v in variables.iter().filter(|v| ui::is_interactive() && default_of(v) == "(empty)") {
        if !values.contains_key(v.s("key")) {
            let label = v.text("label").map_or_else(|| v.s("key").to_owned(), |l| format!("{l} ({})", v.s("key")));
            values.insert(v.s("key").into(), ui::input(&label, "", "")?);
        }
    }
    let (project, link) = app.scope()?;
    let env = app.default_environment(project.s("id"), link.as_ref())?;
    let name = name.filter(|n| !n.is_empty()).unwrap_or_else(|| t.s("name").to_owned());
    let mut body = json!({
        "type": "compose", "projectId": project["id"], "environmentId": env["id"], "name": name,
        "mode": "inline", "template": t["id"], "vars": values, "deploy": true,
    });
    set_server(app, &mut body, server.as_deref())?;
    if let Some(note) = t.text("note") {
        ui::info(note);
    }
    let api = app.api()?;
    let s = api.service(&made(&api.post("/services", &body)?, "stack")?)?;
    ui::success(&format!("Created {} from the {} template in {} / {}.", ui::bold(s.s("name")), t.s("name"), project.s("name"), env.s("name")));
    follow_first(app, &s, no_wait)?;
    let url = if no_wait { String::new() } else { app.url_of(&s) };
    if !url.is_empty() {
        ui::info(&format!("Open it at {url}"));
    }
    Ok(())
}
