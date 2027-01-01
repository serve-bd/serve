//! Cloudflare: accounts, zones, DNS records, the cache, and tunnels.

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{INTEGRATIONS, Output, Things, confirm_name, domains::host_only, is_list_only, needs, pick, servers};
use crate::{
    api::{Json, empty, p},
    app::{App, or},
    errors::{Result, need_choice, usage},
    ui,
};

const ACCOUNTS: Things = Things { path: "/cloudflare/accounts", key: "accounts", what: "Cloudflare account", list: "serve cloudflare ls" };
const NONE: &str = "no Cloudflare account is connected. Connect one in the dashboard under Integrations";

/// Cloudflare accounts, zones, DNS records and cache
///
/// See the connected Cloudflare accounts and their zones, set and delete DNS records, and purge a zone's cache. Accounts are connected in the
/// dashboard.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve cloudflare ls\n  serve cloudflare zones\n  serve cloudflare dns set example.com A www 203.0.113.10 --proxied\n  serve cloudflare purge example.com"
)]
pub struct Cloudflare {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<CloudflareCommand>,
}

#[derive(Args)]
struct Account {
    /// The Cloudflare account (name or id) when several have the zone
    #[arg(long, global = true, value_name = "NAME")]
    account: Option<String>,
}

#[derive(Subcommand)]
enum CloudflareCommand {
    /// List connected Cloudflare accounts
    #[command(visible_alias = "list")]
    Ls(Output),
    /// List the zones (domains) of a Cloudflare account
    ///
    /// List the zones (domains) of a Cloudflare account: the one named, or the only one connected.
    #[command(after_help = "Examples:\n  serve cloudflare zones\n  serve cloudflare zones \"Ada's Account\" --json")]
    Zones {
        account: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Set and delete DNS records in a Cloudflare zone
    ///
    /// Set and delete DNS records in a Cloudflare zone. The zone is its domain name or id; --account picks the account when several have it.
    Dns {
        #[command(flatten)]
        account: Account,
        #[command(subcommand)]
        command: DnsCommand,
    },
    /// Purge a zone's cache
    ///
    /// Purge everything Cloudflare has cached for a zone. Visitors get fresh files from the server; it may be busier for a while.
    #[command(after_help = "Examples:\n  serve cloudflare purge example.com")]
    Purge {
        zone: String,
        #[command(flatten)]
        account: Account,
    },
    #[command(visible_alias = "tunnel")]
    Tunnels(Tunnels),
}

#[derive(Subcommand)]
enum DnsCommand {
    Set(SetRecord),
    /// Delete a DNS record
    ///
    /// Delete a DNS record by its id (printed by serve cloudflare dns set, or shown in Cloudflare). Asks for the id again unless you pass
    /// --yes.
    #[command(
        visible_aliases = ["delete", "remove"],
        after_help = "Examples:\n  serve cloudflare dns rm example.com 372e67954025e0ba6aaa6d586b9e0b59 --yes"
    )]
    Rm {
        zone: String,
        record_id: String,
        /// Do not ask for the id
        #[arg(long, short)]
        yes: bool,
    },
}

/// Create a DNS record, or change one with --id
///
/// Create a DNS record in a zone, or change the record --id names. NAME is the record's name (www, or www.example.com; @ is the zone itself).
/// --proxied sends A, AAAA and CNAME traffic through Cloudflare. The record's id is printed: delete it with serve cloudflare dns rm <zone>
/// <id>.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve cloudflare dns set example.com A www 203.0.113.10 --proxied\n  serve cloudflare dns set example.com TXT _verify \"token=abc\"\n  serve cloudflare dns set example.com A www 203.0.113.11 --id 372e67954025e0ba6aaa6d586b9e0b59"
)]
struct SetRecord {
    zone: String,
    #[arg(value_name = "TYPE", ignore_case = true, value_parser = ["A", "AAAA", "CNAME", "TXT", "MX", "NS", "CAA", "SRV"])]
    kind: String,
    name: String,
    #[arg(allow_hyphen_values = true)]
    content: String,
    /// Send the traffic through Cloudflare (A, AAAA, CNAME)
    #[arg(long)]
    proxied: bool,
    /// Time to live in seconds (1 means automatic)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    ttl: Option<u32>,
    /// The priority of an MX record
    #[arg(long)]
    priority: Option<u16>,
    /// A note on the record
    #[arg(long)]
    comment: Option<String>,
    /// Change this record instead of creating one
    #[arg(long)]
    id: Option<String>,
    #[command(flatten)]
    out: Output,
}

/// The connected accounts, or the one that was named.
fn accounts(app: &App, name: Option<&str>) -> Result<Vec<Value>> {
    let all = ACCOUNTS.all(app)?;
    match name.filter(|n| !n.is_empty()) {
        Some(name) => Ok(vec![pick(&all, name, ACCOUNTS.what, ACCOUNTS.list, &["name"])?.clone()]),
        None if all.is_empty() => bail!(NONE),
        None => Ok(all),
    }
}

/// One account: the one that was named, the only one, or a pick. `flag` is the flag that names it.
pub fn pick_account(app: &App, name: Option<&str>, flag: &str) -> Result<String> {
    let all = accounts(app, name)?;
    if let [one] = &all[..] {
        return Ok(one.s("id").to_owned());
    }
    let options = all.iter().map(|a| (a.s("name").to_owned(), a.s("id").to_owned())).collect();
    need_choice(ui::select("Which Cloudflare account?", options), &format!("several Cloudflare accounts are connected: pass {flag} <name>"))
}

fn zones(app: &App, account: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&format!("{}/zones", ACCOUNTS.at(account)), "zones")
}

/// A zone by its name or id, in the account that was named or in each of them. Its path comes along.
fn zone(app: &App, account: Option<&str>, name: &str) -> Result<(Value, String)> {
    let (accounts, name) = (accounts(app, account)?, host_only(name).to_lowercase());
    let name = name.trim_end_matches('.');
    let mut found = Vec::new();
    for a in &accounts {
        match zones(app, a) {
            Ok(all) => {
                let same = all.into_iter().filter(|z| z.s("id") == name || z.s("name").eq_ignore_ascii_case(name));
                found.extend(same.map(|z| {
                    let path = format!("{}/zones/{}", ACCOUNTS.at(a), p(z.s("id")));
                    (z, path)
                }));
            }
            Err(e) if accounts.len() == 1 => return Err(e),
            Err(e) => ui::warn(&format!("Could not list the zones of {}: {e}", a.s("name"))),
        }
    }
    match found.len() {
        0 => bail!("no connected Cloudflare account has the zone \"{name}\". See `serve cloudflare zones`"),
        1 => Ok(found.remove(0)),
        n => Err(usage(format!("{n} accounts have the zone \"{name}\": name one with --account"))),
    }
}

impl Cloudflare {
    pub fn run(self, app: &App) -> Result {
        let json = self.out.json;
        match self.command {
            None => list(app, json),
            Some(CloudflareCommand::Ls(out)) => list(app, out.json || json),
            Some(CloudflareCommand::Zones { account, out }) => list_zones(app, account.as_deref(), out.json || json),
            Some(CloudflareCommand::Tunnels(c)) => c.run(app, json),
            Some(CloudflareCommand::Dns { account, command: DnsCommand::Set(c) }) => c.run(app, account.account.as_deref(), json),
            Some(CloudflareCommand::Dns { account, command: DnsCommand::Rm { zone: name, record_id, yes } }) => {
                is_list_only(json)?;
                let (z, path) = zone(app, account.account.as_deref(), &name)?;
                confirm_name("a DNS record", &record_id, yes)?;
                app.api()?.delete(&format!("{path}/dns/{}", p(&record_id)))?;
                ui::success(&format!("Deleted the record {record_id} from {}.", ui::bold(z.s("name"))));
                Ok(())
            }
            Some(CloudflareCommand::Purge { zone: name, account }) => {
                is_list_only(json)?;
                let (z, path) = zone(app, account.account.as_deref(), &name)?;
                app.api()?.post(&format!("{path}/purge-cache"), &empty())?;
                ui::success(&format!("Purged the cache of {}.", ui::bold(z.s("name"))));
                Ok(())
            }
        }
    }
}

fn list(app: &App, json: bool) -> Result {
    let all = ACCOUNTS.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No Cloudflare account is connected. Connect one in the dashboard under Integrations.");
        return Ok(());
    }
    ui::table(&["NAME", "EMAIL", "ID"], all.iter().map(|c| vec![c.s("name").into(), c.s("email").into(), c.s("id").into()]).collect());
    Ok(())
}

fn list_zones(app: &App, account: Option<&str>, json: bool) -> Result {
    let accounts = accounts(app, account)?;
    let [a] = &accounts[..] else {
        return Err(usage(format!("{} Cloudflare accounts are connected: name one (see serve cloudflare ls)", accounts.len())));
    };
    let all = zones(app, a)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("{} has no zones.", a.s("name")));
        return Ok(());
    }
    let rows = all.iter().map(|z| {
        let status = if z.yes("paused") { format!("{} (paused)", z.s("status")) } else { z.s("status").to_owned() };
        vec![z.s("name").into(), ui::status(&status), z["plan"].s("name").into(), z.s("id").into()]
    });
    ui::table(&["ZONE", "STATUS", "PLAN", "ID"], rows.collect());
    Ok(())
}

impl SetRecord {
    fn run(self, app: &App, account: Option<&str>, json: bool) -> Result {
        let kind = self.kind.to_uppercase();
        if self.proxied && !matches!(kind.as_str(), "A" | "AAAA" | "CNAME") {
            return Err(usage("only A, AAAA and CNAME records can be proxied"));
        }
        let (z, path) = zone(app, account, &self.zone)?;
        let name = if self.name == "@" { z.s("name") } else { &self.name };
        let mut body = json!({ "type": kind, "name": name, "content": self.content, "proxied": self.proxied, "recordId": self.id });
        if let Some(n) = self.ttl {
            body["ttl"] = n.into();
        }
        if let Some(n) = self.priority {
            body["priority"] = n.into();
        }
        if let Some(c) = self.comment.filter(|c| !c.is_empty()) {
            body["comment"] = c.into();
        }
        let r = app.api()?.put(&format!("{path}/dns"), &body)?;
        if self.out.json || json {
            return ui::json(&r);
        }
        let done = if self.id.is_some() { "Changed" } else { "Created" };
        ui::success(&format!("{done} {kind} {} → {} in {}.", ui::bold(or(r.s("name"), name)), or(r.s("content"), &self.content), z.s("name")));
        if let Some(id) = r.text("id") {
            ui::line(&ui::dim(&format!("Record id: {id}")));
        }
        Ok(())
    }
}

/* Tunnels: a server's domains work without open ports */

/// Cloudflare Tunnels: list, create, remove
///
/// List the Cloudflare Tunnels (one per server and account) with the domains routed through each. Tunnels let a server serve its domains
/// without open ports or a public address.
#[derive(Args)]
struct Tunnels {
    /// The Cloudflare account (name or id); every account by default
    #[arg(long, global = true, value_name = "NAME")]
    account: Option<String>,
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<TunnelsCommand>,
}

#[derive(Subcommand)]
enum TunnelsCommand {
    /// List Cloudflare Tunnels
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Create a tunnel from a server
    ///
    /// Create a Cloudflare Tunnel from a server: Serve starts a connector there. The server's domains can then route through Cloudflare
    /// (choose it per domain in the dashboard), and domains that used a tunnel on this server before come back by themselves.
    #[command(after_help = "Examples:\n  serve cloudflare tunnels create web-1\n  serve cloudflare tunnels create web-1 --account work")]
    Create { server: String },
    /// Remove a tunnel
    ///
    /// Remove a server's tunnel: the connector stops and the tunnel is deleted on Cloudflare. Its domains stop working until a tunnel runs on
    /// the server again (they reconnect by themselves then). Asks for the server's name unless --yes.
    #[command(
        visible_aliases = ["remove", "delete"],
        after_help = "Examples:\n  serve cloudflare tunnels rm web-1\n  serve cloudflare tunnels rm web-1 --account work --yes"
    )]
    Rm {
        #[arg(value_name = "SERVER_OR_TUNNEL")]
        name: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
}

/// All hosts that go through a tunnel, for a person to read.
fn hosts(t: &Value) -> Vec<String> {
    let own = t.text("dashboard").map(|d| format!("{d} (the dashboard)"));
    let more = Some(t.int("otherDomains")).filter(|n| *n > 0).map(|n| format!("{n} more in projects you cannot see"));
    own.into_iter().chain(t.list("domains").iter().map(|d| d.s("hostname").to_owned())).chain(more).collect()
}

fn domains(t: &Value) -> String {
    let count = t.list("domains").len() as i64 + t.int("otherDomains") + i64::from(t.text("dashboard").is_some());
    match (count, t.list("domains"), t.text("dashboard")) {
        (0, ..) => "none".into(),
        (1, [one], _) => one.s("hostname").into(),
        (1, _, Some(d)) => d.into(),
        (n, ..) => n.to_string(),
    }
}

impl Tunnels {
    fn run(self, app: &App, json: bool) -> Result {
        let account = self.account.as_deref();
        let json = json || self.out.json;
        match self.command {
            None => list_tunnels(app, account, json),
            Some(TunnelsCommand::Ls(out)) => list_tunnels(app, account, out.json || json),
            Some(TunnelsCommand::Create { server }) => {
                is_list_only(json)?;
                let s = servers::find(app, &server)?;
                let account = pick_account(app, account, "--account")?;
                let r = {
                    let _wheel = ui::Spinner::new(&format!("Creating a tunnel from {}", s.s("name")));
                    needs(app.api()?.post(&format!("/cloudflare/accounts/{}/tunnels", p(&account)), &json!({ "serverId": s["id"] })), INTEGRATIONS)?
                };
                ui::success(&format!("Created the tunnel {} from {} ({}).", r["tunnel"].s("name"), s.s("name"), r["tunnel"].s("status")));
                let back = r.texts("reconnected");
                if !back.is_empty() {
                    ui::info(&format!("Reconnected: {}", back.join(", ")));
                }
                r.list("failed").iter().for_each(|f| ui::warn(&format!("{} did not reconnect: {}", f.s("hostname"), f.s("error"))));
                Ok(())
            }
            Some(TunnelsCommand::Rm { name, yes }) => {
                is_list_only(json)?;
                remove_tunnel(app, account, &name, yes)
            }
        }
    }
}

/// Of each account: the account, and a tunnel.
fn tunnels(app: &App, account: Option<&str>) -> Result<Vec<(Value, Value)>> {
    let mut all = Vec::new();
    for a in accounts(app, account)? {
        let own = needs(app.api()?.list(&format!("{}/tunnels", ACCOUNTS.at(&a)), "tunnels"), INTEGRATIONS)?;
        all.extend(own.into_iter().map(|t| (a.clone(), t)));
    }
    Ok(all)
}

fn list_tunnels(app: &App, account: Option<&str>, json: bool) -> Result {
    let all = tunnels(app, account)?;
    if json {
        return ui::json(&all.into_iter().map(|(_, t)| t).collect());
    }
    if all.is_empty() {
        ui::info("No tunnels yet. Make one with `serve cloudflare tunnels create <server>`.");
        return Ok(());
    }
    let rows = all.iter().map(|(a, t)| vec![t.s("serverName").into(), ui::status(t.s("status")), a.s("name").into(), domains(t), t.s("id").into()]);
    ui::table(&["SERVER", "STATUS", "ACCOUNT", "DOMAINS", "ID"], rows.collect());
    for (_, t) in all.iter().filter(|(_, t)| t.s("status") != "healthy") {
        if let Some(m) = t.text("statusMessage") {
            ui::warn(&format!("{}: {m}", t.s("serverName")));
        }
    }
    Ok(())
}

fn remove_tunnel(app: &App, account: Option<&str>, name: &str, yes: bool) -> Result {
    let is_it = |t: &Value| [t.s("id"), t.s("serverId"), t.s("name")].contains(&name) || t.s("serverName").to_lowercase() == name.to_lowercase();
    let found: Vec<(Value, Value)> = tunnels(app, account)?.into_iter().filter(|(_, t)| is_it(t)).collect();
    let (a, t) = match &found[..] {
        [] => bail!("no tunnel runs on \"{name}\". See `serve cloudflare tunnels`"),
        [one] => one,
        _ => return Err(usage(format!("{name} has tunnels to {} accounts: pass --account or the tunnel id", found.len()))),
    };
    let (server, hosts) = (t.s("serverName"), hosts(t));
    if !hosts.is_empty() {
        ui::warn(&format!("These stop working until a tunnel runs on {server} again: {}", hosts.join(", ")));
    }
    confirm_name(&format!("the tunnel of {server}"), server, yes)?;
    needs(app.api()?.delete(&format!("{}/tunnels/{}", ACCOUNTS.at(a), p(t.s("id")))), INTEGRATIONS)?;
    ui::success(&format!("Removed the tunnel of {server}."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_goes_through_a_tunnel() {
        let t = |v: Value| (domains(&v), hosts(&v).join(", "));
        assert_eq!(t(json!({})), ("none".into(), String::new()));
        assert_eq!(t(json!({ "domains": [{ "hostname": "a.test" }] })), ("a.test".into(), "a.test".into()));
        assert_eq!(t(json!({ "dashboard": "d.test", "otherDomains": 2 })), ("3".into(), "d.test (the dashboard), 2 more in projects you cannot see".into()));
    }
}
