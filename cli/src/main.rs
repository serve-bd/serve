//! `serve`: deploys folders to a Serve dashboard and manages its services.

mod api;
mod app;
mod commands;
mod complete;
mod config;
mod dotenv;
mod errors;
mod git;
mod help;
mod pack;
mod release;
mod text;
mod ui;

use std::process::ExitCode;

use clap::{ArgAction, FromArgMatches, Parser, Subcommand, error::ErrorKind};

use crate::{
    app::{App, Flags},
    commands::{
        certificates, cloudflare, compose, config_file, console, db, deploy, domains, files, instance, integrations, link, log_drains, login, monitor, networks, previews,
        projects, servers, service, services, ssh_keys, stack, tags, tasks, team, templates, variables,
    },
    errors::Result,
};

/// Like v1.3.0 in a release.
pub const VERSION: &str = match option_env!("SERVE_CLI_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => "dev",
};

/// As the releases name it.
pub fn os() -> &'static str {
    if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS }
}
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// Deploy and manage apps on your Serve dashboard
///
/// serve deploys a folder to your Serve dashboard and manages its services.
///
///   serve login https://serve.example.com   log in (opens the browser)
///   serve deploy                            upload this folder, build it and stream the log
///   serve status                            the service, its URL and current deployment
///
/// Commands that work on a service use the one this folder is linked to (serve link), or --service. In CI, set SERVE_URL and SERVE_TOKEN instead of logging in.
#[derive(Parser)]
#[command(name = "serve", bin_name = "serve", version = VERSION, disable_version_flag = true, subcommand_required = true, arg_required_else_help = true, verbatim_doc_comment)]
struct Cli {
    #[command(flatten)]
    flags: Flags,
    /// Print the version
    #[arg(long, short = 'v', short_alias = 'V', action = ArgAction::Version)]
    version: (),
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Login(login::Login),
    Logout(login::Logout),
    Whoami(login::Whoami),
    #[command(subcommand, visible_aliases = ["contexts", "ctx"])]
    Context(login::Contexts),
    Link(link::LinkFolder),
    Init(link::Init),
    Unlink(link::Unlink),

    Deploy(deploy::Deploy),
    #[command(visible_alias = "deploys")]
    Deployments(deploy::Deployments),
    Redeploy(deploy::Redeploy),
    Rollback(deploy::Rollback),
    /// Cancel a deployment (by default the newest one still running)
    Cancel {
        #[arg(value_name = "DEPLOYMENT")]
        id: Option<String>,
    },
    /// Start a queued deployment now, past the build server's limit
    ForceStart {
        #[arg(value_name = "DEPLOYMENT")]
        id: Option<String>,
    },
    Approve(deploy::Approve),
    Reject(deploy::Reject),

    Status(service::Status),
    Open(service::Open),
    Logs(service::Logs),
    /// Start the service
    Start,
    /// Stop the service
    Stop,
    /// Restart the service's containers
    Restart,
    Builder(link::Builder),
    #[command(visible_alias = "variables")]
    Env(variables::Env),
    #[command(visible_alias = "domain")]
    Domains(domains::Domains),
    #[command(subcommand, visible_alias = "database")]
    Db(db::Db),
    Maintenance(stack::Maintenance),
    Compose(compose::Compose),
    #[command(visible_aliases = ["container", "ps"])]
    Containers(stack::Containers),
    #[command(visible_alias = "shared")]
    Vars(variables::Vars),
    #[command(visible_aliases = ["task", "cron"])]
    Tasks(tasks::Tasks),
    #[command(visible_alias = "preview")]
    Previews(previews::Previews),
    #[command(visible_alias = "tag")]
    Tags(tags::Tags),
    #[command(subcommand, visible_alias = "monitor")]
    Uptime(monitor::Uptime),
    #[command(subcommand)]
    Webhook(previews::Webhook),
    Requests(monitor::Requests),
    #[command(visible_alias = "compose-backup")]
    ComposeBackups(stack::ComposeBackups),
    #[command(visible_alias = "incident")]
    Incidents(monitor::Incidents),
    Exec(console::Exec),
    Ls(files::Ls),
    Upload(files::Upload),
    Download(files::Download),
    #[command(subcommand)]
    Config(config_file::ConfigFile),

    #[command(visible_alias = "project")]
    Projects(projects::Projects),
    #[command(visible_aliases = ["service", "svc"])]
    Services(services::Services),
    #[command(visible_alias = "server")]
    Servers(servers::Servers),
    #[command(visible_aliases = ["environment", "envs"])]
    Environments(projects::Environments),
    #[command(visible_alias = "template")]
    Templates(templates::Templates),

    #[command(visible_alias = "ssh-key")]
    SshKeys(ssh_keys::SshKeys),
    #[command(visible_aliases = ["certificate", "certs", "cert"])]
    Certificates(certificates::Certificates),
    #[command(subcommand)]
    Instance(instance::Instance),
    #[command(visible_alias = "organization")]
    Org(team::Org),
    #[command(visible_alias = "member")]
    Members(team::Members),
    Invite(team::Invite),
    #[command(visible_aliases = ["invitation", "invites"])]
    Invitations(team::Invitations),
    #[command(visible_alias = "role")]
    Roles(team::Roles),
    #[command(visible_alias = "token")]
    Tokens(team::Tokens),
    Activity(team::Activity),
    #[command(visible_alias = "registry")]
    Registries(integrations::Registries),
    #[command(visible_alias = "storage")]
    S3(integrations::S3),
    #[command(visible_aliases = ["notification", "channels"])]
    Notifications(integrations::Notifications),
    #[command(visible_aliases = ["secret-manager", "secret-providers"])]
    SecretManagers(integrations::SecretManagers),
    #[command(subcommand)]
    Git(integrations::Git),
    #[command(visible_alias = "cf")]
    Cloudflare(cloudflare::Cloudflare),
    Ssh(console::Ssh),
    #[command(visible_alias = "ts")]
    Tailscale(networks::Tailscale),
    #[command(visible_alias = "network")]
    Networks(networks::Networks),
    #[command(visible_aliases = ["log-drain", "drains"])]
    LogDrains(log_drains::LogDrains),

    Completion(complete::Completion),
    Version(release::ShowVersion),
    Upgrade(release::Upgrade),
}

impl Command {
    /// The everyday commands say when a newer serve is out.
    fn hints(&self) -> bool {
        matches!(self, Self::Env(c) if c.hints())
            || matches!(self, Self::Deploy(_) | Self::Redeploy(_) | Self::Rollback(_) | Self::Init(_) | Self::Link(_) | Self::Status(_) | Self::Login(_) | Self::Logs(_))
    }

    fn run(self, app: &App) -> Result {
        match self {
            Self::Login(c) => c.run(app),
            Self::Logout(c) => c.run(app),
            Self::Whoami(c) => c.run(app),
            Self::Context(c) => c.run(app),
            Self::Link(c) => c.run(app),
            Self::Init(c) => c.run(app),
            Self::Unlink(c) => c.run(),
            Self::Deploy(c) => c.run(app),
            Self::Deployments(c) => c.run(app),
            Self::Redeploy(c) => c.run(app),
            Self::Rollback(c) => c.run(app),
            Self::Cancel { id } => deploy::act(app, id, "cancel", &["waiting", "queued", "building", "deploying"], "Cancelled"),
            Self::ForceStart { id } => deploy::act(app, id, "force-start", &["queued"], "Started"),
            Self::Approve(c) => c.run(app),
            Self::Reject(c) => c.run(app),
            Self::Status(c) => c.run(app),
            Self::Open(c) => c.run(app),
            Self::Logs(c) => c.run(app),
            Self::Start => service::control(app, "start"),
            Self::Stop => service::control(app, "stop"),
            Self::Restart => service::control(app, "restart"),
            Self::Builder(c) => c.run(app),
            Self::Env(c) => c.run(app),
            Self::Domains(c) => c.run(app),
            Self::Db(c) => c.run(app),
            Self::Maintenance(c) => c.run(app),
            Self::Compose(c) => c.run(app),
            Self::Containers(c) => c.run(app),
            Self::Vars(c) => c.run(app),
            Self::Tasks(c) => c.run(app),
            Self::Previews(c) => c.run(app),
            Self::Tags(c) => c.run(app),
            Self::Uptime(c) => c.run(app),
            Self::Webhook(c) => c.run(app),
            Self::Requests(c) => c.run(app),
            Self::ComposeBackups(c) => c.run(app),
            Self::Incidents(c) => c.run(app),
            Self::Projects(c) => c.run(app),
            Self::Services(c) => c.run(app),
            Self::Environments(c) => c.run(app),
            Self::Templates(c) => c.run(app),
            Self::Servers(c) => c.run(app),
            Self::SshKeys(c) => c.run(app),
            Self::Certificates(c) => c.run(app),
            Self::Instance(c) => c.run(app),
            Self::Registries(c) => c.run(app),
            Self::S3(c) => c.run(app),
            Self::Notifications(c) => c.run(app),
            Self::SecretManagers(c) => c.run(app),
            Self::Git(c) => c.run(app),
            Self::Cloudflare(c) => c.run(app),
            Self::Tailscale(c) => c.run(app),
            Self::Networks(c) => c.run(app),
            Self::LogDrains(c) => c.run(app),
            Self::Exec(c) => c.run(app),
            Self::Ls(c) => c.run(app),
            Self::Upload(c) => c.run(app),
            Self::Download(c) => c.run(app),
            Self::Config(c) => c.run(app),
            Self::Org(c) => c.run(app),
            Self::Members(c) => c.run(app),
            Self::Invite(c) => c.run(app),
            Self::Invitations(c) => c.run(app),
            Self::Roles(c) => c.run(app),
            Self::Tokens(c) => c.run(app),
            Self::Activity(c) => c.run(app),
            Self::Ssh(c) => c.run(app),
            Self::Completion(c) => c.run(),
            Self::Version(c) => c.run(),
            Self::Upgrade(c) => c.run(),
        }
    }
}

fn main() -> ExitCode {
    complete::answer(help::command);
    let cli = match help::command().try_get_matches().and_then(|m| Cli::from_arg_matches(&m)) {
        Ok(cli) => cli,
        // A group without one of its commands, like `serve db`: its help is the answer.
        Err(e) if e.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            ui::out_raw(&e.render().to_string());
            return ExitCode::SUCCESS;
        }
        Err(e) => e.exit(),
    };
    if cli.flags.no_color {
        ui::disable_color();
    }
    let hint = release::Hint::new(cli.command.hints());
    let code = match cli.command.run(&App::new(cli.flags)) {
        Ok(()) => 0,
        Err(e) => {
            let code = errors::show(&e);
            if let Some(tip) = help::suggestion(std::env::args().skip(1)) {
                ui::line(&format!("Did you mean `{tip}`?"));
            }
            code
        }
    };
    if let Some(h) = hint {
        h.say();
    }
    ExitCode::from(code)
}
