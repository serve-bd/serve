//! The logins inside a database.

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{at, is_private, target};
use crate::{
    api::{Json, empty, p},
    app::App,
    commands::{Output, confirm_name, confirm_yes, is_list_only},
    errors::{Result, usage},
    ui,
};

/// List, add and remove the users of a database
///
/// List the logins inside a running PostgreSQL, MySQL, MariaDB or MongoDB database, with the access Serve gave the ones it made. Logins of
/// Serve itself, of branches and of the database are shown but not changed here. Passwords are printed only by serve db users password and
/// url.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve db users\n  serve db users create reporting --access read\n  serve db users url reporting")]
pub struct Users {
    #[arg(value_name = "DATABASE")]
    name: Option<String>,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<UsersCommand>,
}

#[derive(Subcommand)]
enum UsersCommand {
    /// Print the list (the same as users alone)
    #[command(visible_alias = "list")]
    Ls {
        #[arg(value_name = "DATABASE")]
        name: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Add a user to a database
    ///
    /// Add a login to the database with a new random password. --access is read, readwrite (the default) or owner, on the databases named with
    /// --database (the main one by default). Print its password and connection string afterwards with serve db users url <user>. The database
    /// is the linked one, or --service.
    #[command(after_help = "Examples:\n  serve db users create reporting --access read\n  serve db users create etl -d app -d analytics -s postgres")]
    Create {
        user: String,
        /// What it may do
        #[arg(long, default_value = "readwrite", value_parser = ["read", "readwrite", "owner"])]
        access: String,
        /// A database to give access to (repeat for more; default: the main one)
        #[arg(long, short, value_name = "NAME")]
        database: Vec<String>,
    },
    /// Remove a user from a database
    ///
    /// Remove a login from the database. On PostgreSQL, what the user made is given to the main login first. Asks for the user's name unless
    /// --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve db users rm reporting\n  serve db users rm reporting -s postgres --yes")]
    Rm {
        user: String,
        /// Do not ask for the user's name
        #[arg(long, short)]
        yes: bool,
    },
    /// Give a database user a new password and print it
    ///
    /// Change the password of a login to a new random one, and print it with the connection strings. Whatever uses the old password stops
    /// working. Asks first unless --yes.
    #[command(after_help = "Examples:\n  serve db users password reporting\n  serve db users password reporting --yes --json")]
    Password {
        user: String,
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Print the connection string of a database user
    ///
    /// Print the connection string of a login Serve made (or gave a password). --public prints the one that works from outside, when the
    /// database has a public port or a domain.
    #[command(after_help = "Examples:\n  serve db users url reporting\n  serve db users url reporting --public")]
    Url {
        user: String,
        /// The address that works from outside the server
        #[arg(long)]
        public: bool,
    },
}

fn access_label(access: &str) -> &str {
    match access {
        "read" => "read only",
        "readwrite" => "read and write",
        "owner" => "full access",
        _ => "",
    }
}

impl Users {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.name, self.out.json),
            Some(UsersCommand::Ls { name, out }) => return list(app, name, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json && !matches!(command, UsersCommand::Password { .. }))?;
        let s = target(app, None)?;
        let (api, name) = (app.api()?, s.s("name"));
        match command {
            UsersCommand::Ls { .. } => {}
            UsersCommand::Create { user, access, database } => {
                let mut on = database;
                if on.is_empty() {
                    on.push(s["database"].text("database").ok_or_else(|| usage("name the database to give access to with --database"))?.to_owned());
                }
                api.post(&at(&s, "users"), &json!({ "username": user, "access": access, "databases": on }))?;
                ui::success(&format!("Added the user {} to {name} ({} on {}).", ui::bold(&user), access_label(&access), on.join(", ")));
                ui::line(&ui::dim(&format!("Print its connection string with `serve db users url {user} -s {name}`.")));
            }
            UsersCommand::Rm { user, yes } => {
                confirm_name("a user", &user, yes)?;
                api.delete(&at(&s, &format!("users/{}", p(&user))))?;
                ui::success(&format!("Removed the user {} from {name}.", ui::bold(&user)));
            }
            UsersCommand::Password { user, yes, out } => {
                confirm_yes(&format!("Change the password of {user} in {name}? The old one stops working."), "change the password", yes)?;
                let r = api.post(&at(&s, &format!("users/{}/password", p(&user))), &empty())?;
                let u = &r["user"];
                if out.json || self.out.json {
                    return ui::json(u);
                }
                ui::success(&format!("Changed the password of {}.", ui::bold(&user)));
                ui::pairs([("Password", u.s("password").into()), ("URL", u.s("privateUrl").into()), ("Public URL", u.s("publicUrl").into())]);
            }
            UsersCommand::Url { user, public } => {
                let u = api.one(&at(&s, &format!("users/{}/connection", p(&user))), "user")?;
                if !public {
                    ui::out(u.s("privateUrl"));
                } else if let Some(url) = u.text("publicUrl") {
                    ui::out(url);
                } else {
                    return Err(is_private(&s));
                }
            }
        }
        Ok(())
    }
}

fn list(app: &App, name: Option<String>, json: bool) -> Result {
    let s = target(app, name)?;
    let r = app.api()?.get(&at(&s, "users"))?;
    if json {
        return ui::json(&r);
    }
    let note = |u: &Value| match u.text("protectedReason") {
        Some(why) => why.to_owned(),
        None if !u.yes("managed") => "made outside Serve".into(),
        None if !u.yes("knowsPassword") => "password not known to Serve".into(),
        None => String::new(),
    };
    let rows = r.list("users").iter().map(|u| vec![u.s("username").into(), access_label(u.s("access")).into(), u.texts("databases").join(","), ui::out_dim(&note(u))]);
    ui::table(&["USER", "ACCESS", "DATABASES", ""], rows.collect());
    Ok(())
}
