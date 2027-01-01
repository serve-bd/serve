//! Tags, that group services across projects.

use std::collections::HashSet;

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, confirm_name, is_list_only, parts};
use crate::{
    api::{Json, empty, p},
    app::{App, Kind, is_named},
    errors::{ERROR, Exit, Result},
    ui,
};

/// List tags, tag the service, deploy every service of a tag
///
/// Tags group services across projects, like prod or team-api. List them, set the tags of the linked service, and deploy every
/// service that carries a tag at once.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve tags\n  serve tags set prod api\n  serve tags deploy prod")]
pub struct Tags {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<TagsCommand>,
}

#[derive(Subcommand)]
enum TagsCommand {
    /// List tags
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Set the tags of the service (new names become tags)
    ///
    /// Set the tags of the linked service (or --service). The list replaces the tags it had; names without a tag yet become new
    /// tags. --none removes every tag from the service.
    #[command(after_help = "Examples:\n  serve tags set prod\n  serve tags set prod team-api --service api\n  serve tags set --none")]
    Set {
        #[arg(value_name = "TAG", required_unless_present = "none", conflicts_with = "none")]
        tags: Vec<String>,
        /// Remove every tag from the service
        #[arg(long)]
        none: bool,
    },
    /// Create a tag
    ///
    /// Create a tag without putting it on a service yet. Names are up to 40 letters, numbers, dots, dashes or underscores.
    #[command(after_help = "Examples:\n  serve tags create prod --color red")]
    Create {
        name: String,
        /// The tag's color
        #[arg(long, value_parser = COLORS)]
        color: Option<String>,
    },
    /// Deploy every service that carries a tag
    ///
    /// Deploy every service that carries the tag (the ones this login can reach). Each deploy follows its project's rules: a deploy
    /// freeze skips it, a required approval holds it.
    #[command(after_help = "Examples:\n  serve tags deploy prod")]
    Deploy { tag: String },
    /// Delete a tag (the services stay)
    ///
    /// Delete a tag: it goes from every service, and its deploy hook stops working. The services stay. Asks for the tag's name
    /// unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve tags rm old\n  serve tags rm old --yes")]
    Rm {
        tag: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
}

const COLORS: [&str; 6] = ["gray", "red", "orange", "green", "blue", "purple"];

fn find(app: &App, name: &str) -> Result<Value> {
    let all = app.api()?.list("/tags", "tags")?;
    all.into_iter().find(|t| t.s("id") == name || is_named(t, name)).ok_or_else(|| anyhow!("there is no tag \"{name}\". See `serve tags`"))
}

impl Tags {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.out.json),
            Some(TagsCommand::Ls(out)) => return list(app, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json)?;
        match command {
            TagsCommand::Ls(_) => Ok(()),
            TagsCommand::Set { tags, .. } => {
                let mut seen = HashSet::new();
                let names: Vec<String> = tags.iter().flat_map(|t| parts(t)).filter(|t| seen.insert(t.to_lowercase())).collect();
                let s = app.target(Kind::Any)?;
                app.api()?.put(&format!("/services/{}/tags", p(s.s("id"))), &json!({ "tags": names }))?;
                let name = ui::bold(s.s("name"));
                ui::success(&if names.is_empty() { format!("Removed every tag from {name}.") } else { format!("Tagged {name}: {}.", names.join(", ")) });
                Ok(())
            }
            TagsCommand::Create { name, color } => {
                let mut body = json!({ "name": name });
                if let Some(c) = color {
                    body["color"] = c.into();
                }
                app.api()?.post("/tags", &body)?;
                ui::success(&format!("Created the tag {}.", ui::bold(&name)));
                Ok(())
            }
            TagsCommand::Deploy { tag } => {
                let t = find(app, &tag)?;
                let r = app.api()?.post(&format!("/tags/{}/deploy", p(t.s("id"))), &empty())?;
                let (queued, skipped) = (r.list("queued").len(), r.list("skipped"));
                if queued == 0 && skipped.is_empty() {
                    bail!("no service you can reach carries the tag {}", t.s("name"));
                }
                if queued > 0 {
                    ui::success(&format!("Deploying {queued} service(s) tagged {}.", ui::bold(t.s("name"))));
                }
                skipped.iter().for_each(|s| ui::warn(&format!("Skipped {}: {}", s.s("service"), s.s("reason"))));
                if queued == 0 {
                    return Err(Exit(ERROR, String::new()).into());
                }
                ui::line(&ui::dim("See them with `serve deployments --service <name>`, or in the dashboard."));
                Ok(())
            }
            TagsCommand::Rm { tag, yes } => {
                let t = find(app, &tag)?;
                let (name, count) = (t.s("name"), t.list("serviceIds").len());
                if count > 0 {
                    ui::warn(&format!("{name} is on {count} service(s); it goes from all of them."));
                }
                confirm_name("a tag", name, yes)?;
                app.api()?.delete(&format!("/tags/{}", p(t.s("id"))))?;
                ui::success(&format!("Deleted the tag {}.", ui::bold(name)));
                Ok(())
            }
        }
    }
}

fn list(app: &App, json: bool) -> Result {
    let api = app.api()?;
    let all = api.list("/tags", "tags")?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No tags yet. Tag the linked service with `serve tags set <tag>`.");
        return Ok(());
    }
    let services = api.services("", "").unwrap_or_default();
    let rows = all.iter().map(|t| {
        let mut on: Vec<String> =
            t.texts("serviceIds").into_iter().map(|id| services.iter().find(|s| s.s("id") == id).map_or_else(|| id.clone(), |s| s.s("name").to_owned())).collect();
        on.sort();
        vec![t.s("name").into(), t.s("color").into(), if on.is_empty() { ui::out_dim("none") } else { on.join(", ") }]
    });
    ui::table(&["TAG", "COLOR", "SERVICES"], rows.collect());
    Ok(())
}
