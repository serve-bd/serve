//! How servers reach each other, and how Serve reaches them: private networks and Tailscale.

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, confirm_name, confirm_yes, is_list_only, names, needs, pick, servers};
use crate::{
    api::{Json, is_status, p},
    app::{App, is_named},
    complete,
    errors::{Result, usage},
    text::quoted,
    ui,
};

const ADMIN: &str = "an admin token (the admin permission)";

/// Private networks between servers: list, create, delete, join, leave
///
/// List the private networks: servers in the same network reach each other over WireGuard, and services on them can talk across servers. For
/// admins; in the Root organization every network, elsewhere the organization's own.
#[derive(Args)]
pub struct Networks {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<NetworksCommand>,
}

#[derive(Subcommand)]
enum NetworksCommand {
    /// List private networks and their servers
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Create a private network
    ///
    /// Create a private network, optionally with servers in it (--server, more than once). A server must have joined the private network
    /// first, from its page in the dashboard.
    #[command(after_help = "Examples:\n  serve networks create backend\n  serve networks create backend --server web-1 --server db-1")]
    Create {
        name: String,
        /// A server (name or id) to put in it; repeat for more
        #[arg(long, value_name = "NAME")]
        server: Vec<String>,
    },
    /// Delete a private network
    ///
    /// Delete a private network. Its servers stop reaching each other, unless they share another network. Asks for its name unless --yes.
    #[command(visible_aliases = ["remove", "delete"], after_help = "Examples:\n  serve networks rm backend")]
    Rm {
        #[arg(value_name = "NETWORK")]
        name: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
    /// Put a server in a private network
    ///
    /// Put a server in a private network (--network, or the only one). The server must have joined the private network first, from its
    /// Private network page in the dashboard.
    #[command(after_help = "Examples:\n  serve networks join web-1\n  serve networks join web-1 --network backend")]
    Join(Member),
    /// Take a server out of a private network
    ///
    /// Take a server out of a private network (--network, or the only one). It stops reaching the network's other servers, unless they share
    /// another network.
    #[command(after_help = "Examples:\n  serve networks leave web-1 --network backend")]
    Leave(Member),
}

#[derive(Args)]
struct Member {
    #[arg(add = complete::for_servers())]
    server: String,
    /// The private network (name or id); the only one by default
    #[arg(long, value_name = "NAME")]
    network: Option<String>,
}

fn all(app: &App) -> Result<Value> {
    needs(app.api()?.get("/private-networks"), ADMIN)
}

fn network(all: &[Value], name: Option<&str>) -> Result<Value> {
    match (name.filter(|n| !n.is_empty()), all) {
        (Some(name), _) => pick(all, name, "private network", "serve networks", &["name"]).cloned(),
        (None, []) => bail!("there is no private network yet. Create one with `serve networks create <name>`"),
        (None, [one]) => Ok(one.clone()),
        _ => Err(usage(format!("pass --network: {}", names(all)))),
    }
}

impl Networks {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.out.json),
            Some(NetworksCommand::Ls(out)) => return list(app, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json)?;
        let api = app.api()?;
        match command {
            NetworksCommand::Ls(_) => {}
            NetworksCommand::Create { name, server } => {
                let mut body = json!({ "name": name });
                if !server.is_empty() {
                    let v = all(app)?;
                    let ids = server.iter().map(|n| pick(v.list("servers"), n, "server", "serve networks", &["name"]).map(|s| s["id"].clone()));
                    body["serverIds"] = ids.collect::<Result<Vec<_>>>()?.into();
                }
                needs(api.post("/private-networks", &body), ADMIN)?;
                ui::success(&format!("Created the private network {name}."));
            }
            NetworksCommand::Rm { name, yes } => {
                let n = network(all(app)?.list("networks"), Some(&name))?;
                let name = n.s("name");
                if !n.list("servers").is_empty() {
                    ui::warn(&format!("{} stop reaching each other through {name}.", names(n.list("servers"))));
                }
                confirm_name(&format!("the private network {name}"), name, yes)?;
                needs(api.delete(&format!("/private-networks/{}", p(n.s("id")))), ADMIN)?;
                ui::success(&format!("Deleted the private network {name}."));
            }
            NetworksCommand::Join(m) => member(app, &m, true)?,
            NetworksCommand::Leave(m) => member(app, &m, false)?,
        }
        Ok(())
    }
}

fn list(app: &App, json: bool) -> Result {
    let v = all(app)?;
    if json {
        return ui::json(&v);
    }
    if v.list("networks").is_empty() {
        ui::info("No private networks yet. Create one with `serve networks create <name>`.");
    } else {
        let server = |s: &Value| format!("{}{}", s.s("name"), if s.yes("joined") { "" } else { " (not joined)" });
        let rows = v.list("networks").iter().map(|n| vec![n.s("name").into(), n.list("servers").iter().map(server).collect::<Vec<_>>().join(", "), n.s("id").into()]);
        ui::table(&["NETWORK", "SERVERS", "ID"], rows.collect());
    }
    let waiting: Vec<Value> = v.list("servers").iter().filter(|s| !s.yes("joined")).cloned().collect();
    if !waiting.is_empty() {
        ui::line(&ui::dim(&format!("Not joined yet: {}. A server joins from its Private network page in the dashboard.", names(&waiting))));
    }
    Ok(())
}

fn member(app: &App, Member { server, network: name }: &Member, joins: bool) -> Result {
    let v = all(app)?;
    let n = network(v.list("networks"), name.as_deref())?;
    let inside = n.list("servers");
    let found = pick(v.list("servers"), server, "server", "serve networks", &["name"]);
    // A server that the organization cannot see any more can still be taken out.
    let gone = inside.iter().find(|m| m.s("id") == server || is_named(m, server));
    let s = match (found, gone) {
        (Ok(s), _) => s,
        (Err(_), Some(m)) if !joins => m,
        (Err(e), _) => return Err(e),
    };
    let (is_in, name, network) = (inside.iter().any(|m| m["id"] == s["id"]), s.s("name"), n.s("name"));
    if joins == is_in {
        ui::info(&if joins { format!("{name} is in {network} already.") } else { format!("{name} is not in {network}.") });
        return Ok(());
    }
    if joins && !s.yes("joined") {
        bail!("{name} has not joined the private network yet. Join it from its Private network page in the dashboard first");
    }
    needs(app.api()?.put(&format!("/private-networks/{}/members", p(n.s("id"))), &json!({ "serverId": s["id"], "member": joins })), ADMIN)?;
    ui::success(&if joins { format!("Put {name} in {network}.") } else { format!("Took {name} out of {network}.") });
    Ok(())
}

/* Tailscale */

/// Tailscale: list tailnets, put servers in them or take them out
///
/// List the connected tailnets and the servers in each. Servers join the instance's tailnet, so this is for admins of the Root organization
/// (a token with the admin permission).
#[derive(Args)]
pub struct Tailscale {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<TailscaleCommand>,
}

#[derive(Subcommand)]
enum TailscaleCommand {
    /// List tailnets and the servers in them
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Show a server's place in the tailnet
    ///
    /// Show whether a server is in a tailnet: its address there, whether it is online, and a join command that has not run yet.
    #[command(after_help = "Examples:\n  serve tailscale status web-1")]
    Status {
        #[arg(add = complete::for_servers())]
        server: String,
        #[command(flatten)]
        out: Output,
    },
    /// Put a server in the tailnet
    ///
    /// Put a server in the tailnet. Serve installs Tailscale on it and joins it by itself (over SSH, or through the host for the dashboard's
    /// own machine), so the server must be reachable now.
    ///
    /// --command prints a join command to run on the server as root instead, for a server Serve cannot reach (or after it was reinstalled).
    /// Until it ran, Serve reaches the server as before.
    ///
    /// --tailnet picks the tailnet when several are connected. A server in another tailnet already is moved only with --force. Root admins
    /// only.
    #[command(after_help = "Examples:\n  serve tailscale join web-1\n  serve tailscale join web-1 --command\n  serve tailscale join web-1 --tailnet corp --force")]
    Join {
        #[arg(add = complete::for_servers())]
        server: String,
        /// The tailnet (name or id) when several are connected
        #[arg(long, value_name = "NAME")]
        tailnet: Option<String>,
        /// Print a join command to run on the server instead
        #[arg(long)]
        command: bool,
        /// With --command: the dashboard address the server calls (this instance's address by default)
        #[arg(long, value_name = "ADDRESS", requires = "command")]
        origin: Option<String>,
        /// Move a server that is in another tailnet
        #[arg(long)]
        force: bool,
    },
    /// Stop reaching a server through the tailnet
    ///
    /// Serve stops using the tailnet for a server and reaches it as before (its address or its tunnel). --remove-device also takes the
    /// machine out of the tailnet. A server that was added through Tailscale has no other address: remove the server instead. Root admins
    /// only.
    #[command(after_help = "Examples:\n  serve tailscale leave web-1\n  serve tailscale leave web-1 --remove-device --yes")]
    Leave {
        #[arg(add = complete::for_servers())]
        server: String,
        /// Also take the machine out of the tailnet
        #[arg(long)]
        remove_device: bool,
        /// Do not ask
        #[arg(long, short)]
        yes: bool,
    },
}

fn for_root<T>(r: Result<T>) -> Result<T> {
    r.map_err(|e| if is_status(&e, 403) { anyhow!("only admins of the Root organization manage Tailscale, with a token that has the admin permission ({e})") } else { e })
}

fn tailnets(app: &App) -> Result<Vec<Value>> {
    for_root(app.api()?.list("/tailscale/tailnets", "tailnets"))
}

impl Tailscale {
    pub fn run(self, app: &App) -> Result {
        match self.command {
            None => list_tailnets(app, self.out.json),
            Some(TailscaleCommand::Ls(out)) => list_tailnets(app, out.json || self.out.json),
            Some(TailscaleCommand::Status { server, out }) => status(app, &server, out.json || self.out.json),
            Some(TailscaleCommand::Join { server, tailnet, command, origin, force }) => {
                is_list_only(self.out.json)?;
                join(app, &server, tailnet.as_deref(), command, origin.as_deref(), force)
            }
            Some(TailscaleCommand::Leave { server, remove_device, yes }) => {
                is_list_only(self.out.json)?;
                let s = servers::find(app, &server)?;
                confirm_yes(&format!("Stop reaching {} through the tailnet?", s.s("name")), "change how Serve reaches the server", yes)?;
                let query = if remove_device { &[("removeDevice", "true".to_owned())][..] } else { &[] };
                for_root(app.api()?.delete_with(&format!("/servers/{}/tailscale", p(s.s("id"))), query))?;
                ui::success(&format!("Serve reaches {} as before now, not through the tailnet.", s.s("name")));
                Ok(())
            }
        }
    }
}

fn list_tailnets(app: &App, json: bool) -> Result {
    let all = tailnets(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No tailnet is connected. Connect one in the dashboard: Integrations, Tailscale.");
        return Ok(());
    }
    let mut rows = Vec::new();
    for t in &all {
        let state = ui::status(if t.text("error").is_some() { "error" } else { "ready" });
        if t.list("servers").is_empty() {
            rows.push(vec![t.s("name").into(), state.clone(), String::new(), String::new(), String::new()]);
        }
        for (i, s) in t.list("servers").iter().enumerate() {
            let online = match s["online"].as_bool() {
                None => "not joined",
                Some(true) => "online",
                Some(false) => "offline",
            };
            rows.push(vec![if i == 0 { t.s("name").into() } else { String::new() }, state.clone(), s.s("name").into(), s.s("address").into(), online.into()]);
        }
    }
    ui::table(&["TAILNET", "STATE", "SERVER", "ADDRESS", ""], rows);
    for t in &all {
        if let Some(e) = t.text("error") {
            ui::warn(&format!("{}: {e}", t.s("name")));
        }
    }
    Ok(())
}

fn status(app: &App, server: &str, json: bool) -> Result {
    let s = servers::find(app, server)?;
    let r = for_root(app.api()?.get(&format!("/servers/{}/tailscale", p(s.s("id")))))?;
    if json {
        return ui::json(&r);
    }
    let (t, name) = (&r["tailscale"], s.s("name"));
    if t.is_null() {
        ui::info(&if r.yes("canJoin") {
            format!("{name} is not in a tailnet. Add it with `serve tailscale join {}`.", quoted(server))
        } else {
            format!("{name} belongs to an organization: it is reached at its public address, not through the instance's tailnet.")
        });
        return Ok(());
    }
    let state = match (t.yes("joined"), t["online"].as_bool()) {
        (false, _) if t.yes("waitingForJoin") => format!("waiting for its join command to run (until {})", t.s("joinCommandExpiresAt")),
        (false, _) => "not joined".into(),
        (true, None) => "joined".into(),
        (true, Some(true)) => "online".into(),
        (true, Some(false)) => "offline".into(),
    };
    ui::pairs([
        ("Server", name.into()),
        ("Tailnet", t.s("tailnet").into()),
        ("State", state),
        ("Address", t.s("address").into()),
        ("Name", t.s("dnsName").into()),
        ("Reached", if t.yes("only") { "only through the tailnet".into() } else { String::new() }),
    ]);
    if let Some(e) = t.text("error") {
        ui::warn(e);
    }
    Ok(())
}

fn join(app: &App, server: &str, tailnet: Option<&str>, command: bool, origin: Option<&str>, force: bool) -> Result {
    let s = servers::find(app, server)?;
    let (name, mut body) = (s.s("name"), json!({}));
    // Without a name the server takes the only one.
    if let Some(t) = tailnet.filter(|t| !t.is_empty()) {
        body["tailnetId"] = pick(&tailnets(app)?, t, "tailnet", "serve tailscale ls", &["name", "tailnet"])?["id"].clone();
    }
    let path = format!("/servers/{}/tailscale", p(s.s("id")));
    if command {
        if let Some(o) = origin {
            if !url::Url::parse(o).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) {
                return Err(usage("--origin is the dashboard address, like https://serve.example.com"));
            }
            body["origin"] = o.trim_end_matches('/').into();
        }
        let r = for_root(app.api()?.post(&format!("{path}/join-command"), &body))?;
        let until = r.text("expiresAt").map(|t| format!(" (it works until {t})")).unwrap_or_default();
        ui::info(&format!("Run this on {} as root{until}. Until it ran, Serve reaches the server as before.", ui::bold(name)));
        ui::out(r.s("command"));
        return Ok(());
    }
    if force {
        body["force"] = true.into();
    }
    let r = {
        let _wheel = ui::Spinner::new(&format!("Putting {name} in the tailnet (this installs Tailscale there)"));
        for_root(app.api()?.post(&format!("{path}/connect"), &body))
    };
    let r = r.map_err(|e| {
        if e.to_string().contains("not reachable") { anyhow!("{e}\nPrint a command to run on it instead: serve tailscale join {} --command", quoted(server)) } else { e }
    })?;
    if r.yes("moveNeeded") {
        bail!("{}. Pass --force to move it to this tailnet", r.s("message").trim_end_matches('.'));
    }
    ui::success(&format!("{name} is in the tailnet at {}.", r.s("address")));
    Ok(())
}
