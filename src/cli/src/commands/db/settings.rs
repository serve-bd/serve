//! How a database runs, and who can reach it.

use anyhow::{anyhow, bail};
use clap::Args;
use serde_json::{Value, json};

use super::{at, target};
use crate::{
    api::{Json, empty, p},
    app::App,
    commands::{parts, read_text},
    errors::{Result, usage},
    ui,
};

/// Change how a database runs: image, arguments, config file, TLS
///
/// Change settings of the database's container. Only the flags you pass change; an empty value ("") goes back to Serve's default.
///
/// Most changes take effect when the database restarts: --apply restarts it now, or run serve db apply later. The database is the linked one,
/// the one named, or --service.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve db config --image postgis/postgis:17-3.5 --apply\n  serve db config mysql --charset utf8mb4 --collation utf8mb4_unicode_ci\n  serve db config --custom-config ./postgresql.conf --apply\n  serve db config --tls require"
)]
pub struct Config {
    #[arg(value_name = "DATABASE")]
    name: Option<String>,
    /// The image to run instead of the engine's (like postgis/postgis:17-3.5)
    #[arg(long)]
    image: Option<String>,
    /// Arguments for initdb when the data is first made (PostgreSQL)
    #[arg(long, value_name = "ARGUMENTS", allow_hyphen_values = true)]
    initdb_args: Option<String>,
    /// How logins are checked (PostgreSQL; trust needs variables.view-secrets)
    #[arg(long, value_parser = ["scram-sha-256", "md5", "trust", ""], value_name = "METHOD")]
    auth_method: Option<String>,
    /// The character set (MySQL, MariaDB)
    #[arg(long)]
    charset: Option<String>,
    /// The collation (MySQL, MariaDB)
    #[arg(long)]
    collation: Option<String>,
    /// A config file for the engine (- for standard input, "" to remove)
    #[arg(long, value_name = "FILE")]
    custom_config: Option<String>,
    /// More arguments for the server process
    #[arg(long, value_name = "ARGUMENTS", allow_hyphen_values = true)]
    extra_args: Option<String>,
    /// Where the data volume is mounted in the container
    #[arg(long, value_name = "PATH")]
    data_path: Option<String>,
    /// Encrypted connections
    #[arg(long, value_parser = ["off", "prefer", "require"], value_name = "MODE")]
    tls: Option<String>,
    /// Restart the database with the new settings now
    #[arg(long)]
    apply: bool,
}

impl Config {
    pub fn run(self, app: &App) -> Result {
        let mut body = empty();
        // An empty text goes as it is: for the API it is "the usual".
        let texts = [
            ("image", self.image),
            ("initdbArgs", self.initdb_args),
            ("charset", self.charset),
            ("collation", self.collation),
            ("extraArgs", self.extra_args),
            ("dataMountPath", self.data_path),
            ("customConfig", self.custom_config.map(|f| if f.is_empty() { Ok(f) } else { read_text(&f) }).transpose()?),
        ];
        for (key, value) in texts {
            if let Some(v) = value {
                body[key] = v.into();
            }
        }
        if let Some(m) = self.auth_method {
            body["hostAuthMethod"] = if m.is_empty() { Value::Null } else { m.into() };
        }
        if let Some(t) = self.tls {
            body["tls"] = if t == "off" { Value::Null } else { json!({ "enabled": true, "mode": t }) };
        }
        if body == empty() {
            return Err(usage("pass a setting to change, like --image or --tls (see --help)"));
        }
        let s = target(app, self.name)?;
        if self.apply {
            body["apply"] = true.into();
        }
        let r = app.api()?.patch(&at(&s, "database"), &body)?;
        let more = if self.apply { " It restarts with them." } else { "" };
        ui::success(&format!("Saved the settings of {}.{more}", ui::bold(s.s("name"))));
        if !self.apply && r.yes("restart") {
            ui::line(&ui::dim(&format!("They take effect when it restarts: `serve db apply -s {}`.", s.s("name"))));
        }
        Ok(())
    }
}

/// The --allow of a command: repeated or with commas. "" alone is nobody in particular, so everyone.
fn allowed(all: &[String]) -> Value {
    all.iter().flat_map(|a| parts(a)).collect()
}

/// Show, open or close a database's public port
///
/// Without on or off, show whether the database can be reached from outside Serve.
///
/// on opens a public port on the database's server (--port picks it, else Serve picks a free one; a port once opened stays until it is
/// closed). --allow lets only these addresses or ranges through (repeat it; --allow "" lets everyone with the password). off closes the port.
/// The database restarts for either. The database is the linked one, the one named, or --service.
///
/// Print the address that works from outside with serve db url --public.
#[derive(Args)]
#[command(
    override_usage = "serve db public [OPTIONS] [DATABASE] [on|off]",
    after_help = "Examples:\n  serve db public\n  serve db public on\n  serve db public postgres on --port 5433 --allow 203.0.113.7\n  serve db public off"
)]
pub struct Public {
    /// The database, and on or off
    #[arg(num_args = 0..=2, value_name = "WORDS")]
    words: Vec<String>,
    /// The public port (default: a free one)
    #[arg(long, value_parser = clap::value_parser!(u16).range(1024..))]
    port: Option<u16>,
    /// Only let this address or range through (repeat; "" for everyone)
    #[arg(long, value_name = "ADDRESS")]
    allow: Vec<String>,
}

impl Public {
    pub fn run(mut self, app: &App) -> Result {
        let open = match self.words.last().map(String::as_str) {
            Some("on") => Some(true),
            Some("off") => Some(false),
            _ => None,
        };
        if open.is_some() {
            self.words.pop();
        }
        if self.words.len() > 1 {
            return Err(usage(format!("say on or off after the database, like `serve db public {} on`", self.words[0])));
        }
        if open != Some(true) && (self.port.is_some() || !self.allow.is_empty()) {
            return Err(usage("--port and --allow go with on"));
        }
        let s = target(app, self.words.pop())?;
        let (now, name, api) = (&s["database"], s.s("name"), app.api()?);
        let port = now["publicPort"].as_i64();
        let Some(open) = open else {
            let Some(port) = port else {
                ui::out(&format!("{name} has no public port: only services in its environment can connect."));
                return Ok(());
            };
            let list = now.texts("publicAllow");
            let who = match now.s("publicBind") {
                "127.0.0.1" => "this server only".into(),
                _ if list.is_empty() => "everyone with the password".into(),
                _ => list.join(", "),
            };
            ui::pairs([("Public port", port.to_string()), ("Allowed", who), ("Domain", now.s("domain").into())]);
            return Ok(());
        };
        let mut change = json!({ "publicPort": null });
        if open {
            change["publicPort"] = self.port.map_or_else(|| "auto".into(), Value::from);
            change["publicBind"] = "0.0.0.0".into();
            if !self.allow.is_empty() {
                change["publicAllow"] = allowed(&self.allow);
            }
        } else if port.is_none() {
            ui::info(&format!("{name} has no public port."));
            return Ok(());
        } else if let Some(d) = now.text("domain") {
            bail!("{name} is on the domain {d}, which uses its public port. Take it off first: `serve db domain --remove -s {name}`");
        }
        let r = api.patch(&format!("/services/{}", p(s.s("id"))), &json!({ "database": change }))?;
        api.post(&at(&s, "database/apply"), &empty()).map_err(|e| anyhow!("saved, but {name} could not restart: {e}. Restart it with `serve db apply -s {name}`"))?;
        if !open {
            ui::success(&format!("Closed the public port of {}. It restarts without it.", ui::bold(name)));
            return Ok(());
        }
        let port = r["service"]["database"]["publicPort"].as_i64().map(|n| format!(" {n}")).unwrap_or_default();
        ui::success(&format!("Opened public port{port} for {}. It restarts with it.", ui::bold(name)));
        ui::line(&ui::dim(&format!("Print the address with `serve db url {name} --public`.")));
        Ok(())
    }
}

/// Show, set or remove a database's domain
///
/// Without a hostname, show the database's domain. With one, put the database on it: it gets a public port of its own (opened when it has
/// none) and TLS with the domain's certificate. Serve makes the DNS record when the domain is in a connected Cloudflare account; otherwise
/// point an A record at the server. --allow lets only these addresses or ranges through its port (repeat it; --allow "" for everyone with the
/// password).
///
/// --remove takes the database off its domain, and closes the port the domain opened. The database is the linked one, or --service.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve db domain db.example.com -s postgres\n  serve db domain db.example.com --allow 203.0.113.0/24\n  serve db domain --remove")]
pub struct Domain {
    #[arg(conflicts_with = "remove")]
    hostname: Option<String>,
    /// Take the database off its domain
    #[arg(long)]
    remove: bool,
    /// Only let this address or range through (repeat; "" for everyone)
    #[arg(long, value_name = "ADDRESS", requires = "hostname")]
    allow: Vec<String>,
}

impl Domain {
    pub fn run(self, app: &App) -> Result {
        let s = target(app, None)?;
        let name = s.s("name");
        if self.hostname.is_none() && !self.remove {
            match s["database"].text("domain") {
                Some(d) => ui::out(d),
                None => ui::out(&format!("{name} has no domain.")),
            }
            return Ok(());
        }
        let mut body = json!({ "hostname": self.hostname, "via": "direct" });
        if !self.allow.is_empty() {
            body["allow"] = allowed(&self.allow);
        }
        let r = app.api()?.put(&at(&s, "database/domain"), &body)?;
        ui::success(&match self.hostname {
            None => format!("Took {} off its domain.", ui::bold(name)),
            Some(h) => format!("Put {} on {h}{}.", ui::bold(name), r["port"].as_i64().map(|n| format!(" (port {n})")).unwrap_or_default()),
        });
        r.texts("warnings").iter().for_each(|w| ui::warn(w));
        Ok(())
    }
}
