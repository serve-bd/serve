//! The domains of a service.

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, is_list_only};
use crate::{
    api::{Json, empty, p},
    app::{App, Kind},
    errors::{ERROR, Exit, Result, usage},
    ui,
};

/// List, add and remove the service's domains
#[derive(Args)]
pub struct Domains {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<DomainsCommand>,
}

#[derive(Subcommand)]
enum DomainsCommand {
    /// List the service's domains
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Add a domain (HTTPS with a free certificate)
    ///
    /// Add a domain to the service. Point its DNS at the server first; HTTPS uses a free certificate unless --no-https.
    Add {
        host: String,
        /// Serve plain HTTP only
        #[arg(long)]
        no_https: bool,
    },
    /// Remove a domain
    #[command(visible_alias = "remove")]
    Rm {
        host: String,
    },
    /// Add a generated domain (a free address on the server's wildcard domain)
    ///
    /// Add a generated domain to the service: a free address on the server's wildcard domain, or on sslip.io when the server has
    /// none. Useful when you have no domain of your own yet, or removed the one Serve made.
    #[command(after_help = "Examples:\n  serve domains generate\n  serve domains generate --service api")]
    Generate,
    /// Check where a domain's DNS points
    ///
    /// Look up the domain in public DNS and say whether it points at the service's server. Exits with 1 when it does not (yet), so
    /// scripts can wait for DNS.
    #[command(after_help = "Examples:\n  serve domains check shop.example.com\n  serve domains check shop.example.com --json")]
    Check {
        domain: String,
        #[command(flatten)]
        out: Output,
    },
    /// Ask for the domain's HTTPS certificate again
    ///
    /// Ask for the domain's free HTTPS certificate again, for example after fixing its DNS. The certificate comes in the
    /// background, usually within a minute.
    #[command(visible_alias = "retry-certificate", after_help = "Examples:\n  serve domains retry-cert shop.example.com")]
    RetryCert {
        domain: String,
    },
    Set(Set),
}

/// "https://example.com/" is example.com.
pub fn host_only(typed: &str) -> String {
    match url::Url::parse(typed) {
        Ok(u) if u.host_str().is_some() => format!("{}{}", u.host_str().unwrap_or_default(), u.port().map(|p| format!(":{p}")).unwrap_or_default()),
        _ => typed.trim_end_matches('/').to_owned(),
    }
}

fn of(app: &App, s: &Value) -> Result<Vec<Value>> {
    app.api()?.list(&format!("/services/{}/domains", p(s.s("id"))), "domains")
}

/// By its name or address, or its id.
fn find(app: &App, s: &Value, name: &str) -> Result<Value> {
    let (all, host) = (of(app, s)?, host_only(name));
    if let Some(d) = all.iter().find(|d| d.s("hostname").eq_ignore_ascii_case(&host) || d.s("id") == name) {
        return Ok(d.clone());
    }
    if all.is_empty() {
        bail!("{} has no domains", s.s("name"));
    }
    bail!("{} has no domain {host}. It has: {}", s.s("name"), all.iter().map(|d| d.s("hostname")).collect::<Vec<_>>().join(", "))
}

impl Domains {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.out.json),
            Some(DomainsCommand::Ls(out)) => return list(app, out.json || self.out.json),
            Some(c) => c,
        };
        if !matches!(command, DomainsCommand::Check { .. }) {
            is_list_only(self.out.json)?;
        }
        match command {
            DomainsCommand::Ls(_) => Ok(()),
            DomainsCommand::Set(c) => c.run(app),
            DomainsCommand::Check { domain, out } => check(app, &domain, out.json || self.out.json),
            DomainsCommand::Add { host, no_https } => {
                let (s, host) = (app.target(Kind::Any)?, host_only(&host));
                app.api()?.post(&format!("/services/{}/domains", p(s.s("id"))), &json!({ "hostname": host, "https": !no_https }))?;
                ui::success(&format!("Added {} to {}.", ui::bold(&host), s.s("name")));
                Ok(())
            }
            DomainsCommand::Rm { host } => {
                let s = app.target(Kind::Any)?;
                let d = find(app, &s, &host)?;
                app.api()?.delete(&format!("/domains/{}", p(d.s("id"))))?;
                ui::success(&format!("Removed {} from {}.", ui::bold(d.s("hostname")), s.s("name")));
                Ok(())
            }
            DomainsCommand::Generate => {
                let s = app.target(Kind::Any)?;
                let before = of(app, &s)?;
                app.api()?.post(&format!("/services/{}/domains/generate", p(s.s("id"))), &empty())?;
                let new = of(app, &s).ok().and_then(|all| all.into_iter().find(|d| before.iter().all(|b| b["id"] != d["id"])));
                ui::success(&match new {
                    Some(d) => format!("Added {} to {}.", ui::bold(d.s("url")), s.s("name")),
                    None => format!("Added a generated domain to {}.", s.s("name")),
                });
                Ok(())
            }
            DomainsCommand::RetryCert { domain } => {
                let s = app.target(Kind::Any)?;
                let d = find(app, &s, &domain)?;
                let host = d.s("hostname");
                if !d.yes("https") {
                    bail!("{host} is served over plain HTTP, so it has no certificate. Turn HTTPS on with `serve domains set {host} --https`");
                }
                app.api()?.post(&format!("/domains/{}/retry-certificate", p(d.s("id"))), &empty())?;
                ui::success(&format!("Asked for the certificate of {} again. It usually comes within a minute.", ui::bold(host)));
                ui::line(&ui::dim(&format!("Check that DNS points at the server with `serve domains check {host}`.")));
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
        ui::info(&format!("{} has no domains. Add one with `serve domains add <host>`.", s.s("name")));
        return Ok(());
    }
    let notes = |d: &Value| [("primary", "main"), ("generated", "generated")].iter().filter(|(k, _)| d.yes(k)).map(|(_, t)| *t).collect::<Vec<_>>().join(", ");
    ui::table(&["URL", ""], all.iter().map(|d| vec![d.s("url").into(), ui::out_dim(&notes(d))]).collect());
    Ok(())
}

fn check(app: &App, domain: &str, json: bool) -> Result {
    let s = app.target(Kind::Any)?;
    let d = find(app, &s, domain)?;
    let r = app.api()?.post(&format!("/domains/{}/check-dns", p(d.s("id"))), &empty())?;
    let dns = &r["dns"];
    if json {
        return ui::json(dns);
    }
    let (host, records) = (ui::bold(d.s("hostname")), dns.texts("records").join(", "));
    match dns.s("status") {
        "ok" => {
            ui::success(&if records.is_empty() {
                format!("{host} works without a DNS record (it names the server's address).")
            } else {
                format!("{host} points at the server ({records}).")
            });
            return Ok(());
        }
        "proxied" => {
            ui::warn(&format!("{host} points at a proxy ({records}), so where it ends up cannot be seen from here."));
            ui::line(&ui::dim("Connect the DNS account in the dashboard to check it, or open the site to see whether it works."));
            return Ok(());
        }
        "missing" => ui::warn(&format!("{host} has no A record yet. Add one pointing at the server, then check again.")),
        "wrong" => ui::warn(&format!("{host} points at {records}, not at the service's server.")),
        _ => ui::warn(&format!("{host} points at {records}, but the server's public address is not known, so Serve cannot tell whether that is right.")),
    }
    Err(Exit(ERROR, String::new()).into())
}

/// Change a domain: main domain, redirect, port, HTTPS
///
/// Change the settings of one of the service's domains. Only the flags you pass change. --primary makes it the main domain,
/// --redirect sends every visit to another address, --port picks the container port it reaches, --https and --force-https turn
/// HTTPS on or off.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve domains set shop.example.com --primary\n  serve domains set www.shop.example.com --redirect https://shop.example.com\n  serve domains set api.example.com --port 8080"
)]
struct Set {
    domain: String,
    /// Make it the main domain
    #[arg(long)]
    primary: bool,
    /// Send visits to this address
    #[arg(long, value_name = "URL", conflicts_with = "no_redirect", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    redirect: Option<String>,
    /// Stop redirecting and serve the app
    #[arg(long)]
    no_redirect: bool,
    /// The container port it reaches (0 for the service's own)
    #[arg(long)]
    port: Option<u16>,
    /// HTTPS with a free certificate (--https=false for plain HTTP)
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    https: Option<bool>,
    /// Send http:// visits to https:// (--force-https=false to stop)
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    force_https: Option<bool>,
    /// For a compose stack: the service it reaches
    #[arg(long, value_name = "SERVICE")]
    compose_service: Option<String>,
}

impl Set {
    fn run(self, app: &App) -> Result {
        let mut body = empty();
        if let Some(to) = self.redirect {
            body["redirectTo"] = to.into();
        }
        if self.no_redirect {
            body["redirectTo"] = Value::Null;
        }
        if let Some(n) = self.port {
            body["port"] = if n == 0 { Value::Null } else { n.into() };
        }
        if let Some(on) = self.https {
            body["https"] = on.into();
        }
        if let Some(on) = self.force_https {
            body["forceHttps"] = on.into();
        }
        if let Some(name) = self.compose_service {
            body["composeService"] = if name.is_empty() { Value::Null } else { name.into() };
        }
        if self.primary {
            body["primary"] = true.into();
        }
        if body == empty() {
            return Err(usage("nothing to change: pass at least one flag (see --help)"));
        }
        let s = app.target(Kind::Any)?;
        let d = find(app, &s, &self.domain)?;
        let r = app.api()?.patch(&format!("/domains/{}", p(d.s("id"))), &body)?;
        ui::success(&format!("Updated {}.", ui::bold(d.s("hostname"))));
        if self.https == Some(true) && !r["domain"].yes("https") {
            ui::warn(&format!("{} is reached through a tunnel, which gives it HTTPS itself: HTTPS at the server stays off.", d.s("hostname")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn takes_an_address_for_a_host() {
        assert_eq!(["https://a.test/", "a.test", "a.test/", "http://a.test:8080/x"].map(super::host_only), ["a.test", "a.test", "a.test", "a.test:8080"]);
    }
}
