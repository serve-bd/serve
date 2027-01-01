//! Read replicas of a database.

use std::{collections::HashMap, time::Duration};

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{at, target};
use crate::{
    api::{Json, empty, p},
    app::{App, find_server},
    commands::{Output, confirm_typed, confirm_yes, is_list_only, names_of},
    errors::Result,
    text::first_line,
    ui,
};

/// List, add, remove and promote read replicas of a database
///
/// List the read replicas of the database: their server, state (copying, following, stopped, failed) and how far behind they are.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve db replicas\n  serve db replicas postgres --json\n  serve db replicas add eu-2 -s postgres\n  serve db replicas rm 2 -s postgres")]
pub struct Replicas {
    #[arg(value_name = "DATABASE")]
    name: Option<String>,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<ReplicasCommand>,
}

#[derive(Subcommand)]
enum ReplicasCommand {
    /// Print the list (the same as replicas alone)
    #[command(visible_alias = "list")]
    Ls {
        #[arg(value_name = "DATABASE")]
        name: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Make a read replica the database
    ///
    /// Make a read replica the database, for when the database's server is lost. The database stops (if its server answers) and runs on the
    /// replica's server with the replica's data. Changes the replica had not received are lost; the other replicas copy the new database
    /// again.
    ///
    /// The replica is its id, or its server's name. Asks for the database's name unless --yes. The database is the linked one, or --service.
    #[command(after_help = "Examples:\n  serve db replicas promote r1 -s postgres")]
    Promote {
        replica: String,
        /// Do not ask for the database's name
        #[arg(long, short)]
        yes: bool,
    },
    /// Add read replicas to a database
    ///
    /// Add a read replica on each server named (a name or id; a server named twice gets two). A server must be the database's own, or share a
    /// private network with it. A replica copies the database, then follows it; apps read from READ_DATABASE_URL. MariaDB and MongoDB restart
    /// once, the first time, to be ready for replicas. The database is the linked one, or --service.
    #[command(after_help = "Examples:\n  serve db replicas add eu-2 -s postgres\n  serve db replicas add eu-2 us-1")]
    Add {
        #[arg(required = true, value_name = "SERVER")]
        servers: Vec<String>,
    },
    /// Remove a read replica and its copy
    ///
    /// Remove a read replica and its copy of the data. The replica is its id, or its server's name. Asks first unless --yes. The database is
    /// the linked one, or --service.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve db replicas rm 2 -s postgres\n  serve db replicas rm eu-2 --yes")]
    Rm {
        replica: String,
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
    },
}

fn of(app: &App, s: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&at(s, "database/replicas"), "replicas")
}

fn servers(app: &App) -> HashMap<String, String> {
    names_of(app, "/servers", "servers")
}

fn server_of<'a>(r: &'a Value, servers: &'a HashMap<String, String>) -> &'a str {
    servers.get(r.s("serverId")).map_or(r.s("serverId"), String::as_str)
}

/// By its id, or by its server.
fn find(all: &[Value], s: &Value, name: &str, servers: &HashMap<String, String>) -> Result<Value> {
    if let Some(r) = all.iter().find(|r| r.s("id") == name) {
        return Ok(r.clone());
    }
    let found: Vec<&Value> = all.iter().filter(|r| r.s("serverId") == name || server_of(r, servers).to_lowercase() == name.to_lowercase()).collect();
    match found[..] {
        [one] => Ok(one.clone()),
        [] => bail!("{0} has no replica \"{name}\". See `serve db replicas -s {0}`", s.s("name")),
        _ => bail!("{} has {} replicas on {name}. Name the replica by its id", s.s("name"), found.len()),
    }
}

/// The API replaces the whole list, so it is read right before: one that was added elsewhere in between stays.
fn save(app: &App, s: &Value, without: &str, more: &[String]) -> Result {
    let kept = of(app, s)?.into_iter().filter(|r| r.s("id") != without).map(|r| json!({ "id": r["id"], "serverId": r["serverId"] }));
    let all: Vec<Value> = kept.chain(more.iter().map(|id| json!({ "serverId": id }))).collect();
    app.api()?.put(&at(s, "database/replicas"), &json!({ "replicas": all })).map(drop)
}

impl Replicas {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.name, self.out.json),
            Some(ReplicasCommand::Ls { name, out }) => return list(app, name, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json)?;
        let s = target(app, None)?;
        let name = s.s("name");
        match command {
            ReplicasCommand::Ls { .. } => {}
            ReplicasCommand::Add { servers } => {
                let all = app.api()?.list("/servers", "servers")?;
                let ids: Vec<String> = servers.iter().map(|n| find_server(&all, n).map(|s| s.s("id").to_owned())).collect::<Result<_>>()?;
                save(app, &s, "", &ids)?;
                ui::success(&format!("Added {} read replica(s) to {}. They copy the database first: see `serve db replicas -s {name}`.", ids.len(), ui::bold(name)));
            }
            ReplicasCommand::Rm { replica, yes } => {
                let servers = servers(app);
                let r = find(&of(app, &s)?, &s, &replica, &servers)?;
                let (id, on) = (r.s("id"), server_of(&r, &servers));
                confirm_yes(&format!("Remove replica {id} of {name} on {on}, with its copy?"), "remove the replica", yes)?;
                save(app, &s, id, &[])?;
                ui::success(&format!("Removed replica {id} of {} on {on}.", ui::bold(name)));
            }
            ReplicasCommand::Promote { replica, yes } => {
                let servers = servers(app);
                let r = find(&of(app, &s)?, &s, &replica, &servers)?;
                let on = server_of(&r, &servers);
                if !yes {
                    ui::warn(&format!("{name} moves to {on} with the replica's data. Changes the replica had not received are lost."));
                }
                confirm_typed("promote the replica", name, yes)?;
                app.api()?.post(&at(&s, &format!("database/replicas/{}/promote", p(r.s("id")))), &empty())?;
                ui::success(&format!("Promoted the replica on {on}. {} is deploying there; see `serve status -s {name}`.", ui::bold(name)));
            }
        }
        Ok(())
    }
}

fn list(app: &App, name: Option<String>, json: bool) -> Result {
    let s = target(app, name)?;
    let all = of(app, &s)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("{0} has no read replicas. Add one with `serve db replicas add <server> -s {0}`.", s.s("name")));
        return Ok(());
    }
    let servers = servers(app);
    let rows = all.iter().map(|r| {
        let behind = r["lagSeconds"].as_f64().map(|n| ui::duration(Duration::from_secs_f64(n.max(0.0)))).unwrap_or_default();
        vec![r.s("id").into(), server_of(r, &servers).into(), ui::status(r.s("state")), behind, first_line(r.s("error")).into()]
    });
    ui::table(&["ID", "SERVER", "STATE", "BEHIND", "ERROR"], rows.collect());
    Ok(())
}
