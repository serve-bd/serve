//! Logging in and out, and the logins there are.

use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use reqwest::Method;
use serde_json::{Value, json};

use crate::{
    VERSION,
    api::{ApiError, Ask, Json, is_passing, is_status, p},
    app::{App, or},
    config::{self, Context, Host, LOCAL, address, host_of, var},
    errors::{Result, need_choice, usage},
    ui,
};

/// Log in to a Serve dashboard
///
/// This opens the dashboard in your browser, where you approve this computer and pick the organization. The login is saved as
/// a context named after the host, and becomes the current one.
///
/// With --token, an API token made on the dashboard's Keys & tokens page is saved instead, without the browser.
///
/// On a machine that runs Serve, the CLI signs in to it by itself (as root): that is the "local" context. --local switches
/// back to it after logging in elsewhere.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve login https://serve.example.com\n  serve login serve.example.com --token srv_...\n  sudo serve login --local")]
pub struct Login {
    /// The dashboard's address
    url: Option<String>,
    /// Save this API token instead of logging in with the browser
    #[arg(long)]
    token: Option<String>,
    /// Name of the context to save (default: the host)
    #[arg(long)]
    name: Option<String>,
    /// Print the approval link without opening the browser
    #[arg(long)]
    no_browser: bool,
    /// Use this server's Serve again (the automatic "local" context)
    #[arg(long)]
    local: bool,
}

impl Login {
    pub fn run(self, app: &App) -> Result {
        if self.local {
            if self.url.is_some() || self.token.is_some() {
                return Err(usage("--local takes no URL or token"));
            }
            return use_local(app);
        }
        let url = match self.url {
            Some(u) => u,
            None => {
                let here = matches!(config::host(), Host::Found(_));
                if here
                    && need_choice(
                        ui::select("Sign in to", vec![("This server's Serve (automatic)".into(), true), ("Another instance (enter its URL)".into(), false)]),
                        "pass --local for this server's Serve, or the address of another: serve login https://serve.example.com",
                    )?
                {
                    return use_local(app);
                }
                let known = {
                    let c = app.config()?.borrow();
                    c.find(&c.current).map(|c| c.url.clone())
                };
                match known.or_else(|| var("SERVE_URL")).filter(|_| !here) {
                    Some(u) => u,
                    None => need_choice(ui::input("Address of your Serve dashboard", "https://serve.example.com", ""), "pass the address: serve login https://serve.example.com")?,
                }
            }
        };
        sign_in(app, &address(&url)?, self.token.as_deref(), self.name.as_deref(), self.no_browser).map(drop)
    }
}

/// Logs in with the browser or a token, saves the login and makes it the current one.
pub fn sign_in(app: &App, url: &str, token: Option<&str>, name: Option<&str>, no_browser: bool) -> Result<Context> {
    if name == Some(LOCAL) {
        return Err(usage(format!("the name \"{LOCAL}\" is kept for this server's own Serve. Pick another --name")));
    }
    let insecure = app.is_insecure();
    let token = match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => t.to_owned(),
        None => with_browser(app, url, no_browser)?,
    };
    let me = app.client_for(url, &token, insecure)?.me().map_err(|e| if is_status(&e, 401) { anyhow!("this token is not valid for {url}") } else { e })?;
    let (user, org) = (&me["user"], &me["organization"]);
    let mut config = app.config()?.borrow_mut();
    let login = Context {
        name: name.map_or_else(|| config.name_for(url, org.s("id"), org.s("name")), str::to_owned),
        url: url.into(),
        token,
        org_id: org.s("id").into(),
        org_name: org.s("name").into(),
        user_name: user.s("name").into(),
        user_email: user.s("email").into(),
        insecure,
        ..Context::default()
    };
    config.current.clone_from(&login.name);
    config.put(login.clone());
    config.save()?;
    ui::success(&format!("Logged in to {} as {}, organization {}.", ui::bold(&host_of(url)), ui::bold(or(&login.user_name, &login.user_email)), ui::bold(&login.org_name)));
    ui::line(&ui::dim(&format!("Saved as context \"{}\" in {}", login.name, config.path().display())));
    Ok(login)
}

/// Makes this machine's own Serve the current login again.
fn use_local(app: &App) -> Result {
    let login = config::host_context()?;
    let mut api = app.client_for(&login.url, &login.token, app.is_insecure())?;
    api.down = Some(format!("Serve on this machine is not answering at {}. Is it running?", login.url));
    api.me()?;
    let mut config = app.config()?.borrow_mut();
    config.host_auto_login = Some(true);
    config.current = LOCAL.into();
    config.save()?;
    ui::success(&format!("Using this server's Serve, signed in as {}, organization {}.", ui::bold(or(&login.user_email, &login.user_name)), ui::bold(&login.org_name)));
    Ok(())
}

fn hostname() -> String {
    let said = || Command::new("hostname").output().ok().and_then(|o| String::from_utf8(o.stdout).ok());
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok().or_else(|| var("COMPUTERNAME")).or_else(said);
    name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| crate::os().into())
}

/// The approval in the browser. Gives the new token.
fn with_browser(app: &App, url: &str, no_browser: bool) -> Result<String> {
    let api = app.client_for(url, "", app.is_insecure())?;
    let start = api.post("/api/cli/login", &json!({ "client": hostname(), "version": VERSION })).map_err(|e| {
        if [404, 401, 405].iter().any(|s| is_status(&e, *s)) {
            anyhow!("This Serve is older than the CLI login. Update it, or use serve login --token (make a token on the Keys & tokens page of {url})")
        } else {
            e
        }
    })?;
    let (device, code) = (start.s("deviceCode"), start.s("userCode"));
    if device.is_empty() || code.is_empty() {
        bail!("the server's answer to the login request is missing fields. Is this a Serve dashboard?");
    }
    // At the address that was given: the public one that the server names can be another.
    let page = format!("{url}/cli/login?code={}", p(code));
    ui::info(&format!("\n  Your code: {}\n  Approve this computer at: {}\n", ui::bold(&ui::cyan(code)), ui::bold(&page)));
    if !no_browser && can_open() && open(&page) {
        ui::line(&ui::dim("Opened your browser. Check that it shows the same code."));
    }
    let until = Instant::now() + Duration::from_secs(u64::try_from(start.int("expiresIn")).unwrap_or(0).max(60));
    let mut pause = Duration::from_secs(u64::try_from(start.int("interval")).unwrap_or(0).max(1));
    const WAITING: &str = "Waiting for you to approve in the browser...";
    if !ui::err_is_terminal() {
        ui::info(WAITING);
    }
    let _wheel = ui::Spinner::new(WAITING);
    let ask = json!({ "deviceCode": device });
    loop {
        std::thread::sleep(pause);
        if Instant::now() > until {
            bail!("the code expired before it was approved. Run `serve login` again");
        }
        let said = api.call(Method::POST, "/api/cli/login/poll", Ask { json: Some(&ask), no_retry: true, ..Ask::default() });
        let e = match said {
            Ok(r) if r.s("status") == "approved" && !r.s("token").is_empty() => return Ok(r.s("token").to_owned()),
            Ok(_) => continue,
            Err(e) => e,
        };
        match e.downcast_ref::<ApiError>() {
            Some(a) if a.status == 403 || a.body.s("status") == "denied" => bail!("the login was denied in the browser"),
            Some(a) if a.status == 410 || a.body.s("status") == "expired" => bail!("the code expired or was already used. Run `serve login` again"),
            // It says how often it may be asked.
            Some(a) if a.status == 429 => pause = u64::try_from(a.body.int("interval")).ok().filter(|n| *n > 0).map_or(pause + Duration::from_secs(1), Duration::from_secs),
            _ if is_passing(&e) => {}
            _ => return Err(e),
        }
    }
}

/// Whether this person sits at a machine with a browser.
pub fn can_open() -> bool {
    if var("SSH_CONNECTION").is_some() || var("SSH_TTY").is_some() {
        return false;
    }
    cfg!(any(windows, target_os = "macos")) || var("DISPLAY").is_some() || var("WAYLAND_DISPLAY").is_some()
}

pub fn open(url: &str) -> bool {
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    Command::new(program).args(args).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}

/// Log out and revoke the token
///
/// Removes the login (the current one, or the named context) and revokes its token on the dashboard.
#[derive(Args)]
pub struct Logout {
    /// The login to remove
    #[arg(value_name = "CONTEXT")]
    login: Option<String>,
    /// Remove the login here but keep the token working
    #[arg(long)]
    keep_token: bool,
}

impl Logout {
    pub fn run(self, app: &App) -> Result {
        let asked = self.login.or_else(|| app.flags.context.clone());
        if asked.is_none() && var("SERVE_TOKEN").is_some() {
            bail!("SERVE_TOKEN is set, so there is no saved login to remove. Unset SERVE_TOKEN");
        }
        let (name, login) = {
            let config = app.config()?.borrow();
            let name = asked.or_else(|| config.resolve(None, None).ok().map(|c| c.name)).unwrap_or_default();
            let login = config.find(&name).cloned();
            (name, login)
        };
        if name == LOCAL {
            return logout_local(app);
        }
        let Some(login) = login else {
            if name.is_empty() {
                bail!("you are not logged in");
            }
            bail!("there is no context named \"{name}\"");
        };
        let revoked = (!self.keep_token).then(|| {
            let api = app.client_for(&login.url, &login.token, login.insecure || app.is_insecure())?;
            let me = api.me()?;
            api.delete(&format!("/tokens/{}", p(me["token"].s("id"))))
        });
        let mut config = app.config()?.borrow_mut();
        config.remove(&name);
        config.save()?;
        match revoked {
            Some(Ok(_)) => ui::success(&format!("Logged out of {name} and revoked its token.")),
            None => ui::success(&format!("Logged out of {name}. The token still works.")),
            Some(Err(e)) => {
                ui::success(&format!("Logged out of {name} here."));
                ui::warn(&format!("Could not revoke the token on {}: {e}. Revoke it in Keys & tokens.", login.url));
            }
        }
        if !config.current.is_empty() {
            ui::line(&ui::dim(&format!("Now using context {}.", config.current)));
        }
        Ok(())
    }
}

/// Stops the automatic use of this machine's Serve. Its file stays: it is the server's.
fn logout_local(app: &App) -> Result {
    let mut config = app.config()?.borrow_mut();
    config.host_auto_login = Some(false);
    if config.find(&config.current).is_none() {
        config.current = config.contexts.first().map(|c| c.name.clone()).unwrap_or_default();
    }
    config.save()?;
    ui::success("Signed out of this server's Serve. The CLI no longer uses it by itself.");
    ui::line(&ui::dim("Log in to another instance with `serve login <url>`, or come back with `serve login --local`."));
    Ok(())
}

/// Show the login in use
#[derive(Args)]
pub struct Whoami {
    /// Print JSON
    #[arg(long)]
    json: bool,
}

impl Whoami {
    pub fn run(self, app: &App) -> Result {
        let (me, login) = (app.api()?.me()?, app.login()?);
        if self.json {
            return ui::json(&json!({ "url": login.url, "context": login.name, "me": me }));
        }
        let (user, org) = (&me["user"], &me["organization"]);
        ui::pairs([
            ("User", format!("{} <{}>", user.s("name"), user.s("email")).trim().to_owned()),
            ("Organization", format!("{} ({})", org.s("name"), if me.yes("admin") { "admin" } else { "member" })),
            ("Dashboard", login.url.clone()),
            ("Context", login.name.clone()),
            ("Token", me["token"].s("name").to_owned()),
        ]);
        Ok(())
    }
}

/// List and switch logins
///
/// A context is one login: a dashboard, a token and an organization. One is current; --context picks another for a single
/// command.
#[derive(Subcommand)]
pub enum Contexts {
    /// List the contexts
    #[command(visible_alias = "list")]
    Ls {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Make a context the current one (local: this server's Serve)
    Use { name: String },
    /// Remove a context (the token keeps working; use logout to revoke it)
    #[command(visible_alias = "remove")]
    Rm { name: String },
}

impl Contexts {
    pub fn run(self, app: &App) -> Result {
        match self {
            Self::Ls { json } => list(app, json),
            Self::Use { name } if name == LOCAL => use_local(app),
            Self::Use { name } => {
                let mut config = app.config()?.borrow_mut();
                if config.find(&name).is_none() {
                    bail!("there is no context named \"{name}\". See `serve context ls`");
                }
                config.current.clone_from(&name);
                config.save()?;
                ui::success(&format!("Now using {name}."));
                Ok(())
            }
            Self::Rm { name } if name == LOCAL => logout_local(app),
            Self::Rm { name } => {
                let mut config = app.config()?.borrow_mut();
                if !config.remove(&name) {
                    bail!("there is no context named \"{name}\"");
                }
                config.save()?;
                ui::success(&format!("Removed {name}."));
                Ok(())
            }
        }
    }
}

fn list(app: &App, as_json: bool) -> Result {
    let config = app.config()?.borrow();
    let host = match config::host() {
        Host::Found(c) => Some(c),
        _ => None,
    };
    let current = config.resolve(None, None).ok().filter(|c| !c.from_env).map(|c| c.name).unwrap_or_default();
    if as_json {
        let own = host.iter().map(|h| {
            json!({ "name": LOCAL, "url": h.url, "organization": h.org_name, "user": h.user_email, "current": current == LOCAL, "automatic": true, "enabled": config.uses_host() })
        });
        let saved = config.contexts.iter().map(|c| json!({ "name": c.name, "url": c.url, "organization": c.org_name, "user": c.user_email, "current": c.name == current }));
        return ui::json(&Value::Array(own.chain(saved).collect()));
    }
    if config.contexts.is_empty() && host.is_none() {
        ui::info("No logins yet. Run `serve login <url>`.");
        return Ok(());
    }
    let row = |c: &Context, note: &str| vec![format!("{}{}{note}", if c.name == current { "* " } else { "  " }, c.name), c.url.clone(), c.org_name.clone(), c.user_email.clone()];
    let note = if config.uses_host() { "(this server's Serve, automatic)" } else { "(this server's Serve, off: serve login --local)" };
    let own = host.iter().map(|h| row(h, &format!("  {}", ui::out_dim(note))));
    ui::table(&["  NAME", "URL", "ORGANIZATION", "USER"], own.chain(config.contexts.iter().map(|c| row(c, ""))).collect());
    Ok(())
}
