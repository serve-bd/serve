//! Container registries, S3 storage, notification channels, secret managers and Git connections. Their secrets are never shown.

use std::{collections::BTreeMap, sync::LazyLock};

use clap::{Args, Subcommand, builder::PossibleValuesParser};
use serde_json::{Map, Value, json};

use super::{Gone, Output, Things, is_list_only, names_of, parts, project_ids, secret};
use crate::{
    api::{Json, take},
    app::App,
    errors::{Result, usage},
    ui,
};

/// Settings of a thing that has some of its own per type.
#[derive(Args)]
struct Settings {
    /// A setting (repeatable)
    #[arg(long, value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// A setting read from a file (- for stdin; repeatable)
    #[arg(long, value_name = "KEY=FILE")]
    set_file: Vec<String>,
    /// Read the type's main secret (webhook URL, token or key) from standard input
    #[arg(long)]
    secret_stdin: bool,
}

impl Settings {
    /// `main` is the setting that --secret-stdin fills.
    fn read(&self, kind: &str, main: Option<&str>) -> Result<BTreeMap<String, String>> {
        let mut all = BTreeMap::new();
        for s in &self.set {
            let (k, v) = s.split_once('=').filter(|(k, _)| !k.trim().is_empty()).ok_or_else(|| usage(format!("--set \"{s}\" is not KEY=value")))?;
            all.insert(k.trim().to_owned(), v.to_owned());
        }
        let mut from_stdin = usize::from(self.secret_stdin);
        for s in &self.set_file {
            let (k, file) = s.split_once('=').filter(|(k, f)| !k.trim().is_empty() && !f.is_empty()).ok_or_else(|| usage(format!("--set-file \"{s}\" is not KEY=path")))?;
            from_stdin += usize::from(file == "-");
            if from_stdin > 1 {
                return Err(usage("only one value can come from stdin"));
            }
            all.insert(k.trim().to_owned(), secret(None, Some(file.to_owned()), false, k, "set")?);
        }
        if self.secret_stdin {
            let key = main.ok_or_else(|| usage(format!("a {kind} channel has no main secret: pass --set-file KEY=- instead")))?;
            all.insert(key.to_owned(), secret(None, None, true, key, "set")?);
        }
        Ok(all)
    }
}

/* Registries */

const REGISTRIES: Things = Things { path: "/registries", key: "registries", what: "registry", list: "serve registries ls" };

/// Container registries: list, add, test, delete
///
/// List the container registries Serve logs in to, to pull private images and push built ones. Passwords are never shown.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve registries\n  serve registries add ghcr --kind ghcr --username ada --password-file token.txt\n  serve registries test ghcr")]
pub struct Registries {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<RegistriesCommand>,
}

#[derive(Subcommand)]
enum RegistriesCommand {
    /// List container registries
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Add a container registry
    ///
    /// Add a container registry. The known kinds fill in the host; generic is the default with --host. The login is checked before it is
    /// saved. The password or access token comes from --password-file, --secret-stdin, --password, or a hidden prompt.
    #[command(
        after_help = "Examples:\n  serve registries add ghcr --kind ghcr --username ada --password-file token.txt\n  echo \"$TOKEN\" | serve registries add mine --host registry.example.com --username ci --secret-stdin"
    )]
    Add {
        name: String,
        /// What it is
        #[arg(long, value_parser = ["dockerhub", "ghcr", "gitlab", "generic"], required_unless_present = "host")]
        kind: Option<String>,
        /// The registry host, like registry.example.com:5000
        #[arg(long, required_if_eq("kind", "generic"))]
        host: Option<String>,
        /// The login name
        #[arg(long)]
        username: String,
        /// The account or group images go under (optional)
        #[arg(long)]
        namespace: Option<String>,
        /// The password or access token (it stays in your shell history: prefer --password-file or --secret-stdin)
        #[arg(long)]
        password: Option<String>,
        /// Read the password or access token from this file (- for stdin)
        #[arg(long, value_name = "FILE")]
        password_file: Option<String>,
        /// Read the password or access token from standard input
        #[arg(long)]
        secret_stdin: bool,
    },
    /// Check that Serve can still log in to a registry
    Test { name: String },
    /// Delete a container registry
    ///
    /// Delete a container registry. Services that pull from it can no longer pull private images. Asks for its name unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove"])]
    Rm(Gone),
}

impl Registries {
    pub fn run(self, app: &App) -> Result {
        match self.command {
            Some(RegistriesCommand::Add { name, kind, host, username, namespace, password, password_file, secret_stdin }) => {
                is_list_only(self.out.json)?;
                let password = secret(password, password_file, secret_stdin, "password", "password")?;
                let body = json!({
                    "kind": kind.as_deref().unwrap_or("generic"), "name": name, "host": host.unwrap_or_default(), "username": username,
                    "password": password, "namespace": namespace.unwrap_or_default(),
                });
                app.api()?.post(REGISTRIES.path, &body)?;
                ui::success(&format!("Added the registry {}: the login works.", ui::bold(&name)));
                Ok(())
            }
            Some(RegistriesCommand::Test { name }) => {
                is_list_only(self.out.json)?;
                REGISTRIES.test(app, &name, "The login to {} works.")
            }
            Some(RegistriesCommand::Rm(gone)) => {
                is_list_only(self.out.json)?;
                REGISTRIES.remove(app, &gone)
            }
            Some(RegistriesCommand::Ls(out)) => list_registries(app, out.json || self.out.json),
            None => list_registries(app, self.out.json),
        }
    }
}

fn list_registries(app: &App, json: bool) -> Result {
    let all = REGISTRIES.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No container registries. Add one with `serve registries add`.");
        return Ok(());
    }
    let keys = ["name", "kind", "host", "username", "namespace", "id"];
    ui::table(&["NAME", "KIND", "HOST", "USERNAME", "NAMESPACE", "ID"], all.iter().map(|r| keys.map(|k| r.s(k).to_owned()).to_vec()).collect());
    Ok(())
}

/* S3 */

const STORAGES: Things = Things { path: "/s3-destinations", key: "destinations", what: "S3 destination", list: "serve s3 ls" };

/// S3 storage for backups: list, add, test, delete
///
/// List the S3-compatible storage that backups go to. Keys are never shown.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve s3\n  serve s3 add backups --endpoint https://s3.eu-central-1.amazonaws.com --bucket my-backups --access-key-id AKIA... --secret-stdin\n  serve s3 test backups"
)]
pub struct S3 {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<S3Command>,
}

#[derive(Subcommand)]
enum S3Command {
    /// List S3 storage for backups
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Add S3 storage
    ///
    /// Add S3-compatible storage for backups. The secret access key comes from --secret-access-key-file, --secret-stdin,
    /// --secret-access-key, or a hidden prompt.
    #[command(
        after_help = "Examples:\n  serve s3 add backups --endpoint https://s3.eu-central-1.amazonaws.com --region eu-central-1 \\\n    --bucket my-backups --access-key-id AKIA... --secret-access-key-file key.txt"
    )]
    Add {
        name: String,
        /// The S3 address, like https://s3.eu-central-1.amazonaws.com
        #[arg(long, value_name = "URL")]
        endpoint: String,
        /// The region (auto by default)
        #[arg(long)]
        region: Option<String>,
        /// The bucket
        #[arg(long)]
        bucket: String,
        /// A folder in the bucket for the backups (optional)
        #[arg(long)]
        prefix: Option<String>,
        /// The access key id
        #[arg(long, value_name = "ID")]
        access_key_id: String,
        /// The secret access key (it stays in your shell history: prefer --secret-access-key-file or --secret-stdin)
        #[arg(long, value_name = "KEY")]
        secret_access_key: Option<String>,
        /// Read the secret access key from this file (- for stdin)
        #[arg(long, value_name = "FILE")]
        secret_access_key_file: Option<String>,
        /// Read the secret access key from standard input
        #[arg(long)]
        secret_stdin: bool,
    },
    /// Check that Serve can write to an S3 storage
    Test { name: String },
    /// Delete S3 storage
    ///
    /// Delete S3 storage from Serve. The bucket and the backups in it stay. Asks for its name unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove"])]
    Rm(Gone),
}

impl S3 {
    pub fn run(self, app: &App) -> Result {
        match self.command {
            Some(S3Command::Add { name, endpoint, region, bucket, prefix, access_key_id, secret_access_key, secret_access_key_file, secret_stdin }) => {
                is_list_only(self.out.json)?;
                let key = secret(secret_access_key, secret_access_key_file, secret_stdin, "secret access key", "secret-access-key")?;
                let mut body = json!({ "name": name, "endpoint": endpoint, "bucket": bucket, "accessKeyId": access_key_id, "secretAccessKey": key });
                for (key, value) in [("region", region), ("pathPrefix", prefix)] {
                    if let Some(v) = value.filter(|v| !v.is_empty()) {
                        body[key] = v.into();
                    }
                }
                app.api()?.post(STORAGES.path, &body)?;
                ui::success(&format!("Added the S3 storage {}.", ui::bold(&name)));
                ui::line(&ui::dim(&format!("Check it with: serve s3 test {name}")));
                Ok(())
            }
            Some(S3Command::Test { name }) => {
                is_list_only(self.out.json)?;
                STORAGES.test(app, &name, "Serve can use the bucket of {}.")
            }
            Some(S3Command::Rm(gone)) => {
                is_list_only(self.out.json)?;
                STORAGES.remove(app, &gone)
            }
            Some(S3Command::Ls(out)) => list_storages(app, out.json || self.out.json),
            None => list_storages(app, self.out.json),
        }
    }
}

fn list_storages(app: &App, json: bool) -> Result {
    let all = STORAGES.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No S3 storage. Add one with `serve s3 add`.");
        return Ok(());
    }
    let keys = ["name", "endpoint", "bucket", "region", "pathPrefix", "id"];
    ui::table(&["NAME", "ENDPOINT", "BUCKET", "REGION", "PREFIX", "ID"], all.iter().map(|d| keys.map(|k| d.s(k).to_owned()).to_vec()).collect());
    Ok(())
}

/* Notifications */

const CHANNELS: Things = Things { path: "/notification-channels", key: "channels", what: "notification channel", list: "serve notifications ls" };

/// The events of the server, and whether a new channel gets them without being asked: warnings and failures, as in the dashboard.
static EVENTS: LazyLock<Vec<(String, bool)>> = LazyLock::new(|| {
    let catalog: Value = serde_json::from_str(include_str!("../../../server/src/notify/catalog.json")).expect("the catalog is valid JSON");
    catalog.list("events").iter().map(|e| (e.s("id").to_owned(), !matches!(e.s("severity"), "info" | "success"))).collect()
});

/// Notification channels: list, add, test, on, off, delete
///
/// List the channels Serve sends notifications to (Slack, Discord, Telegram, email, webhooks and more). Their webhook addresses and tokens are
/// never shown.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve notifications\n  serve notifications add ops --type slack --secret-stdin < webhook.txt\n  serve notifications test ops\n  serve notifications off ops"
)]
pub struct Notifications {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<NotificationsCommand>,
}

#[derive(Subcommand)]
enum NotificationsCommand {
    /// List notification channels
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Add a notification channel
    ///
    /// Add a notification channel. Its settings are --set KEY=value; secrets are better read with --set-file KEY=path (- for stdin), or --secret-stdin for the type's main secret (the webhook URL, bot token or API key). The fields are the ones of the dashboard form, for example:
    ///
    ///   slack, discord, teams, googlechat   webhookUrl
    ///   telegram                            botToken, chatId, threadId
    ///   ntfy                                topic, server, token
    ///   email                               to
    ///   webhook                             url, method, headers, secret
    ///
    /// --events picks the events (comma-separated, or all); by default the channel gets the warnings and failures, like in the dashboard.
    #[command(
        verbatim_doc_comment,
        after_help = "Examples:\n  serve notifications add ops --type slack --secret-stdin < webhook.txt\n  serve notifications add pager --type telegram --set chatId=-1001234567890 --set-file botToken=token.txt --events all\n  serve notifications add team --type email --set to=ops@example.com --events deploy.failed,backup.failed"
    )]
    Add {
        name: String,
        /// The channel type
        #[arg(long = "type", short = 't', value_name = "TYPE", value_parser = PossibleValuesParser::new(CHANNEL_KINDS.map(|(k, _)| k)))]
        kind: String,
        #[command(flatten)]
        settings: Settings,
        /// Comma-separated events, or all (default: warnings and failures)
        #[arg(long)]
        events: Option<String>,
    },
    /// Send a test notification to a channel
    Test { name: String },
    /// Turn on a notification channel
    On { name: String },
    /// Turn off a notification channel. Its settings stay
    Off { name: String },
    /// Delete a notification channel
    ///
    /// Delete a notification channel. Asks for its name unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove"])]
    Rm(Gone),
}

/// The types of a channel, each with the setting that --secret-stdin fills.
const CHANNEL_KINDS: [(&str, Option<&str>); 17] = [
    ("slack", Some("webhookUrl")),
    ("discord", Some("webhookUrl")),
    ("teams", Some("webhookUrl")),
    ("googlechat", Some("webhookUrl")),
    ("mattermost", Some("webhookUrl")),
    ("rocketchat", Some("webhookUrl")),
    ("telegram", Some("botToken")),
    ("matrix", Some("accessToken")),
    ("ntfy", Some("token")),
    ("gotify", Some("token")),
    ("pushover", Some("token")),
    ("pushbullet", Some("accessToken")),
    ("pagerduty", Some("routingKey")),
    ("opsgenie", Some("apiKey")),
    ("email", None),
    ("twilio", Some("authToken")),
    ("webhook", Some("secret")),
];

fn main_secret(kinds: &[(&str, Option<&'static str>)], kind: &str) -> Option<&'static str> {
    kinds.iter().find(|(k, _)| *k == kind).and_then(|(_, main)| *main)
}

fn events(asked: Option<&str>) -> Result<Vec<String>> {
    let of = |all: bool| EVENTS.iter().filter(|(_, usual)| all || *usual).map(|(e, _)| e.clone()).collect::<Vec<_>>();
    let list = match asked {
        None | Some("") => return Ok(of(false)),
        Some("all") => return Ok(of(true)),
        Some(text) => parts(text),
    };
    if let Some(e) = list.iter().find(|e| EVENTS.iter().all(|(k, _)| k != *e)) {
        return Err(usage(format!("\"{e}\" is not an event. Known: {} (or all)", of(true).join(", "))));
    }
    if list.is_empty() { Err(usage("--events needs at least one event")) } else { Ok(list) }
}

impl Notifications {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list_channels(app, self.out.json),
            Some(NotificationsCommand::Ls(out)) => return list_channels(app, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json)?;
        let switch = |name: &str, on: bool| {
            let c = CHANNELS.find(app, name)?;
            app.api()?.patch(&CHANNELS.at(&c), &json!({ "enabled": on }))?;
            ui::success(&format!("{} is {}.", ui::bold(c.s("name")), if on { "on" } else { "off" }));
            Ok(())
        };
        match command {
            NotificationsCommand::Ls(_) => Ok(()),
            NotificationsCommand::Test { name } => CHANNELS.test(app, &name, "Sent a test notification to {}."),
            NotificationsCommand::On { name } => switch(&name, true),
            NotificationsCommand::Off { name } => switch(&name, false),
            NotificationsCommand::Rm(gone) => CHANNELS.remove(app, &gone),
            NotificationsCommand::Add { name, kind, settings, events: asked } => {
                let events = events(asked.as_deref())?;
                let config = settings.read(&kind, main_secret(&CHANNEL_KINDS, &kind))?;
                let body = json!({
                    "name": name, "kind": kind, "config": config, "events": events, "scope": null, "quietHours": null, "throttleMinutes": 0, "template": null,
                });
                app.api()?.post(CHANNELS.path, &body)?;
                ui::success(&format!("Added the {kind} channel {} ({} event(s)).", ui::bold(&name), events.len()));
                ui::line(&ui::dim(&format!("Send a test with: serve notifications test {name}")));
                Ok(())
            }
        }
    }
}

fn list_channels(app: &App, json: bool) -> Result {
    let all = CHANNELS.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No notification channels. Add one with `serve notifications add`.");
        return Ok(());
    }
    let rows = all.iter().map(|c| {
        let last = match c.text("lastDeliveryAt") {
            None => ui::out_dim("never"),
            Some(at) => format!("{} {}{}", ui::ago(at), c.s("lastDeliveryStatus"), c.text("lastDeliveryError").map(|e| format!(": {e}")).unwrap_or_default()),
        };
        let state = if c.yes("enabled") { ui::status("on") } else { ui::out_dim("off") };
        vec![c.s("name").into(), c.s("kind").into(), state, c.list("events").len().to_string(), last, c.s("id").into()]
    });
    ui::table(&["NAME", "TYPE", "STATE", "EVENTS", "LAST SENT", "ID"], rows.collect());
    Ok(())
}

/* Secret managers */

const MANAGERS: Things = Things { path: "/secret-providers", key: "providers", what: "secret manager", list: "serve secret-managers ls" };

const MANAGER_KINDS: [(&str, Option<&str>); 5] = [
    ("vault", Some("token")),
    ("infisical", Some("clientSecret")),
    ("doppler", Some("token")),
    ("aws-secrets", Some("secretAccessKey")),
    ("aws-parameters", Some("secretAccessKey")),
];

/// These are kept encrypted. The others are plain settings.
const CREDENTIALS: [&str; 6] = ["token", "clientId", "clientSecret", "accessKeyId", "secretAccessKey", "sessionToken"];

/// Secret managers: list, connect, delete
///
/// List the secret managers variables can read from, as ${{secrets.<name>.<path>}}. Their tokens and keys are never shown.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve secret-managers\n  serve secret-managers add prod-vault --type vault --set url=https://vault.example.com --secret-stdin < token.txt")]
pub struct SecretManagers {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<SecretManagersCommand>,
}

#[derive(Subcommand)]
enum SecretManagersCommand {
    /// List connected secret managers
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Connect a secret manager
    ///
    /// Connect a secret manager. The name (lowercase letters, digits and dashes) is the one variables use: ${{secrets.<name>.<path>}}. Settings are --set KEY=value; secrets are better read with --set-file KEY=path (- for stdin), or --secret-stdin for the main secret:
    ///
    ///   vault                           url, token, mount, namespace
    ///   infisical                       url, clientId, clientSecret, projectId, environment
    ///   doppler                         token, project, config
    ///   aws-secrets, aws-parameters     region, accessKeyId, secretAccessKey, sessionToken
    ///
    /// --projects limits it to some projects (names or ids); by default every project may use it.
    #[command(
        verbatim_doc_comment,
        after_help = "Examples:\n  serve secret-managers add prod-vault --type vault --set url=https://vault.example.com --secret-stdin < token.txt\n  serve secret-managers add aws --type aws-secrets --set region=us-east-1 --set accessKeyId=AKIA... --set-file secretAccessKey=key.txt --projects shop"
    )]
    Add {
        name: String,
        /// What it is
        #[arg(long = "type", short = 't', value_name = "TYPE", value_parser = PossibleValuesParser::new(MANAGER_KINDS.map(|(k, _)| k)))]
        kind: String,
        #[command(flatten)]
        settings: Settings,
        /// Only these projects may use it (comma-separated names or ids)
        #[arg(long, value_delimiter = ',', value_name = "NAMES")]
        projects: Vec<String>,
    },
    /// Delete a secret manager
    ///
    /// Delete a secret manager. Variables that read from it fail on the next deploy. Asks for its name unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove"])]
    Rm(Gone),
}

impl SecretManagers {
    pub fn run(self, app: &App) -> Result {
        match self.command {
            None => list_managers(app, self.out.json),
            Some(SecretManagersCommand::Ls(out)) => list_managers(app, out.json || self.out.json),
            Some(SecretManagersCommand::Rm(gone)) => {
                is_list_only(self.out.json)?;
                MANAGERS.remove(app, &gone)
            }
            Some(SecretManagersCommand::Add { name, kind, settings, projects }) => {
                is_list_only(self.out.json)?;
                let (mut config, mut credentials) = (Map::new(), Map::new());
                for (k, v) in settings.read(&kind, main_secret(&MANAGER_KINDS, &kind))? {
                    if CREDENTIALS.contains(&k.as_str()) {
                        credentials.insert(k, v.into());
                    } else if k == "kvVersion" {
                        let n: u8 = v.parse().ok().filter(|n| matches!(n, 1 | 2)).ok_or_else(|| usage("kvVersion is 1 or 2"))?;
                        config.insert(k, n.into());
                    } else {
                        config.insert(k, v.into());
                    }
                }
                let access = json!({ "projectIds": project_ids(app, &projects)?, "environmentIds": [] });
                app.api()?.post(MANAGERS.path, &json!({ "name": name, "kind": kind, "config": config, "credentials": credentials, "access": access }))?;
                let name = name.to_lowercase();
                ui::success(&format!("Connected the secret manager {}.", ui::bold(&name)));
                ui::line(&ui::dim(&format!("Use it in a variable as ${{{{secrets.{name}.<path>}}}}")));
                Ok(())
            }
        }
    }
}

fn list_managers(app: &App, json: bool) -> Result {
    let all = MANAGERS.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No secret managers. Connect one with `serve secret-managers add`.");
        return Ok(());
    }
    let projects = names_of(app, "/projects", "projects");
    let rows = all.iter().map(|m| {
        let whom = m["access"].texts("projectIds");
        let access = if whom.is_empty() { ui::out_dim("every project") } else { whom.iter().map(|id| projects.get(id).unwrap_or(id).as_str()).collect::<Vec<_>>().join(", ") };
        let place = m["config"].text("region").or_else(|| m["config"].text("url")).unwrap_or_default();
        vec![m.s("name").into(), m.s("kind").into(), place.into(), access, m.s("id").into()]
    });
    ui::table(&["NAME", "TYPE", "WHERE", "USED BY", "ID"], rows.collect());
    Ok(())
}

/* Git */

const CONNECTIONS: Things = Things { path: "/git/credentials", key: "credentials", what: "Git connection", list: "serve git ls" };

/// Git connections, their repositories and branches
///
/// See the Git connections (tokens, apps and deploy keys), the repositories they reach and a repository's branches. Connections are added in the
/// dashboard.
#[derive(Subcommand)]
pub enum Git {
    /// List Git connections
    #[command(visible_alias = "list", after_help = "Examples:\n  serve git ls\n  serve git ls --json")]
    Ls(Output),
    /// List the repositories a Git connection reaches
    ///
    /// List the repositories a Git connection (name or id from serve git ls) reaches. Deploy keys reach one repository and cannot list any.
    #[command(visible_alias = "repositories", after_help = "Examples:\n  serve git repos \"GitHub · ada\"\n  serve git repos 436gr2afpwi8fics --json")]
    Repos {
        connection: String,
        #[command(flatten)]
        out: Output,
    },
    /// List the branches of a repository
    ///
    /// List the branches of a repository, by its URL (https or ssh). A private repository needs --connection, the Git connection that reaches
    /// it.
    #[command(after_help = "Examples:\n  serve git branches https://github.com/ada/shop\n  serve git branches git@github.com:ada/private.git --connection \"GitHub · ada\"")]
    Branches {
        repository: String,
        /// The Git connection (name or id) for a private repository
        #[arg(long, value_name = "NAME")]
        connection: Option<String>,
        #[command(flatten)]
        out: Output,
    },
}

impl Git {
    pub fn run(self, app: &App) -> Result {
        match self {
            Self::Ls(out) => list_connections(app, out.json),
            Self::Repos { connection, out } => list_repositories(app, &connection, out.json),
            Self::Branches { repository, connection, out } => {
                let mut query = vec![("repository", repository)];
                if let Some(c) = connection.filter(|c| !c.is_empty()) {
                    query.push(("credentialId", CONNECTIONS.find(app, &c)?.s("id").to_owned()));
                }
                let all = take(app.api()?.get_with("/git/branches", &query)?, "branches")?;
                if out.json {
                    return ui::json(&all.into());
                }
                if all.is_empty() {
                    ui::info("The repository has no branches.");
                }
                all.iter().filter_map(Value::as_str).for_each(|b| ui::out(&crate::text::clean_line(b, false)));
                Ok(())
            }
        }
    }
}

fn list_connections(app: &App, json: bool) -> Result {
    let all = CONNECTIONS.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No Git connections. Connect one in the dashboard under Integrations.");
        return Ok(());
    }
    let keys = ["name", "provider", "info", "baseUrl", "id"];
    ui::table(&["NAME", "PROVIDER", "ACCOUNT", "SERVER", "ID"], all.iter().map(|g| keys.map(|k| g.s(k).to_owned()).to_vec()).collect());
    Ok(())
}

fn list_repositories(app: &App, name: &str, json: bool) -> Result {
    let c = CONNECTIONS.find(app, name)?;
    let all = app.api()?.list(&format!("{}/repositories", CONNECTIONS.at(&c)), "repositories")?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        let why = if c.s("provider") == "ssh" { "is a deploy key: it cannot list repositories" } else { "reaches no repositories" };
        ui::info(&format!("{} {why}.", c.s("name")));
        return Ok(());
    }
    let rows = all.iter().map(|r| {
        let who = if r.yes("private") { "private" } else { "public" };
        vec![r.s("fullName").into(), r.s("defaultBranch").into(), who.into(), r.text("updatedAt").map(ui::ago).unwrap_or_default(), r.s("cloneUrl").into()]
    });
    ui::table(&["REPOSITORY", "BRANCH", "VISIBILITY", "UPDATED", "URL"], rows.collect());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_events_of_the_server() {
        assert!(events(None).unwrap().contains(&"deploy.failed".to_owned()));
        assert_eq!(events(Some("all")).unwrap().len(), EVENTS.len());
        assert!(!events(None).unwrap().contains(&"deploy.success".to_owned()));
        assert!(events(Some("deploy.failed,nope")).is_err() && events(Some(",")).is_err());
    }

    #[test]
    fn knows_the_channels_of_the_server() {
        let catalog: Value = serde_json::from_str(include_str!("../../../server/src/notify/catalog.json")).unwrap();
        for p in catalog.list("providers") {
            let main = CHANNEL_KINDS.iter().find(|(k, _)| *k == p.s("id")).unwrap_or_else(|| panic!("{} is missing", p.s("id"))).1;
            assert!(main.is_none_or(|m| p.list("fields").iter().any(|f| f.s("key") == m)), "{}", p.s("id"));
        }
    }

    #[test]
    fn reads_settings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t");
        std::fs::write(&file, "secret\n").unwrap();
        let read =
            |set: &[&str], files: &[String]| Settings { set: set.iter().map(|s| s.to_string()).collect(), set_file: files.to_vec(), secret_stdin: false }.read("slack", None);
        let all = read(&["a=1=2"], &[format!("token={}", file.display())]).unwrap();
        assert_eq!((all["a"].as_str(), all["token"].as_str()), ("1=2", "secret"));
        assert!(read(&["a"], &[]).is_err() && read(&[], &["a=".into()]).is_err());
    }
}
