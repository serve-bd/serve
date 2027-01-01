//! Scheduled tasks of a service.

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, PAUSE, confirm_name, deploy::trigger, is_list_only, of_service, seconds, short, took};
use crate::{
    api::{Json, empty, p},
    app::{App, Kind, or},
    errors::{Result, usage},
    text::Cleaner,
    ui,
};

/// List, create and run the service's scheduled tasks
///
/// List, create, change and run the service's scheduled tasks: commands run in the service's container on a cron schedule (like
/// "0 3 * * *" for 3:00 every night, in the server's time).
#[derive(Args)]
#[command(after_help = "Examples:\n  serve tasks\n  serve tasks create cleanup --schedule \"0 3 * * *\" --command \"npm run cleanup\"\n  serve tasks run cleanup --wait")]
pub struct Tasks {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<TasksCommand>,
}

#[derive(Subcommand)]
enum TasksCommand {
    /// List the service's scheduled tasks
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Create a scheduled task
    ///
    /// Create a scheduled task: a command run in the service's container on a cron schedule. The command can also come after --, so it
    /// needs no quotes of its own.
    #[command(
        after_help = "Examples:\n  serve tasks create cleanup --schedule \"0 3 * * *\" --command \"npm run cleanup\"\n  serve tasks create report --schedule \"*/15 * * * *\" -- node scripts/report.js --since 15m"
    )]
    Create {
        name: String,
        #[command(flatten)]
        fields: Fields,
        /// Create it turned off
        #[arg(long)]
        disabled: bool,
        /// The command, in place of --command
        #[arg(last = true)]
        words: Vec<String>,
    },
    /// Change a scheduled task, or turn it on or off
    ///
    /// Change a scheduled task. Only the flags you pass change. --enable and --disable turn it on or off.
    #[command(
        after_help = "Examples:\n  serve tasks set cleanup --schedule \"30 4 * * *\"\n  serve tasks set cleanup --disable\n  serve tasks set cleanup --command \"npm run cleanup -- --all\" --timeout 2h"
    )]
    Set {
        task: String,
        /// A new name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        fields: Fields,
        /// Turn it on
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Turn it off (it stays, and can still be run by hand)
        #[arg(long)]
        disable: bool,
    },
    /// Run a scheduled task now
    ///
    /// Run a scheduled task now, once, in the service's container. With --wait the CLI waits for it to end, prints its output and exits
    /// with 1 when it failed.
    #[command(after_help = "Examples:\n  serve tasks run cleanup\n  serve tasks run cleanup --wait")]
    Run {
        task: String,
        /// Wait for it to end and print its output
        #[arg(long, short)]
        wait: bool,
    },
    /// List the recent runs of a task
    ///
    /// List the last 50 runs of a scheduled task, newest first. --last prints the output of the newest one.
    #[command(after_help = "Examples:\n  serve tasks runs cleanup\n  serve tasks runs cleanup --last")]
    Runs {
        task: String,
        /// Print the output of the newest run
        #[arg(long)]
        last: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Delete a scheduled task
    ///
    /// Delete a scheduled task and its run history. Asks for the task's name unless you pass --yes. To only pause it, use `serve tasks
    /// set <task> --disable`.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve tasks rm cleanup\n  serve tasks rm cleanup --yes")]
    Rm {
        task: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Args, Default)]
struct Fields {
    /// When it runs, as a cron expression like "0 3 * * *"
    #[arg(long, value_name = "CRON")]
    schedule: Option<String>,
    /// The command to run in the container
    #[arg(long)]
    command: Option<String>,
    /// For a compose stack: the service to run it in
    #[arg(long, value_name = "SERVICE")]
    compose_service: Option<String>,
    /// Stop it after this long (like 30m; default 1h)
    #[arg(long, value_name = "DURATION", value_parser = timeout)]
    timeout: Option<i64>,
}

fn timeout(text: &str) -> Result<i64, String> {
    seconds(text).and_then(|n| if (10..=86400).contains(&n) { Ok(n) } else { Err("must be from 10s to 24h".into()) })
}

impl Fields {
    fn body(self) -> Result<Value> {
        let mut body = empty();
        if let Some(s) = self.schedule {
            if s.split_whitespace().count() < 5 {
                return Err(usage("--schedule needs five cron fields, like \"0 3 * * *\" (minute hour day month weekday). Quote it"));
            }
            body["schedule"] = s.into();
        }
        if let Some(c) = self.command {
            if c.trim().is_empty() {
                return Err(usage("--command cannot be empty"));
            }
            body["command"] = c.into();
        }
        if let Some(s) = self.compose_service {
            body["composeService"] = if s.is_empty() { Value::Null } else { s.into() };
        }
        if let Some(n) = self.timeout {
            body["timeoutSeconds"] = n.into();
        }
        Ok(body)
    }
}

fn of(app: &App, s: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&format!("/services/{}/tasks", p(s.s("id"))), "tasks")
}

fn find(app: &App, name: &str) -> Result<Value> {
    let s = app.target(Kind::Any)?;
    of_service(of(app, &s)?, name, s.s("name"), "task")
}

fn runs(app: &App, task: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&format!("/tasks/{}/runs", p(task.s("id"))), "runs")
}

fn print_output(run: &Value) -> bool {
    let text = run.s("output").trim_end_matches('\n');
    if !text.is_empty() {
        ui::out(&Cleaner::new(ui::has_color()).clean(text));
    }
    !text.is_empty()
}

impl Tasks {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.out.json),
            Some(TasksCommand::Ls(out)) => return list(app, out.json || self.out.json),
            Some(c) => c,
        };
        if !matches!(command, TasksCommand::Runs { .. }) {
            is_list_only(self.out.json)?;
        }
        match command {
            TasksCommand::Ls(_) => Ok(()),
            TasksCommand::Create { name, mut fields, disabled, words } => {
                if !words.is_empty() {
                    if fields.command.is_some() {
                        return Err(usage("give the command once: with --command or after --"));
                    }
                    fields.command = Some(words.join(" "));
                }
                let mut body = fields.body()?;
                if body["schedule"].is_null() {
                    return Err(usage("pass --schedule, like --schedule \"0 3 * * *\""));
                }
                if body["command"].is_null() {
                    return Err(usage("pass --command, or the command after --"));
                }
                body["name"] = name.clone().into();
                if disabled {
                    body["enabled"] = false.into();
                }
                let s = app.target(Kind::Any)?;
                app.api()?.post(&format!("/services/{}/tasks", p(s.s("id"))), &body)?;
                let off = if disabled { " (off)" } else { "" };
                ui::success(&format!("Created the task {} on {}{off}: {}.", ui::bold(&name), s.s("name"), body.s("schedule")));
                Ok(())
            }
            TasksCommand::Set { task, name, fields, enable, disable } => {
                let mut body = fields.body()?;
                if let Some(n) = name {
                    if n.trim().is_empty() {
                        return Err(usage("--name cannot be empty"));
                    }
                    body["name"] = n.into();
                }
                let is_switch = body == empty();
                if is_switch && !enable && !disable {
                    return Err(usage("nothing to change: pass at least one flag (see --help)"));
                }
                let t = find(app, &task)?;
                // New settings turn a task on unless the request says otherwise.
                body["enabled"] = if enable || disable { enable } else { t.yes("enabled") }.into();
                let r = app.api()?.patch(&format!("/tasks/{}", p(t.s("id"))), &body)?;
                let name = ui::bold(or(r["task"].s("name"), t.s("name")));
                ui::success(&match is_switch {
                    true => format!("Turned {name} {}.", if enable { "on" } else { "off" }),
                    false => format!("Updated the task {name}."),
                });
                Ok(())
            }
            TasksCommand::Run { task, wait } => {
                let t = find(app, &task)?;
                let r = app.api()?.post(&format!("/tasks/{}/run", p(t.s("id"))), &empty())?;
                if wait {
                    return wait_for(app, &t, r.s("id"));
                }
                ui::success(&format!("Started {}.", ui::bold(t.s("name"))));
                ui::line(&ui::dim(&format!("See how it went with `serve tasks runs {}`.", t.s("name"))));
                Ok(())
            }
            TasksCommand::Runs { task, last, out } => list_runs(app, &find(app, &task)?, last, out.json || self.out.json),
            TasksCommand::Rm { task, yes } => {
                let t = find(app, &task)?;
                confirm_name("a task", t.s("name"), yes)?;
                app.api()?.delete(&format!("/tasks/{}", p(t.s("id"))))?;
                ui::success(&format!("Deleted the task {}.", ui::bold(t.s("name"))));
                Ok(())
            }
        }
    }
}

fn list(app: &App, json: bool) -> Result {
    let s = app.target(Kind::Any)?;
    let all = of(app, &s)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("{} has no scheduled tasks. Add one with `serve tasks create <name> --schedule \"0 3 * * *\" --command \"...\"`.", s.s("name")));
        return Ok(());
    }
    let rows = all.iter().map(|t| {
        let last = t.text("lastRunAt").map_or_else(|| ui::out_dim("never"), |at| format!("{} {}", ui::ago(at), ui::status(t.s("lastStatus"))).trim_end().to_owned());
        vec![t.s("name").into(), t.s("schedule").into(), if t.yes("enabled") { "on".into() } else { ui::out_dim("off") }, short(t.s("command"), 48), last]
    });
    ui::table(&["NAME", "SCHEDULE", "ON", "COMMAND", "LAST RUN"], rows.collect());
    Ok(())
}

fn wait_for(app: &App, task: &Value, id: &str) -> Result {
    let wheel = ui::Spinner::new(&format!("Running {}...", task.s("name")));
    let run = loop {
        let all = runs(app, task)?;
        let run = if id.is_empty() { all.into_iter().next() } else { all.into_iter().find(|r| r.s("id") == id) };
        if let Some(r) = run.filter(|r| r.s("status") != "running") {
            break r;
        }
        std::thread::sleep(PAUSE);
    };
    drop(wheel);
    print_output(&run);
    if run.s("status") != "success" {
        let code = run["exitCode"].as_i64().map(|c| format!(" (exit code {c})")).unwrap_or_default();
        bail!("{} failed{code}", task.s("name"));
    }
    ui::success(&format!("{} finished.", ui::bold(task.s("name"))));
    Ok(())
}

fn list_runs(app: &App, task: &Value, last: bool, json: bool) -> Result {
    let (all, name) = (runs(app, task)?, task.s("name"));
    if last {
        let Some(r) = all.first() else { bail!("{name} has not run yet") };
        if json {
            return ui::json(r);
        }
        ui::line(&ui::dim(&format!("{}, {}, {}", ui::ago(r.s("startedAt")), trigger(r.s("trigger")), r.s("status"))));
        if !print_output(r) {
            ui::line(&ui::dim("(no output)"));
        }
        return Ok(());
    }
    if json {
        return ui::json(&json!(all));
    }
    if all.is_empty() {
        ui::info(&format!("{name} has not run yet. Run it now with `serve tasks run {name}`."));
        return Ok(());
    }
    let rows = all.iter().map(|r| {
        let code = r["exitCode"].as_i64().map(|c| c.to_string()).unwrap_or_default();
        vec![ui::ago(r.s("startedAt")), ui::status(r.s("status")), trigger(r.s("trigger")).into(), code, took(r, "startedAt", "finishedAt"), r.s("id").into()]
    });
    ui::table(&["STARTED", "STATUS", "TRIGGER", "EXIT", "TOOK", "ID"], rows.collect());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_what_was_typed() {
        let body = |schedule: &str| Fields { schedule: Some(schedule.into()), timeout: Some(90), ..Fields::default() }.body();
        assert_eq!(body("0 3 * * *").unwrap(), json!({ "schedule": "0 3 * * *", "timeoutSeconds": 90 }));
        assert!(body("0 3").is_err());
        assert!(timeout("5s").is_err() && timeout("25h").is_err() && timeout("2h") == Ok(7200));
    }
}
