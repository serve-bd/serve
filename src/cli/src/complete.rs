//! Completion: a shell asks this program what can come next, so it also knows the services and the servers.

use std::{ffi::OsStr, io::Write};

use clap::{Args, Command, ValueEnum};
use clap_complete::{
    ArgValueCompleter, CompletionCandidate,
    env::{CompleteEnv, Shells},
};
use serde_json::Value;

use crate::{
    api::Json,
    app::{App, Flags, is_preview, kind_of},
    config,
    errors::Result,
    ui,
};

const VARIABLE: &str = "SERVE_COMPLETE";

#[derive(Clone, Copy, ValueEnum)]
enum Shell {
    Bash,
    Zsh,
    Fish,
    Powershell,
    Elvish,
}

/// Print a script that completes serve's commands in your shell
///
/// Print the script that makes Tab complete serve's commands, flags, services and servers. Load it when your shell starts:
///
///   bash         echo 'source <(serve completion bash)' >> ~/.bashrc
///   zsh          echo 'source <(serve completion zsh)' >> ~/.zshrc
///   fish         serve completion fish > ~/.config/fish/completions/serve.fish
///   powershell   serve completion powershell >> $PROFILE
#[derive(Args)]
#[command(verbatim_doc_comment)]
pub struct Completion {
    shell: Shell,
}

impl Completion {
    pub fn run(self) -> Result {
        let name = match self.shell {
            Shell::Bash => "bash",
            Shell::Zsh => "zsh",
            Shell::Fish => "fish",
            Shell::Powershell => "powershell",
            Shell::Elvish => "elvish",
        };
        let mut script = Vec::new();
        Shells::builtins().completer(name).expect("clap knows this shell").write_registration(VARIABLE, "serve", "serve", "serve", &mut script)?;
        Ok(std::io::stdout().write_all(&script)?)
    }
}

/// Answers a shell that asks what can come next, and ends the program. It does nothing for others.
pub fn answer(command: fn() -> Command) {
    if std::env::var_os(VARIABLE).is_some() {
        ui::silence();
        CompleteEnv::with_factory(command).var(VARIABLE).complete();
    }
}

fn candidates(typed: &OsStr, all: impl IntoIterator<Item = (String, String)>) -> Vec<CompletionCandidate> {
    let typed = typed.to_string_lossy();
    all.into_iter().filter(|(name, _)| name.starts_with(&*typed)).map(|(name, about)| CompletionCandidate::new(name).help(Some(about.into()))).collect()
}

/// With the login that is in use without flags.
fn list(path: &str, key: &str) -> Vec<Value> {
    App::new(Flags::default()).api().and_then(|api| api.list(path, key)).unwrap_or_default()
}

pub fn services(typed: &OsStr) -> Vec<CompletionCandidate> {
    let all = list("/services?limit=200", "services");
    candidates(typed, all.iter().filter(|s| !is_preview(s)).map(|s| (s.s("name").to_owned(), format!("{} ({})", s.s("project"), kind_of(s)))))
}

/// For an argument that names a server.
pub fn for_servers() -> ArgValueCompleter {
    ArgValueCompleter::new(servers)
}

fn servers(typed: &OsStr) -> Vec<CompletionCandidate> {
    candidates(typed, list("/servers", "servers").iter().map(|s| (s.s("name").to_owned(), s.s("status").to_owned())))
}

pub fn contexts(typed: &OsStr) -> Vec<CompletionCandidate> {
    let own = config::host_context().ok().map(|_| (config::LOCAL.to_owned(), "this server's Serve".to_owned()));
    let saved = config::Config::load().map(|c| c.contexts.into_iter().map(|c| (c.name, c.url)).collect::<Vec<_>>()).unwrap_or_default();
    candidates(typed, own.into_iter().chain(saved))
}
