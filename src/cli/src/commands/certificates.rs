//! TLS certificates.

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand, builder::PossibleValuesParser};
use serde_json::{Value, json};

use super::{INTEGRATIONS, Output, PAUSE, cloudflare, confirm_name, domains::host_only, is_list_only, needs, pick, servers, ssh_keys::read_key_file, when};
use crate::{
    api::{Json, empty, p},
    app::{App, or},
    complete,
    errors::{Result, usage},
    text::clean_line,
    ui,
};

const PROVIDERS: [&str; 3] = ["letsencrypt-http", "letsencrypt-cloudflare", "cloudflare-origin"];

/// List, request, upload and renew TLS certificates
///
/// List the organization's TLS certificates: requested from Let's Encrypt or Cloudflare, or uploaded. Requesting, uploading, renewing and
/// deleting needs the Manage integrations permission.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve certificates\n  serve certificates request example.com www.example.com\n  serve certificates request '*.example.com' --cloudflare-account main\n  serve certificates renew example.com"
)]
pub struct Certificates {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<CertificatesCommand>,
}

#[derive(Subcommand)]
enum CertificatesCommand {
    /// List the certificates
    #[command(visible_alias = "list")]
    Ls(Output),
    Request(Request),
    /// Upload your own certificate and private key
    ///
    /// Upload a certificate you got elsewhere: the PEM certificate (with its chain) and its private key. Its names and expiry are read from
    /// the file. Uploaded certificates do not renew by themselves: upload a new one before it expires.
    #[command(
        after_help = "Examples:\n  serve certificates upload --cert fullchain.pem --key privkey.pem\n  serve certificates upload --cert cert.pem --key key.pem --name shop --server eu-1"
    )]
    Upload {
        /// The PEM certificate file (with its chain)
        #[arg(long, value_name = "FILE")]
        cert: String,
        /// The PEM private key file
        #[arg(long, value_name = "FILE")]
        key: String,
        /// A name for the certificate (its first domain by default)
        #[arg(long)]
        name: Option<String>,
        /// The server (name or id) whose proxy uses it (this machine by default)
        #[arg(long, value_name = "NAME", add = complete::for_servers())]
        server: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Renew a certificate now
    ///
    /// Renew a requested certificate now, by its id, name or one of its domains. Uploaded certificates are replaced by uploading a new one.
    /// --wait follows the renewal.
    #[command(after_help = "Examples:\n  serve certificates renew example.com\n  serve certificates renew example.com --wait")]
    Renew {
        certificate: String,
        /// Wait until it is renewed
        #[arg(long, short)]
        wait: bool,
    },
    /// Show the log of a certificate's last issue or renewal
    ///
    /// Show the log of the last issue or renewal of a certificate (by id, name or domain), with its error if it failed.
    #[command(after_help = "Examples:\n  serve certificates logs example.com")]
    Logs {
        certificate: String,
        #[command(flatten)]
        out: Output,
    },
    /// Delete a certificate
    ///
    /// Delete a certificate (by id, name or domain). Domains that used it fall back to any other certificate that covers them. Asks for its
    /// name unless --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve certificates rm example.com\n  serve certificates rm example.com --yes")]
    Rm {
        certificate: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
    /// Turn automatic renewal of a certificate on or off
    ///
    /// Turn automatic renewal on or off for a certificate (by id, name or domain). Serve renews certificates some weeks before they expire.
    #[command(after_help = "Examples:\n  serve certificates auto-renew off example.com")]
    AutoRenew {
        #[arg(value_parser = ["on", "off"])]
        state: String,
        certificate: String,
    },
}

/// Request a certificate for one or more domains
///
/// Request a certificate. --provider picks how it is made:
///
///   letsencrypt-http         Let's Encrypt over HTTP (the default). The domains must point at the server.
///   letsencrypt-cloudflare   Let's Encrypt over Cloudflare DNS. Needed for wildcards like *.example.com.
///   cloudflare-origin        A Cloudflare origin certificate (trusted by Cloudflare only).
///
/// A wildcard picks letsencrypt-cloudflare by itself. The Cloudflare ones use the connected account (--cloudflare-account when there are several). The certificate goes on this machine's proxy unless --server names another. --wait follows the issue until it ends.
#[derive(Args)]
#[command(
    verbatim_doc_comment,
    after_help = "Examples:\n  serve certificates request example.com www.example.com --wait\n  serve certificates request '*.example.com' --cloudflare-account main\n  serve certificates request app.example.com --server eu-1"
)]
struct Request {
    #[arg(required = true, value_name = "DOMAIN")]
    domains: Vec<String>,
    /// How it is made
    #[arg(long, value_parser = PossibleValuesParser::new(PROVIDERS))]
    provider: Option<String>,
    /// The Cloudflare account (name or id) for DNS and origin certificates
    #[arg(long, value_name = "NAME")]
    cloudflare_account: Option<String>,
    /// A name for the certificate (the first domain by default)
    #[arg(long)]
    name: Option<String>,
    /// The server (name or id) whose proxy uses it (this machine by default)
    #[arg(long, value_name = "NAME", add = complete::for_servers())]
    server: Option<String>,
    /// Wait until it is issued
    #[arg(long, short)]
    wait: bool,
    #[command(flatten)]
    out: Output,
}

fn all(app: &App) -> Result<Vec<Value>> {
    needs(app.api()?.list("/certificates", "certificates"), "the View projects permission (projects.view)")
}

/// By its id or name, or a domain that one certificate covers.
fn find(all: &[Value], name: &str) -> Result<Value> {
    let by_domain: Vec<&Value> = all.iter().filter(|c| c.texts("domains").iter().any(|d| d.eq_ignore_ascii_case(name))).collect();
    let is_named = all.iter().any(|c| c.s("id") == name || c.s("name").eq_ignore_ascii_case(name));
    match by_domain[..] {
        [one] if !is_named => Ok(one.clone()),
        [_, _, ..] if !is_named => {
            let ids: Vec<String> = by_domain.iter().map(|c| format!("{} ({})", c.s("id"), c.s("name"))).collect();
            bail!("{} certificates match \"{name}\": use the id ({})", ids.len(), ids.join(", "))
        }
        _ => pick(all, name, "certificate", "serve certificates", &["name"]).cloned(),
    }
}

fn at(c: &Value, rest: &str) -> String {
    format!("/certificates/{}{rest}", p(c.s("id")))
}

fn wait_for(app: &App, id: &str) -> Result {
    let wheel = ui::Spinner::new("Issuing the certificate...");
    let c = loop {
        std::thread::sleep(PAUSE);
        let c = all(app)?.into_iter().find(|c| c.s("id") == id).ok_or_else(|| anyhow!("the certificate was deleted while it was being issued"))?;
        if !matches!(c.s("status"), "pending" | "issuing") {
            break c;
        }
    };
    drop(wheel);
    if c.s("status") != "active" {
        let why = or(c.s("lastError"), &format!("the certificate is {}", c.s("status"))).trim_end_matches('.').to_owned();
        bail!("{}: {why}. See `serve certificates logs {id}`", c.s("name"));
    }
    ui::success(&format!("{} is active (expires {}).", ui::bold(c.s("name")), when(c.s("expiresAt"))));
    Ok(())
}

impl Certificates {
    pub fn run(self, app: &App) -> Result {
        let json = self.out.json;
        let command = match self.command {
            None => return list(app, json),
            Some(CertificatesCommand::Ls(out)) => return list(app, out.json || json),
            Some(c) => c,
        };
        use CertificatesCommand as C;
        if matches!(command, C::Renew { .. } | C::Rm { .. } | C::AutoRenew { .. }) {
            is_list_only(json)?;
        }
        let api = app.api()?;
        match command {
            C::Ls(_) => {}
            C::Request(c) => return c.run(app, json),
            C::Upload { cert, key, name, server, out } => {
                let (certificate, private) = (read_key_file(&cert)?, read_key_file(&key)?);
                if !certificate.contains("BEGIN CERTIFICATE") {
                    return Err(usage(format!("{cert} is not a PEM certificate")));
                }
                if !private.contains("PRIVATE KEY") {
                    return Err(usage(format!("{key} is not a PEM private key")));
                }
                let mut body = json!({ "name": name.unwrap_or_default(), "certificate": certificate, "privateKey": private });
                if let Some(s) = server {
                    body["serverId"] = servers::find(app, &s)?["id"].clone();
                }
                let r = needs(api.post("/certificates/upload", &body), INTEGRATIONS)?;
                if out.json || json {
                    return ui::json(&r);
                }
                ui::success(&format!("Uploaded the certificate ({}).", r.s("id")));
            }
            C::Renew { certificate, wait } => {
                let c = find(&all(app)?, &certificate)?;
                needs(api.post(&at(&c, "/renew"), &empty()), INTEGRATIONS)?;
                ui::info(&format!("Renewing {}.", ui::bold(c.s("name"))));
                if wait {
                    return wait_for(app, c.s("id"));
                }
                ui::info(&format!("Follow it with `serve certificates logs {}`.", c.s("id")));
            }
            C::Logs { certificate, out } => {
                let c = find(&all(app)?, &certificate)?;
                let r = needs(api.one(&at(&c, "/logs"), "logs"), INTEGRATIONS)?;
                if out.json || json {
                    return ui::json(&r);
                }
                if r.s("logs").trim().is_empty() {
                    ui::info(&format!("{} has no log yet ({}).", c.s("name"), r.s("status")));
                }
                r.s("logs").lines().filter(|l| !l.is_empty()).for_each(|l| ui::out(&clean_line(l, ui::has_color())));
                if let Some(e) = r.text("error").filter(|_| r.s("status") != "active") {
                    ui::error(e);
                }
            }
            C::Rm { certificate, yes } => {
                let c = find(&all(app)?, &certificate)?;
                confirm_name("a certificate", c.s("name"), yes)?;
                needs(api.delete(&at(&c, "")), INTEGRATIONS)?;
                ui::success(&format!("Deleted the certificate {}.", ui::bold(c.s("name"))));
            }
            C::AutoRenew { state, certificate } => {
                let c = find(&all(app)?, &certificate)?;
                if c.s("provider") == "custom" && state == "on" {
                    bail!("an uploaded certificate cannot renew by itself: upload a new one before it expires");
                }
                needs(api.patch(&at(&c, ""), &json!({ "autoRenew": state == "on" })), INTEGRATIONS)?;
                ui::success(&format!("Automatic renewal of {} is {state}.", ui::bold(c.s("name"))));
            }
        }
        Ok(())
    }
}

fn list(app: &App, json: bool) -> Result {
    let all = all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No certificates. Domains get theirs by themselves; request one for other names with `serve certificates request <domain>`.");
        return Ok(());
    }
    let rows = all.iter().map(|c| {
        let renews = if c.yes("autoRenew") { "on" } else { "off" };
        vec![c.s("name").into(), c.texts("domains").join(", "), ui::status(c.s("status")), c.text("expiresAt").map(when).unwrap_or_default(), renews.into(), c.s("id").into()]
    });
    ui::table(&["NAME", "DOMAINS", "STATUS", "EXPIRES", "AUTO-RENEW", "ID"], rows.collect());
    Ok(())
}

impl Request {
    fn run(self, app: &App, json: bool) -> Result {
        let usual = if self.domains.iter().any(|d| d.starts_with("*.")) { "letsencrypt-cloudflare" } else { "letsencrypt-http" };
        let provider = self.provider.as_deref().unwrap_or(usual);
        let domains: Vec<String> = self.domains.iter().map(|d| host_only(d).to_lowercase()).collect();
        let mut body = json!({ "provider": provider, "domains": domains });
        if let Some(n) = self.name.filter(|n| !n.is_empty()) {
            body["name"] = n.into();
        }
        if provider != "letsencrypt-http" {
            body["cloudflareAccountId"] = cloudflare::pick_account(app, self.cloudflare_account.as_deref(), "--cloudflare-account")?.into();
        } else if self.cloudflare_account.is_some() {
            return Err(usage("--cloudflare-account is for the letsencrypt-cloudflare and cloudflare-origin providers"));
        }
        if let Some(s) = self.server {
            body["serverId"] = servers::find(app, &s)?["id"].clone();
        }
        let r = needs(app.api()?.post("/certificates", &body), INTEGRATIONS)?;
        if (self.out.json || json) && !self.wait {
            return ui::json(&r);
        }
        ui::info(&format!("Requested a certificate for {}.", domains.join(", ")));
        if self.wait {
            return wait_for(app, r.s("id"));
        }
        ui::info(&format!("Follow it with `serve certificates` or `serve certificates logs {}`.", r.s("id")));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_by_name_or_domain() {
        let all = [
            json!({ "id": "1", "name": "shop", "domains": ["a.test", "b.test"] }),
            json!({ "id": "2", "name": "a.test", "domains": ["c.test"] }),
            json!({ "id": "3", "name": "x", "domains": ["c.test"] }),
        ];
        let find = |n| find(&all, n).map(|c| c.s("id").to_owned());
        assert_eq!((find("a.test").unwrap(), find("B.test").unwrap(), find("3").unwrap()), ("2".into(), "1".into(), "3".into()));
        assert!(find("c.test").unwrap_err().to_string().contains("2 (a.test), 3 (x)"));
        assert!(find("no").unwrap_err().to_string().contains("no certificate"));
    }
}
