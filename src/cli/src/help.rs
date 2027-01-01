//! The help of `serve` itself, where the commands stand in groups, and the tip after a mistyped one.

use clap::{Command, CommandFactory};

use crate::Cli;

const GROUPS: [(&str, &[&str]); 6] = [
    ("Getting started", &["login", "logout", "whoami", "context", "link", "init", "unlink"]),
    ("Deploying", &["deploy", "deployments", "redeploy", "rollback", "cancel", "force-start", "approve", "reject"]),
    (
        "Managing a service",
        &[
            "status",
            "open",
            "logs",
            "start",
            "stop",
            "restart",
            "builder",
            "env",
            "domains",
            "db",
            "maintenance",
            "compose",
            "containers",
            "vars",
            "tasks",
            "previews",
            "tags",
            "uptime",
            "webhook",
            "requests",
            "compose-backups",
            "incidents",
            "exec",
            "ls",
            "upload",
            "download",
            "config",
        ],
    ),
    ("Browsing", &["projects", "services", "servers", "environments", "templates"]),
    (
        "Administration",
        &[
            "ssh-keys",
            "certificates",
            "instance",
            "org",
            "members",
            "invite",
            "invitations",
            "roles",
            "tokens",
            "activity",
            "registries",
            "s3",
            "notifications",
            "secret-managers",
            "git",
            "cloudflare",
            "ssh",
            "tailscale",
            "networks",
            "log-drains",
        ],
    ),
    ("More", &["completion", "version", "upgrade", "help"]),
];

pub fn command() -> Command {
    let mut all = Cli::command();
    all.build();
    let mut text = String::new();
    for (title, names) in GROUPS {
        text += &format!("\n{title}:\n");
        for name in names {
            let about = all.find_subcommand(name).and_then(Command::get_about).map(ToString::to_string).unwrap_or_default();
            text += &format!("  {name:<16}{about}\n");
        }
    }
    told(Cli::command()).help_template(format!("{{about-with-newline}}\n{{usage-heading}} {{usage}}\n{text}\n{{options}}"))
}

/// The commands with a text for each argument that has none of its own.
fn told(command: Command) -> Command {
    command
        .mut_args(|a| {
            let name = a.get_value_names().and_then(|n| n.first()).map_or_else(|| a.get_id().to_string().to_uppercase(), ToString::to_string);
            match about(&name, a.is_required_set()).filter(|_| a.is_positional() && a.get_help().is_none()) {
                Some(text) => a.help(text),
                None => a,
            }
        })
        .mut_subcommands(told)
}

/// What an argument of this name is.
fn about(name: &str, is_required: bool) -> Option<&'static str> {
    Some(match name {
        "SERVICE" => "The service (name or id; default: the linked one)",
        "DATABASE" => "The database (name or id; default: the linked one)",
        "SERVER" => "The server (name or id)",
        "PROJECT" if is_required => "The project (name or id)",
        "PROJECT" => "The project (name or id; default: the linked one)",
        "STACK" => "The stack's name",
        "DEPLOYMENT" => "The deployment's id",
        "BACKUP" => "The backup's id, or latest",
        "BRANCH" | "TASK" | "TAG" | "REPLICA" | "CONTAINER" | "CERTIFICATE" | "INCIDENT" | "NETWORK" | "DRAIN" | "CONNECTION" | "ACCOUNT" => "Its name or id",
        "MEMBER" => "Their email, name or id",
        "INVITATION" => "Its email or id",
        "TOKEN" => "Its name, id or the start of the token",
        "ROLE" => "The role (name or id)",
        "SERVER_OR_TUNNEL" => "The server, or the tunnel's id",
        "PR_NUMBER" => "The pull request's number",
        "PR_NUMBER_OR_PREVIEW" => "The pull request's number, or the preview's name or id",
        "NAME" => "The name",
        "NAMES" => "The new name, and before it the service",
        "NEW_NAME" => "The new name",
        "FROM" => "The environment to copy",
        "KEY" => "The variable's name",
        "KEY=VALUE" => "A variable and its value",
        "FILE" => "The file",
        "FILE_OR_URL" => "A file here, an address, or s3://<storage>/<key>",
        "URL" => "The dashboard's address",
        "HOST" | "DOMAIN" => "The domain, like shop.example.com",
        "HOSTNAME" => "The domain, like db.example.com",
        "PATH_OR_URL" => "A path of the main domain like /health, or a full address",
        "EMAIL" => "Their email address",
        "TITLE" => "The title",
        "MESSAGE" => "The message (@file or - reads it)",
        "SEARCH" => "A word to look for",
        "ID" => "The id",
        "RECORD_ID" => "The record's id",
        "SQL" => "The SQL (- reads standard input)",
        "ENGINE" => "The engine",
        "USER" => "The user's name in the database",
        "STATE" => "On or off",
        "KIND" => "The proxy to switch to",
        "ZONE" => "The domain in Cloudflare (or the zone's id)",
        "TYPE" => "The record's type",
        "CONTENT" => "What the record says",
        "REPOSITORY" => "The repository's address",
        "SHELL" => "Your shell",
        "LOCAL" => "Where to save it (default: this folder)",
        "SERVER:PATH | :PATH" => "On a server, or in the service's container",
        _ => return None,
    })
}

/// Some commands also take a name (serve db backups [database]), so a mistyped command is taken for one. When that fails, this is
/// the command it may have been.
pub fn suggestion(words: impl Iterator<Item = String>) -> Option<String> {
    let all = Cli::command();
    let (mut at, mut path) = (&all, "serve".to_owned());
    for word in words.filter(|w| !w.starts_with('-')) {
        if let Some(next) = at.find_subcommand(&word) {
            at = next;
            path += &format!(" {}", next.get_name());
            continue;
        }
        let near = at.get_subcommands().map(|c| (strsim::levenshtein(c.get_name(), &word), c.get_name())).min()?;
        return (near.0 <= 2 && word.len() > 2 && at.get_name() != "serve").then(|| format!("{path} {}", near.1));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_is_in_one_group() {
        let mut all = Cli::command();
        Cli::command().debug_assert();
        all.build();
        let listed: Vec<&str> = GROUPS.iter().flat_map(|(_, names)| names.iter().copied()).collect();
        for c in all.get_subcommands() {
            assert_eq!(listed.iter().filter(|n| **n == c.get_name()).count(), 1, "{}", c.get_name());
            assert!(c.get_about().is_some(), "{} says nothing about itself", c.get_name());
        }
        assert_eq!(listed.len(), all.get_subcommands().count());
    }

    #[test]
    fn each_command_says_what_it_does() {
        fn walk(c: &Command, path: &str) {
            for c in c.get_subcommands() {
                let path = format!("{path} {}", c.get_name());
                assert!(c.get_about().is_some(), "{path} says nothing about itself");
                for a in c.get_arguments() {
                    assert!(a.get_help().is_some(), "{path} says nothing about {}", a.get_id());
                }
                walk(c, &path);
            }
        }
        walk(&told(Cli::command()), "serve");
    }

    #[test]
    fn suggests_a_command() {
        let tip = |line: &str| suggestion(line.split(' ').map(str::to_owned));
        assert_eq!(tip("db backups crete").as_deref(), Some("serve db backups create"));
        assert_eq!(tip("db backups postgres"), None);
        assert_eq!(tip("db backups create x"), None);
    }
}
