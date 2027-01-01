//! Branches of a database: copies of its data in the same container.

use std::collections::HashMap;

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{at, data::text_or_stdin, target};
use crate::{
    api::{Json, empty, p},
    app::{App, or},
    commands::{Output, confirm_name, confirm_yes, is_list_only, wait_for},
    errors::{Result, usage},
    text::first_line,
    ui,
};

/// List, make, reset and delete branches of a database
///
/// List the branches of the database: copies of its data inside the same container, each with a login of its own. Apps reach one with
/// ${{<database>.branches.<name>.DATABASE_URL}}.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve db branches\n  serve db branches create staging --wait\n  serve db branches reset staging\n  serve db branches rm staging")]
pub struct Branches {
    #[arg(value_name = "DATABASE")]
    name: Option<String>,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<BranchesCommand>,
}

#[derive(Subcommand)]
enum BranchesCommand {
    /// Print the list (the same as branches alone)
    #[command(visible_alias = "list")]
    Ls {
        #[arg(value_name = "DATABASE")]
        name: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Make a branch: a copy of the database's data
    ///
    /// Make a branch: a copy of the database's data inside the same container, with a login of its own. --from copies another ready branch
    /// instead of the main data. --hide-personal-data runs the database's clean-up SQL on the copy (set it first with serve db branches
    /// cleanup-sql). --all-databases also copies every other database on the server. --wait waits until the copy is ready.
    #[command(after_help = "Examples:\n  serve db branches create staging --wait\n  serve db branches create demo --hide-personal-data -s postgres")]
    Create {
        name: String,
        /// Copy this branch (name or id) instead of the main data
        #[arg(long, value_name = "NAME")]
        from: Option<String>,
        /// Run the clean-up SQL on the copy
        #[arg(long)]
        hide_personal_data: bool,
        /// Also copy every other database on the server
        #[arg(long)]
        all_databases: bool,
        /// Wait until the branch is ready
        #[arg(long)]
        wait: bool,
    },
    /// Copy the data into a branch again
    ///
    /// Replace a branch's data with a fresh copy of the main database (or of the branch it was copied from). What was written to the branch
    /// is lost. Asks first unless --yes. --wait waits until the copy is ready.
    #[command(after_help = "Examples:\n  serve db branches reset staging --wait")]
    Reset {
        branch: String,
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
        /// Wait until the copy is ready
        #[arg(long)]
        wait: bool,
    },
    /// Delete a branch and its data
    ///
    /// Delete a branch, its data and its login. Branches copied from it stay (and copy the main data on their next reset) unless --children,
    /// which deletes them too. Asks for the branch's name unless --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve db branches rm staging\n  serve db branches rm staging --children --yes")]
    Rm {
        branch: String,
        /// Do not ask for the branch's name
        #[arg(long, short)]
        yes: bool,
        /// Also delete the branches copied from it
        #[arg(long)]
        children: bool,
    },
    /// Set the SQL that hides personal data in branches
    ///
    /// Set the clean-up SQL of the database: it runs on the copy of every branch made with --hide-personal-data, like "UPDATE users SET email
    /// = id || '@example.com';". - reads it from standard input. It replaces the SQL saved before; --clear removes it. Branches made already
    /// are not changed. The database is the linked one, or --service.
    #[command(
        after_help = "Examples:\n  serve db branches cleanup-sql \"UPDATE users SET email = id || '@example.com';\"\n  serve db branches cleanup-sql - < scrub.sql\n  serve db branches cleanup-sql --clear"
    )]
    CleanupSql {
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        sql: Option<String>,
        /// Remove the clean-up SQL
        #[arg(long)]
        clear: bool,
    },
}

fn of(app: &App, s: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&at(s, "branches"), "branches")
}

fn find(all: &[Value], s: &Value, name: &str) -> Result<Value> {
    let found = all.iter().find(|b| b.s("id") == name || b.s("name") == name);
    found.cloned().ok_or_else(|| anyhow!("{0} has no branch \"{name}\". See `serve db branches -s {0}`", s.s("name")))
}

/// The branches that were copied from one, and from those.
fn children<'a>(all: &'a [Value], id: &str) -> Vec<&'a str> {
    all.iter().filter(|b| b.s("sourceBranchId") == id).flat_map(|b| [vec![b.s("name")], children(all, b.s("id"))].concat()).collect()
}

fn wait(app: &App, s: &Value, id: &str, name: &str) -> Result {
    let hint = format!("see `serve db branches -s {}`", s.s("name"));
    let done =
        wait_for(app, &format!("Copying {} into {name}", s.s("name")), &hint, || Ok(Some(find(&of(app, s)?, s, id)?).filter(|b| matches!(b.s("status"), "ready" | "failed"))))?;
    match done {
        Some(b) if b.s("status") == "failed" => bail!("branch {name} failed: {}", or(b.s("error"), "see the dashboard")),
        Some(_) => ui::success(&format!("Branch {} of {} is ready.", ui::bold(name), s.s("name"))),
        None => {}
    }
    Ok(())
}

impl Branches {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.name, self.out.json),
            Some(BranchesCommand::Ls { name, out }) => return list(app, name, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json)?;
        match command {
            BranchesCommand::Ls { .. } => Ok(()),
            BranchesCommand::Create { name, from, hide_personal_data, all_databases, wait: waits } => {
                let s = target(app, None)?;
                let mut body = json!({ "name": name });
                for (key, on) in [("hidePersonalData", hide_personal_data), ("allDatabases", all_databases)] {
                    if on {
                        body[key] = true.into();
                    }
                }
                if let Some(from) = from {
                    body["sourceBranchId"] = find(&of(app, &s)?, &s, &from)?["id"].clone();
                }
                let r = app.api()?.post(&at(&s, "branches"), &body)?;
                match r.text("id") {
                    Some(id) if waits => wait(app, &s, id, &name),
                    _ => {
                        ui::success(&format!("Started branch {} of {1}. See `serve db branches -s {1}`.", ui::bold(&name), s.s("name")));
                        Ok(())
                    }
                }
            }
            BranchesCommand::Reset { branch, yes, wait: waits } => {
                let s = target(app, None)?;
                let b = find(&of(app, &s)?, &s, &branch)?;
                let question = format!("Copy the data into branch {} again? What was written to it is lost.", b.s("name"));
                confirm_yes(&question, "reset the branch", yes)?;
                app.api()?.post(&format!("/branches/{}/reset", p(b.s("id"))), &empty())?;
                if waits {
                    return wait(app, &s, b.s("id"), b.s("name"));
                }
                ui::success(&format!("Copying the data into branch {} again. See `serve db branches -s {}`.", ui::bold(b.s("name")), s.s("name")));
                Ok(())
            }
            BranchesCommand::Rm { branch, yes, children: with_children } => {
                let s = target(app, None)?;
                let all = of(app, &s)?;
                let b = find(&all, &s, &branch)?;
                let more = children(&all, b.s("id"));
                if with_children && !more.is_empty() {
                    ui::warn(&format!("This also deletes {}.", more.join(", ")));
                }
                confirm_name("a branch", b.s("name"), yes)?;
                app.api()?.delete_with(&format!("/branches/{}", p(b.s("id"))), &[("children", with_children.to_string())])?;
                ui::success(&format!("Deleted branch {} of {}.", ui::bold(b.s("name")), s.s("name")));
                Ok(())
            }
            BranchesCommand::CleanupSql { sql, clear } => {
                let sql = sql.map(|t| text_or_stdin(&t, "SQL")).transpose()?;
                if sql.as_ref().is_some_and(|t| t.trim().is_empty()) {
                    return Err(usage("the SQL is empty. Pass --clear to remove it"));
                }
                let s = target(app, None)?;
                app.api()?.put(&at(&s, "branches/cleanup-sql"), &json!({ "sql": sql }))?;
                let name = ui::bold(s.s("name"));
                ui::success(&if clear {
                    format!("Removed the clean-up SQL of {name}.")
                } else {
                    format!("Saved the clean-up SQL of {name}. Branches made with --hide-personal-data run it.")
                });
                Ok(())
            }
        }
    }
}

fn list(app: &App, name: Option<String>, json: bool) -> Result {
    let s = target(app, name)?;
    let all = of(app, &s)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("{0} has no branches. Make one with `serve db branches create <name> -s {0}`.", s.s("name")));
        return Ok(());
    }
    let names: HashMap<&str, &str> = all.iter().map(|b| (b.s("id"), b.s("name"))).collect();
    let rows = all.iter().map(|b| {
        let mut notes: Vec<String> = b.text("sourceBranchId").map(|id| format!("from {}", names.get(id).unwrap_or(&id))).into_iter().collect();
        let marks = [("personal data hidden", b.yes("personalDataHidden")), ("every database", b.yes("allDatabases")), ("preview", b.text("previewServiceId").is_some())];
        notes.extend(marks.iter().filter(|(_, on)| *on).map(|(t, _)| t.to_string()));
        let mut status = ui::status(b.s("status"));
        if b.s("status") == "failed" && b.text("error").is_some() {
            status += &format!(" {}", ui::out_dim(first_line(b.s("error"))));
        }
        let size = b["sizeBytes"].as_i64().map(ui::bytes).unwrap_or_default();
        vec![b.s("name").into(), status, b.s("database").into(), size, b.text("copiedAt").map(ui::ago).unwrap_or_default(), ui::out_dim(&notes.join(", "))]
    });
    ui::table(&["NAME", "STATUS", "DATABASE", "SIZE", "COPIED", ""], rows.collect());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_was_copied_from_a_branch() {
        let all = [json!({ "id": "1", "name": "a" }), json!({ "id": "2", "name": "b", "sourceBranchId": "1" }), json!({ "id": "3", "name": "c", "sourceBranchId": "2" })];
        assert_eq!(children(&all, "1"), ["b", "c"]);
        assert!(children(&all, "3").is_empty());
    }
}
