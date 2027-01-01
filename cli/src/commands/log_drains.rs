//! Log drains: where the logs of the containers are sent.

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

use super::{INTEGRATIONS, Output, confirm_name, is_list_only, needs, pick, project_ids, secret};
use crate::{
    api::{Json, empty, p},
    app::App,
    errors::{Result, usage},
    ui,
};

/// Log drains: list, add, test, delete
///
/// List the log drains: destinations the containers' logs are sent to (an HTTP endpoint, Grafana Loki, Elasticsearch or OpenSearch, Splunk, or
/// syslog). Header values and passwords are never shown.
#[derive(Args)]
pub struct LogDrains {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<LogDrainsCommand>,
}

#[derive(Subcommand)]
enum LogDrainsCommand {
    /// List log drains
    #[command(visible_alias = "list")]
    Ls(Output),
    Add(Add),
    /// Send a test line to a log drain
    ///
    /// Send one sample line to a log drain, the way the log collector sends them. When it fails, the error says what the destination answered.
    #[command(after_help = "Examples:\n  serve log-drains test axiom")]
    Test {
        #[arg(value_name = "DRAIN")]
        name: String,
    },
    /// Delete a log drain
    ///
    /// Delete a log drain: its logs stop being sent within a minute. Asks for its name unless --yes.
    #[command(visible_aliases = ["remove", "delete"], after_help = "Examples:\n  serve log-drains rm axiom")]
    Rm {
        #[arg(value_name = "DRAIN")]
        name: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Kind {
    Http,
    Loki,
    Elasticsearch,
    Splunk,
    Syslog,
}

/// Add a log drain
///
/// Add a log drain: Serve sends the logs of the projects and services you pick to it, from every server, within a minute.
///
/// --kind is http (JSON batches; --header names a header such as Authorization, the secret is its value), loki or elasticsearch (--username,
/// the secret is the password), splunk (the secret is the HEC token; --index, --sourcetype) or syslog (--url tcp://, tls:// or udp:// with a
/// port). Give the secret with --secret-file or --secret-stdin, or type it when asked.
///
/// Pick whose logs are sent with --projects and --services (comma separated), or --all-projects. --insecure here accepts a self-signed
/// certificate of the destination.
#[derive(Args)]
#[command(
    group(clap::ArgGroup::new("whose").required(true).multiple(true).args(["projects", "services", "all_projects"])),
    after_help = "Examples:\n  serve log-drains add axiom --kind http --url https://api.axiom.co/v1/datasets/logs/ingest \\\n    --header Authorization --secret-stdin --all-projects < token.txt\n  serve log-drains add loki --kind loki --url https://loki.example.com --username serve --projects shop\n  serve log-drains add papertrail --kind syslog --url tls://logs.papertrailapp.com:12345 --services web,api"
)]
struct Add {
    name: String,
    /// What takes the logs
    #[arg(long)]
    kind: Kind,
    /// Where the logs go
    #[arg(long)]
    url: String,
    /// http: the name of the header the secret goes in (like Authorization)
    #[arg(long, value_name = "NAME")]
    header: Option<String>,
    /// loki, elasticsearch: the user name
    #[arg(long, value_name = "NAME")]
    username: Option<String>,
    /// elasticsearch, splunk: the index
    #[arg(long)]
    index: Option<String>,
    /// splunk: the source type
    #[arg(long)]
    sourcetype: Option<String>,
    /// Send these projects' logs (names or ids, comma separated)
    #[arg(long, value_delimiter = ',', value_name = "NAMES")]
    projects: Vec<String>,
    /// Send these services' logs (names or ids, comma separated)
    #[arg(long = "services", value_delimiter = ',', value_name = "NAMES")]
    services: Vec<String>,
    /// Send the logs of every project there is now
    #[arg(long, conflicts_with = "projects")]
    all_projects: bool,
    /// The header value, password or token (it stays in your shell history: prefer --secret-file or --secret-stdin)
    #[arg(long)]
    secret: Option<String>,
    /// Read the secret from this file (- for stdin)
    #[arg(long, value_name = "FILE")]
    secret_file: Option<String>,
    /// Read the secret from standard input
    #[arg(long)]
    secret_stdin: bool,
}

fn all(app: &App) -> Result<Vec<Value>> {
    needs(app.api()?.list("/log-drains", "drains"), INTEGRATIONS)
}

fn find(app: &App, name: &str) -> Result<(Value, String)> {
    let d = pick(&all(app)?, name, "log drain", "serve log-drains", &["name"])?.clone();
    let path = format!("/log-drains/{}", p(d.s("id")));
    Ok((d, path))
}

/// "2 projects, 1 service".
fn sends(d: &Value) -> String {
    let count = |key: &str, word: &str| match d.list(key).len() {
        0 => None,
        1 => Some(format!("1 {word}")),
        n => Some(format!("{n} {word}s")),
    };
    let parts = [count("projectIds", "project"), count("serviceIds", "service")].into_iter().flatten().collect::<Vec<_>>();
    if parts.is_empty() { "nothing".into() } else { parts.join(", ") }
}

impl LogDrains {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list(app, self.out.json),
            Some(LogDrainsCommand::Ls(out)) => return list(app, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json)?;
        match command {
            LogDrainsCommand::Ls(_) => {}
            LogDrainsCommand::Add(c) => return c.run(app),
            LogDrainsCommand::Test { name } => {
                let (d, path) = find(app, &name)?;
                needs(app.api()?.post(&format!("{path}/test"), &empty()), INTEGRATIONS)?;
                ui::success(&format!("The test line reached {}.", d.s("name")));
            }
            LogDrainsCommand::Rm { name, yes } => {
                let (d, path) = find(app, &name)?;
                let name = d.s("name");
                confirm_name(&format!("the log drain {name}"), name, yes)?;
                needs(app.api()?.delete(&path), INTEGRATIONS)?;
                ui::success(&format!("Deleted the log drain {name}."));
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
        ui::info("No log drains yet. Add one with `serve log-drains add`.");
        return Ok(());
    }
    let rows = all.iter().map(|d| {
        let state = if d.yes("enabled") { "on" } else { "off" };
        vec![d.s("name").into(), d.s("kind").into(), d.s("url").into(), sends(d), state.into(), d.s("id").into()]
    });
    ui::table(&["NAME", "KIND", "URL", "SENDS", "", "ID"], rows.collect());
    Ok(())
}

impl Kind {
    fn name(self) -> String {
        self.to_possible_value().map(|v| v.get_name().to_owned()).unwrap_or_default()
    }

    fn check(self, url: &str) -> Result {
        let url = url::Url::parse(url).ok().filter(url::Url::has_host).ok_or_else(|| usage("--url is a full address, like https://logs.example.com/ingest or tls://host:6514"))?;
        match (self, url.scheme()) {
            (Self::Syslog, "tcp" | "tls" | "udp") => Ok(()),
            (Self::Syslog, _) => Err(usage("a syslog --url starts with tcp://, tls:// or udp:// and has a port")),
            (_, "http" | "https") => Ok(()),
            _ => Err(usage(format!("a {} --url starts with http:// or https://", self.name()))),
        }
    }
}

impl Add {
    fn run(self, app: &App) -> Result {
        // Of the destination, and not of the dashboard.
        let insecure = app.take_insecure();
        self.kind.check(&self.url)?;
        let (header, kind) = (self.header.filter(|h| !h.is_empty()), self.kind);
        if header.is_some() && kind != Kind::Http {
            return Err(usage("--header is for http drains"));
        }
        let is_given = self.secret.is_some() || self.secret_file.is_some() || self.secret_stdin;
        if is_given && kind == Kind::Syslog {
            return Err(usage("syslog drains take no secret"));
        }
        if is_given && kind == Kind::Http && header.is_none() {
            return Err(usage("an http drain's secret is a header value: name the header with --header"));
        }
        let projects = if self.all_projects { app.api()?.list("/projects", "projects")?.iter().map(|p| p.s("id").to_owned()).collect() } else { project_ids(app, &self.projects)? };
        let services = self.services.iter().map(|n| app.find_service(n, "", "").map(|s| s["id"].clone())).collect::<Result<Vec<_>>>()?;
        let mut body = json!({ "name": self.name, "kind": kind.name(), "url": self.url, "projectIds": projects, "serviceIds": services, "insecure": insecure });
        if is_given || kind == Kind::Splunk || header.is_some() {
            let (what, key) = match kind {
                Kind::Http => ("header value", "headerValue"),
                Kind::Splunk => ("HEC token", "password"),
                _ => ("password", "password"),
            };
            body[key] = secret(self.secret, self.secret_file, self.secret_stdin, what, "secret")?.into();
        }
        for (key, value) in [("headerName", header), ("username", self.username), ("index", self.index), ("sourcetype", self.sourcetype)] {
            if let Some(v) = value.filter(|v| !v.is_empty()) {
                body[key] = v.into();
            }
        }
        needs(app.api()?.post("/log-drains", &body), INTEGRATIONS)?;
        ui::success(&format!("Added the log drain {}. Logs start arriving within a minute.", self.name));
        ui::line(&ui::dim(&format!("Send a test line with `serve log-drains test {}`.", self.name)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_where_logs_go() {
        assert!(Kind::Http.check("https://a.test/x").is_ok() && Kind::Syslog.check("tls://a.test:6514").is_ok());
        assert!(Kind::Loki.check("tcp://a.test:1").unwrap_err().to_string().starts_with("a loki --url"));
        assert!(Kind::Syslog.check("https://a.test").is_err() && Kind::Http.check("a.test").is_err());
        assert_eq!(sends(&json!({ "projectIds": ["a", "b"], "serviceIds": ["c"] })), "2 projects, 1 service");
    }
}
