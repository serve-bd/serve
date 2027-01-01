//! Servers: adding one, its proxy, its alerts, and taking it away.

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Growing, Output, PAUSE, SERVER_ADMIN, confirm_name, confirm_yes, is_list_only, names, needs, parts, ssh_keys::pick_key};
use crate::{
    api::{Json, empty, p},
    app::{App, find_server, or},
    complete,
    errors::{ERROR, Exit, Result, need_choice, usage},
    text::{clean_line, quoted},
    ui,
};

/// List, add and manage servers
#[derive(Args)]
pub struct Servers {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<ServersCommand>,
}

#[derive(Subcommand)]
enum ServersCommand {
    /// List the servers
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Show a server: its connection, status, proxy and services
    ///
    /// Show a server by name or id: how Serve reaches it, its status, its proxy, its resource alerts and the services that run on it.
    #[command(visible_alias = "info", after_help = "Examples:\n  serve servers show eu-1\n  serve servers show eu-1 --json")]
    Show {
        #[arg(add = complete::for_servers())]
        server: String,
        #[command(flatten)]
        out: Output,
    },
    Add(Add),
    /// Check a server and set it up again
    ///
    /// Connect to a server, check Docker and set it up again (its proxy and helpers). Use it after fixing what made the setup fail.
    /// --install-docker installs Docker when it is missing. --wait follows the setup until it ends.
    #[command(visible_alias = "setup", after_help = "Examples:\n  serve servers validate eu-1 --wait\n  serve servers validate eu-1 --install-docker --wait")]
    Validate {
        #[arg(add = complete::for_servers())]
        server: String,
        /// Wait until the setup ends
        #[arg(long, short)]
        wait: bool,
        /// Install Docker if it is missing
        #[arg(long)]
        install_docker: bool,
    },
    Rm(Rm),
    /// Free disk space: remove unused images, build cache and stopped containers
    ///
    /// Clean up Docker on a server: remove unused images, build cache and the stopped containers Serve no longer needs. It runs in the
    /// background.
    #[command(after_help = "Examples:\n  serve servers cleanup eu-1")]
    Cleanup {
        #[arg(add = complete::for_servers())]
        server: String,
    },
    Alerts(Alerts),
    /// Show a server's proxy, or switch it to another one
    ///
    /// Without a kind, show which proxy a server runs. With one, switch to it: Serve moves the domains and certificates over, and the sites
    /// on the server may answer with errors for a moment. Asks first unless --yes. --wait follows the switch until it ends.
    #[command(after_help = "Examples:\n  serve servers proxy eu-1\n  serve servers proxy eu-1 caddy --wait")]
    Proxy {
        #[arg(add = complete::for_servers())]
        server: String,
        #[arg(value_parser = ["nginx", "caddy", "traefik"], ignore_case = true)]
        kind: Option<String>,
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
        /// Wait until the switch ends
        #[arg(long, short)]
        wait: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Show the recent logs of a server's proxy
    ///
    /// Show the last 300 lines of a server's proxy logs.
    #[command(after_help = "Examples:\n  serve servers proxy-logs eu-1\n  serve servers proxy-logs eu-1 | grep 502")]
    ProxyLogs {
        #[arg(add = complete::for_servers())]
        server: String,
        #[command(flatten)]
        out: Output,
    },
    /// Check a server's proxy configuration
    ///
    /// Ask the proxy to check its configuration (nginx -t, caddy validate, or the routers Traefik loaded) and print what it says. Exits with
    /// 1 when the check fails.
    #[command(after_help = "Examples:\n  serve servers proxy-test eu-1")]
    ProxyTest {
        #[arg(add = complete::for_servers())]
        server: String,
        #[command(flatten)]
        out: Output,
    },
    /// Reload the proxy's configuration
    ///
    /// Load the proxy's configuration again without stopping it: open connections stay.
    #[command(after_help = "Examples:\n  serve servers proxy-reload eu-1")]
    ProxyReload {
        #[arg(add = complete::for_servers())]
        server: String,
    },
    /// Restart a server's proxy
    ///
    /// Restart the proxy container. Its sites do not answer for a moment.
    #[command(after_help = "Examples:\n  serve servers proxy-restart eu-1")]
    ProxyRestart(Asked),
    /// Recreate a server's proxy container
    ///
    /// Remove the proxy container and make it again from Serve's settings, for a proxy that is broken. Its sites do not answer for a moment.
    #[command(after_help = "Examples:\n  serve servers proxy-rebuild eu-1")]
    ProxyRebuild(Asked),
    /// Stop a server's proxy
    ///
    /// Stop the proxy: no site on the server answers until it is started again with serve servers proxy-start.
    #[command(after_help = "Examples:\n  serve servers proxy-stop eu-1")]
    ProxyStop(Asked),
    /// Start a server's stopped proxy
    ///
    /// Start the proxy again after serve servers proxy-stop.
    #[command(after_help = "Examples:\n  serve servers proxy-start eu-1")]
    ProxyStart {
        #[arg(add = complete::for_servers())]
        server: String,
    },
    TrustedProxies(TrustedProxies),
    /// Forget a server's SSH host key (after reinstalling it)
    ///
    /// Forget the SSH host key Serve saved for a server. Do this only after the server was reinstalled or its SSH keys changed: Serve sets
    /// the server up again and saves the new key. Asks first unless --yes.
    #[command(after_help = "Examples:\n  serve servers reset-host-key eu-1")]
    ResetHostKey(Asked),
}

#[derive(Args)]
struct Asked {
    #[arg(add = complete::for_servers())]
    server: String,
    /// Do not ask first
    #[arg(long, short)]
    yes: bool,
}

const SEE: &str = "the View projects permission (projects.view)";

pub fn all(app: &App) -> Result<Vec<Value>> {
    needs(app.api()?.list("/servers", "servers"), SEE)
}

pub fn find(app: &App, name: &str) -> Result<Value> {
    find_server(&all(app)?, name).cloned()
}

fn at(s: &Value, rest: &str) -> String {
    format!("/servers/{}{rest}", p(s.s("id")))
}

/// With its services, its alerts and its setup.
fn details(app: &App, id: &str) -> Result<Value> {
    needs(app.api()?.one(&format!("/servers/{}", p(id)), "server"), SEE)
}

impl Servers {
    pub fn run(self, app: &App) -> Result {
        let json = self.out.json;
        let command = match self.command {
            None => return list(app, json),
            Some(ServersCommand::Ls(out)) => return list(app, out.json || json),
            Some(c) => c,
        };
        use ServersCommand as C;
        if !matches!(command, C::Show { .. } | C::Add(_) | C::Alerts(_) | C::Proxy { .. } | C::ProxyLogs { .. } | C::ProxyTest { .. }) {
            is_list_only(json)?;
        }
        match command {
            C::Ls(_) => Ok(()),
            C::Show { server, out } => show(app, &server, out.json || json),
            C::Add(c) => c.run(app, json),
            C::Rm(c) => c.run(app),
            C::Alerts(c) => c.run(app, json),
            C::TrustedProxies(c) => c.run(app),
            C::Validate { server, wait, install_docker } => {
                let s = find(app, &server)?;
                let name = s.s("name");
                if s.yes("isLocal") {
                    bail!("{name} is the machine the dashboard runs on: it is always connected");
                }
                set_up(app, s.s("id"), install_docker)?;
                if wait {
                    return wait_for_setup(app, s.s("id"), name);
                }
                ui::info(&format!("Setting up {name}. Follow it with `serve servers show {}`.", quoted(name)));
                Ok(())
            }
            C::Cleanup { server } => {
                let s = find(app, &server)?;
                needs(app.api()?.post(&at(&s, "/cleanup"), &empty()), SERVER_ADMIN)?;
                ui::success(&format!("Started cleaning up Docker on {}.", ui::bold(s.s("name"))));
                Ok(())
            }
            C::Proxy { server, kind, yes, wait, out } => proxy(app, &server, kind, yes, wait, out.json || json),
            C::ProxyLogs { server, out } => proxy_logs(app, &server, out.json || json),
            C::ProxyTest { server, out } => proxy_test(app, &server, out.json || json),
            C::ProxyReload { server } => act(app, Asked { server, yes: true }, "reload", "", "Reloaded the proxy of {}."),
            C::ProxyRestart(a) => act(app, a, "restart", "Restart the proxy of {}? Its sites do not answer for a moment.", "Restarted the proxy of {}."),
            C::ProxyRebuild(a) => act(app, a, "rebuild", "Recreate the proxy of {}? Its sites do not answer for a moment.", "Recreated the proxy of {}."),
            C::ProxyStop(a) => act(
                app,
                a,
                "stop",
                "Stop the proxy of {}? No site on it answers until it is started again.",
                "Stopped the proxy of {}. Start it again with `serve servers proxy-start`.",
            ),
            C::ProxyStart { server } => act(app, Asked { server, yes: true }, "start", "", "Started the proxy of {}."),
            C::ResetHostKey(Asked { server, yes }) => {
                let s = find(app, &server)?;
                let question = format!("Forget the SSH host key of {}? Only do this if you reinstalled it.", s.s("name"));
                confirm_yes(&question, "forget the host key", yes)?;
                needs(app.api()?.post(&at(&s, "/reset-host-key"), &empty()), SERVER_ADMIN)?;
                ui::success(&format!("Forgot the host key of {}. Serve is setting it up again and saves the new key.", ui::bold(s.s("name"))));
                Ok(())
            }
        }
    }
}

/// Something that is done to the proxy. `{}` in the texts is the server's name.
fn act(app: &App, Asked { server, yes }: Asked, action: &str, question: &str, done: &str) -> Result {
    let s = find(app, &server)?;
    confirm_yes(&question.replace("{}", s.s("name")), &format!("{action} the proxy"), yes)?;
    needs(app.api()?.post(&at(&s, &format!("/proxy/{action}")), &empty()), SERVER_ADMIN)?;
    ui::success(&done.replace("{}", &ui::bold(s.s("name"))));
    Ok(())
}

fn list(app: &App, json: bool) -> Result {
    let all = all(app)?;
    if json {
        return ui::json(&all.into());
    }
    let rows = all.iter().map(|s| {
        let host = if s.yes("isLocal") { "this machine" } else { s.s("host") };
        vec![s.s("name").into(), ui::status(s.s("status")), host.into(), s.s("id").into()]
    });
    ui::table(&["NAME", "STATUS", "HOST", "ID"], rows.collect());
    Ok(())
}

fn show(app: &App, name: &str, json: bool) -> Result {
    let s = details(app, find(app, name)?.s("id"))?;
    if json {
        return ui::json(&s);
    }
    let mut host = if s.yes("isLocal") { "this machine".to_owned() } else { s.s("host").to_owned() };
    if !s.yes("isLocal") {
        host = s.text("username").map_or(host.clone(), |u| format!("{u}@{host}"));
        if let Some(port) = s["port"].as_i64().filter(|n| *n != 22) {
            host += &format!(":{port}");
        }
    }
    let mut proxy = s.s("proxyKind").to_owned();
    if !matches!(proxy.as_str(), "" | "none") {
        let port = |label: &str, key: &str| s[key].as_i64().map(|n| format!("{label} {}", if n == 0 { "no port".into() } else { n.to_string() }));
        let ports = [port("HTTP", "proxyHttpPort"), port("HTTPS", "proxyHttpsPort")].into_iter().flatten().collect::<Vec<_>>().join(", ");
        if !ports.is_empty() {
            proxy += &format!(" ({ports})");
        }
        if s.yes("proxyStopped") {
            proxy += ", stopped";
        }
    }
    let a = &s["alerts"];
    let alerts = match a {
        _ if !a.is_object() => String::new(),
        _ if !a.yes("enabled") => "off".into(),
        _ => format!("CPU {}% for {}m, memory {}%, disk {}% (critical {}%)", a.int("cpu"), a.int("cpuMinutes"), a.int("memory"), a.int("diskWarn"), a.int("diskCritical")),
    };
    ui::pairs([
        ("Name", ui::out_bold(s.s("name"))),
        ("ID", s.s("id").into()),
        ("Description", s.s("description").into()),
        ("Status", format!("{}  {}", ui::status(s.s("status")), ui::out_dim(s.s("statusMessage"))).trim_end().into()),
        ("Host", host),
        ("Public IP", s.s("publicIp").into()),
        ("Wildcard", s.s("wildcardDomain").into()),
        ("Proxy", proxy),
        ("Metrics", if s.yes("metricsEnabled") { "on" } else { "off" }.into()),
        ("Alerts", alerts),
        ("Last seen", s.text("lastSeenAt").map(ui::ago).unwrap_or_default()),
        ("Added", ui::ago(s.s("createdAt"))),
    ]);
    if !s.list("services").is_empty() {
        ui::out("");
        let rows = s.list("services").iter().map(|x| vec![x.s("name").into(), x.s("type").into(), ui::status(x.s("status")), x.s("id").into()]);
        ui::table(&["SERVICE", "TYPE", "STATUS", "ID"], rows.collect());
    }
    Ok(())
}

/* Setting one up */

/// Add a server over SSH and set it up
///
/// Add a server Serve reaches over SSH, then set it up: Serve connects, checks Docker and starts its proxy there. Put the SSH key's public
/// key in ~/.ssh/authorized_keys of --user on the server first (`serve ssh-keys add <name>` prints it).
///
/// --key is the SSH key's name; with a single key it can be left out. --wait follows the setup until the server is ready. --install-docker
/// installs Docker when it is missing.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve servers add --host 203.0.113.10 --key deploy --wait\n  serve servers add --host eu1.example.com --user ubuntu --port 2222 --name eu-1 --key deploy"
)]
struct Add {
    /// The server's IP address or host name
    #[arg(long, value_name = "ADDRESS", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    host: String,
    /// The SSH user
    #[arg(long, short, default_value = "root")]
    user: String,
    /// The SSH port
    #[arg(long, default_value_t = 22, value_parser = clap::value_parser!(u16).range(1..))]
    port: u16,
    /// The SSH key (name or id) Serve connects with
    #[arg(long, short, value_name = "NAME")]
    key: Option<String>,
    /// The server's name in Serve (the host by default)
    #[arg(long)]
    name: Option<String>,
    /// A note about the server
    #[arg(long)]
    description: Option<String>,
    /// Wait until the setup ends
    #[arg(long, short)]
    wait: bool,
    /// Install Docker if it is missing
    #[arg(long)]
    install_docker: bool,
    #[command(flatten)]
    out: Output,
}

impl Add {
    fn run(self, app: &App, json: bool) -> Result {
        let (api, key) = (app.api()?, pick_key(app, self.key.as_deref())?);
        let name = self.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&self.host);
        let mut body = json!({ "name": name, "host": self.host, "port": self.port, "username": self.user, "privateKeyId": key });
        if let Some(d) = self.description.filter(|d| !d.is_empty()) {
            body["description"] = d.into();
        }
        let r = needs(api.post("/servers", &body), SERVER_ADMIN)?;
        let id = r.s("id");
        ui::success(&format!("Added {}.", ui::bold(name)));
        set_up(app, id, self.install_docker).map_err(|e| anyhow!("the server was added, but its setup did not start: {e}. Run `serve servers validate {}`", quoted(name)))?;
        if self.wait {
            wait_for_setup(app, id, name)?;
        }
        if self.out.json || json {
            return ui::json(&r);
        }
        if !self.wait {
            ui::info(&format!("Setting it up. Follow it with `serve servers show {0}`, or run `serve servers validate {0} --wait`.", quoted(name)));
        }
        Ok(())
    }
}

fn set_up(app: &App, id: &str, install_docker: bool) -> Result {
    let body = if install_docker { json!({ "installDocker": true }) } else { empty() };
    needs(app.api()?.post(&format!("/servers/{}/validate", p(id)), &body), SERVER_ADMIN).map(drop)
}

/// What may help after a setup that failed.
fn setup_hint(why: &str, name: &str) -> String {
    let (why, name) = (why.to_lowercase(), quoted(name));
    if why.contains("docker is not installed") {
        format!(". Run `serve servers validate {name} --install-docker` to install it")
    } else if why.contains("host key") {
        format!(". If the server was reinstalled, run `serve servers reset-host-key {name}`")
    } else if why.contains("auth") {
        ". Is the SSH key's public key in ~/.ssh/authorized_keys of that user? See `serve ssh-keys`".into()
    } else {
        String::new()
    }
}

fn wait_for_setup(app: &App, id: &str, name: &str) -> Result {
    let (mut log, mut last) = (Growing::new(format!("Setting up {name}...")), String::new());
    loop {
        std::thread::sleep(PAUSE);
        let s = details(app, id)?;
        log.show(s.s("setupLog"));
        let (status, said) = (s.s("status"), s.s("statusMessage"));
        if matches!(status, "validating" | "pending") {
            if !said.is_empty() && said != last {
                said.clone_into(&mut last);
                log.say(&format!("{name}: {said}"));
            }
            continue;
        }
        drop(log);
        if status != "ready" {
            let why = or(said, "the setup failed").trim_end_matches('.').to_owned();
            bail!("{name} is {status}: {why}{}", setup_hint(&why, name));
        }
        if said.is_empty() {
            ui::success(&format!("{} is ready.", ui::bold(name)));
        } else {
            ui::warn(&format!("{name} is ready, with a note: {said}"));
        }
        return Ok(());
    }
}

/* Taking one away */

/// Remove a server from Serve
///
/// Remove a server. Serve forgets it and removes its own containers there (the proxy, the private network and the log collector). Your files
/// and other containers stay.
///
/// When services run on it, say what happens to them (or choose when asked): --stop-services stops and deletes them (their containers,
/// domains and DNS records), and --delete-data also deletes their data volumes. --keep-services keeps them running; Serve only forgets them.
/// Serve's proxy and the server's Cloudflare tunnels go too, unless --keep-proxy / --keep-tunnels.
///
/// Asks for the server's name unless you pass --yes.
#[derive(Args)]
#[command(
    visible_aliases = ["delete", "remove"],
    after_help = "Examples:\n  serve servers rm old-box\n  serve servers rm old-box --stop-services --delete-data --yes\n  serve servers rm old-box --keep-services --keep-proxy"
)]
struct Rm {
    #[arg(add = complete::for_servers())]
    server: String,
    /// Do not ask for the name
    #[arg(long, short)]
    yes: bool,
    /// Stop and delete the services that run there
    #[arg(long, conflicts_with_all = ["keep_services", "keep_proxy", "keep_tunnels"])]
    stop_services: bool,
    /// Keep the services running; Serve only forgets them
    #[arg(long, conflicts_with = "delete_data")]
    keep_services: bool,
    /// With --stop-services: also delete their data volumes
    #[arg(long, conflicts_with_all = ["keep_proxy", "keep_tunnels"])]
    delete_data: bool,
    /// With --keep-services: leave Serve's proxy running so their domains keep answering
    #[arg(long)]
    keep_proxy: bool,
    /// With --keep-services: leave the server's Cloudflare tunnels in place
    #[arg(long)]
    keep_tunnels: bool,
    /// Also remove the machine from the tailnet it joined through Serve
    #[arg(long)]
    remove_tailnet_device: bool,
}

impl Rm {
    fn run(self, app: &App) -> Result {
        let found = find(app, &self.server)?;
        if found.yes("isLocal") {
            bail!("{} is the machine the dashboard runs on: it cannot be removed", found.s("name"));
        }
        let s = details(app, found.s("id"))?;
        let (name, services) = (s.s("name"), s.list("services"));
        let (stops, keeps) = (self.stop_services || self.delete_data, self.keep_services || self.keep_proxy || self.keep_tunnels);
        let mut query: Vec<(&str, String)> = Vec::new();
        if services.is_empty() {
            if stops || keeps {
                ui::info(&format!("No services run on {name}."));
            }
        } else {
            ui::warn(&format!("{} service(s) run on {name}: {}.", services.len(), names(services)));
            // Whether they stop, and then whether their data goes, or whether the proxy stays.
            let (stop, more) = if stops {
                (true, self.delete_data)
            } else if keeps {
                (false, self.keep_proxy)
            } else {
                let options = vec![
                    ("Stop and delete them (containers, domains, DNS records; data stays)".into(), (true, false)),
                    ("Stop and delete them, with their data".into(), (true, true)),
                    ("Keep them running (Serve forgets them; its proxy goes too)".into(), (false, false)),
                    ("Keep them running, with Serve's proxy".into(), (false, true)),
                ];
                need_choice(ui::select("What happens to them?", options), "services run on this server: pass --stop-services or --keep-services")?
            };
            if stop {
                query.extend([("services", "stop".into()), ("removeData", more.to_string())]);
            } else {
                query.extend([("services", "keep".into()), ("removeProxy", (!more).to_string()), ("removeTunnels", (!self.keep_tunnels).to_string())]);
            }
        }
        if self.remove_tailnet_device {
            query.push(("removeTailnetDevice", "true".into()));
        }
        confirm_name("a server", name, self.yes)?;
        needs(app.api()?.delete_with(&at(&s, ""), &query), SERVER_ADMIN)?;
        ui::success(&format!("Removed {}.", ui::bold(name)));
        Ok(())
    }
}

/* Alerts */

/// Show or set when a server's CPU, memory or disk use sends an alert
///
/// Show or set a server's resource alerts. The values are percentages (50 to 100): an alert goes out when CPU stays above --cpu for
/// --cpu-minutes, memory is above --memory, or the disk is above --disk (a warning) or --disk-critical. Values you leave out keep what they
/// are. --off turns the alerts off, --on back on.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve servers alerts eu-1\n  serve servers alerts eu-1 --cpu 85 --memory 90 --disk 80\n  serve servers alerts eu-1 --off")]
struct Alerts {
    #[arg(add = complete::for_servers())]
    server: String,
    /// Alert when CPU use stays above this percentage
    #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u32).range(50..=100))]
    cpu: Option<u32>,
    /// For so many minutes (1 to 60)
    #[arg(long, value_name = "MINUTES", value_parser = clap::value_parser!(u32).range(1..=60))]
    cpu_minutes: Option<u32>,
    /// Alert when memory use is above this percentage
    #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u32).range(50..=100))]
    memory: Option<u32>,
    /// Warn when the disk is fuller than this percentage
    #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u32).range(50..=100))]
    disk: Option<u32>,
    /// A critical alert when the disk is fuller than this percentage
    #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u32).range(50..=100))]
    disk_critical: Option<u32>,
    /// Turn the alerts on
    #[arg(long, conflicts_with = "off")]
    on: bool,
    /// Turn the alerts off
    #[arg(long)]
    off: bool,
    #[command(flatten)]
    out: Output,
}

fn print_alerts(a: &Value) {
    if !a.yes("enabled") {
        return ui::pairs([("Alerts", "off".into())]);
    }
    ui::pairs([
        ("CPU", format!("above {}% for {} minutes", a.int("cpu"), a.int("cpuMinutes"))),
        ("Memory", format!("above {}%", a.int("memory"))),
        ("Disk", format!("above {}% (critical above {}%)", a.int("diskWarn"), a.int("diskCritical"))),
    ]);
}

impl Alerts {
    fn run(self, app: &App, json: bool) -> Result {
        let s = details(app, find(app, &self.server)?.s("id"))?;
        let name = ui::bold(s.s("name"));
        let mut a = s["alerts"].clone();
        if !a.is_object() {
            bail!("this dashboard does not tell the current alerts. Update Serve");
        }
        let values = [("cpu", self.cpu), ("cpuMinutes", self.cpu_minutes), ("memory", self.memory), ("diskWarn", self.disk), ("diskCritical", self.disk_critical)];
        if !self.on && !self.off && values.iter().all(|(_, v)| v.is_none()) {
            if self.out.json || json {
                return ui::json(&a);
            }
            print_alerts(&a);
            return Ok(());
        }
        is_list_only(self.out.json || json)?;
        for (key, value) in values {
            if let Some(v) = value {
                a[key] = v.into();
            }
        }
        if self.on || self.off {
            a["enabled"] = self.on.into();
        }
        if a.int("diskCritical") < a.int("diskWarn") {
            return Err(usage(format!("--disk-critical ({}%) must be at or above --disk ({}%)", a.int("diskCritical"), a.int("diskWarn"))));
        }
        needs(app.api()?.put(&at(&s, "/alerts"), &a), SERVER_ADMIN)?;
        if a.yes("enabled") {
            ui::success(&format!("Saved the resource alerts of {name}."));
            print_alerts(&a);
        } else {
            ui::success(&format!("Resource alerts of {name} are off."));
        }
        Ok(())
    }
}

/* The proxy */

fn proxy(app: &App, name: &str, kind: Option<String>, yes: bool, wait: bool, json: bool) -> Result {
    let s = details(app, find(app, name)?.s("id"))?;
    let (name, current, switch) = (s.s("name"), s.s("proxyKind"), &s["proxySwitch"]);
    let Some(kind) = kind.map(|k| k.to_lowercase()) else {
        if json {
            return ui::json(&json!({ "kind": current, "stopped": s["proxyStopped"], "switch": switch }));
        }
        let running = if switch.s("state") == "running" { format!("{} to {}", switch.s("from"), switch.s("to")) } else { String::new() };
        ui::pairs([("Proxy", or(current, "none").into()), ("State", if s.yes("proxyStopped") { "stopped".into() } else { String::new() }), ("Switching", running)]);
        return Ok(());
    };
    is_list_only(json)?;
    if kind == current {
        ui::info(&format!("{name} already runs {kind}."));
        return Ok(());
    }
    let question = format!("Switch {name} from {} to {kind}? Its sites may answer with errors for a moment.", or(current, "no proxy"));
    confirm_yes(&question, "switch the proxy", yes)?;
    needs(app.api()?.put(&at(&s, "/proxy/kind"), &json!({ "kind": kind })), SERVER_ADMIN)?;
    ui::info(&format!("Switching {name} to {kind}."));
    if !wait {
        ui::info(&format!("Check it with `serve servers proxy {}`.", quoted(name)));
        return Ok(());
    }
    let mut log = Growing::new(format!("Switching the proxy of {name}..."));
    loop {
        std::thread::sleep(PAUSE);
        let s = details(app, s.s("id"))?;
        let switch = &s["proxySwitch"];
        log.show(switch.s("log"));
        match switch.s("state") {
            "running" => {}
            "success" | "done" => {
                drop(log);
                ui::success(&format!("{} runs {kind}.", ui::bold(name)));
                return Ok(());
            }
            state => bail!("the switch to {kind} did not finish ({}). {name} still runs {}", or(state, "it is not running"), or(s.s("proxyKind"), "no proxy")),
        }
    }
}

fn proxy_logs(app: &App, name: &str, json: bool) -> Result {
    let s = find(app, name)?;
    let all = needs(app.api()?.list(&at(&s, "/proxy/logs"), "logs"), SERVER_ADMIN)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("The proxy of {} has no logs yet.", s.s("name")));
    }
    for l in &all {
        let time = l.text("time").map(|t| ui::out_dim(t) + " ").unwrap_or_default();
        ui::out(&format!("{time}{}", clean_line(l.s("text"), ui::has_color())));
    }
    Ok(())
}

fn proxy_test(app: &App, name: &str, json: bool) -> Result {
    let s = find(app, name)?;
    let r = needs(app.api()?.post(&at(&s, "/proxy/test"), &empty()), SERVER_ADMIN)?;
    if json {
        ui::json(&r)?;
        return if r.yes("ok") { Ok(()) } else { Err(Exit(ERROR, String::new()).into()) };
    }
    r.s("output").trim().lines().for_each(|l| ui::out(&clean_line(l, false)));
    if !r.yes("ok") {
        bail!("the proxy of {} did not pass the check", s.s("name"));
    }
    ui::success(&format!("The proxy configuration of {} is fine.", ui::bold(s.s("name"))));
    Ok(())
}

const HEADERS: [&str; 5] = ["x-forwarded-for", "x-real-ip", "cf-connecting-ip", "true-client-ip", "proxy-protocol"];

/// Set which proxies in front of a server are trusted for the visitor's IP
///
/// Say which proxies in front of the server (a CDN, a load balancer) the server's proxy believes about the visitor's address. --range adds
/// their addresses or ranges (repeat it, or separate with commas), --cloudflare trusts Cloudflare's proxy, --machine a proxy on the same
/// machine. --header is where the address comes from (default x-forwarded-for; cf-connecting-ip with --cloudflare alone). The new list
/// replaces the old one. --off trusts none of them again (Cloudflare Tunnel traffic stays trusted).
#[derive(Args)]
#[command(
    group(clap::ArgGroup::new("who").required(true).multiple(true).args(["range", "cloudflare", "machine", "off"])),
    after_help = "Examples:\n  serve servers trusted-proxies eu-1 --cloudflare\n  serve servers trusted-proxies eu-1 --range 10.0.0.0/8 --header x-real-ip\n  serve servers trusted-proxies eu-1 --off"
)]
struct TrustedProxies {
    #[arg(add = complete::for_servers())]
    server: String,
    /// An address or range of the proxy in front (repeat)
    #[arg(long)]
    range: Vec<String>,
    /// Where the visitor's address comes from
    #[arg(long, value_parser = HEADERS)]
    header: Option<String>,
    /// Trust Cloudflare's proxy
    #[arg(long)]
    cloudflare: bool,
    /// Trust a proxy on the same machine
    #[arg(long)]
    machine: bool,
    /// Trust no proxy in front
    #[arg(long, conflicts_with_all = ["range", "header", "cloudflare", "machine"])]
    off: bool,
}

impl TrustedProxies {
    fn run(self, app: &App) -> Result {
        let ranges: Vec<String> = self.range.iter().flat_map(|r| parts(r)).collect();
        let usual = if self.cloudflare && ranges.is_empty() && !self.machine { "cf-connecting-ip" } else { "x-forwarded-for" };
        let header = self.header.as_deref().unwrap_or(usual);
        let body = if self.off { Value::Null } else { json!({ "ranges": ranges, "header": header, "cloudflare": self.cloudflare, "machine": self.machine }) };
        let s = find(app, &self.server)?;
        needs(app.api()?.put(&at(&s, "/proxy/trusted-proxies"), &body), SERVER_ADMIN)?;
        let name = ui::bold(s.s("name"));
        if self.off {
            ui::success(&format!("{name} trusts no proxy in front of it now."));
            return Ok(());
        }
        let who = [(!ranges.is_empty(), ranges.join(", ")), (self.cloudflare, "Cloudflare".into()), (self.machine, "a proxy on this machine".into())];
        let who = who.into_iter().filter(|(on, _)| *on).map(|(_, t)| t).collect::<Vec<_>>().join(" and ");
        ui::success(&format!("{name} trusts {who} for the visitor's IP ({header})."));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helps_after_a_failed_setup() {
        assert!(setup_hint("Docker is not installed", "my box").contains("validate 'my box' --install-docker"));
        assert!(setup_hint("The host key changed", "a").contains("reset-host-key a"));
        assert!(setup_hint("Authentication failed", "a").contains("authorized_keys"));
        assert_eq!(setup_hint("No route to host", "a"), "");
    }
}
