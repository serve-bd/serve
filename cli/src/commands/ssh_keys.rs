//! The SSH keys that Serve reaches servers with.

use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, SERVER_ADMIN, confirm_name, is_list_only, needs, pick};
use crate::{
    api::{Json, p},
    app::App,
    config::home,
    errors::{Result, need_choice, usage},
    ui,
};

/// List, add and remove the SSH keys Serve connects to servers with
///
/// List the SSH keys Serve uses to connect to your servers. Only public keys are shown. Adding and removing keys needs an organization
/// admin.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve ssh-keys\n  serve ssh-keys add deploy\n  serve ssh-keys add laptop --file ~/.ssh/id_ed25519\n  serve ssh-keys rm deploy")]
pub struct SshKeys {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<SshKeysCommand>,
}

#[derive(Subcommand)]
enum SshKeysCommand {
    /// List the SSH keys
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Add an SSH key (a new one, or your own with --file)
    ///
    /// Add an SSH key. Without --file, Serve makes a new ed25519 key pair and keeps the private key. With --file, it stores the private key
    /// you give (OpenSSH or PEM format).
    ///
    /// The public key is printed: put it in ~/.ssh/authorized_keys on the server, then add the server with `serve servers add --key <name>`.
    #[command(after_help = "Examples:\n  serve ssh-keys add deploy\n  serve ssh-keys add deploy >> deploy.pub\n  serve ssh-keys add laptop --file ~/.ssh/id_ed25519")]
    Add {
        name: String,
        /// A private key file to store instead of making a new key
        #[arg(long, short)]
        file: Option<String>,
        /// A note about the key
        #[arg(long)]
        description: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// Delete an SSH key
    ///
    /// Delete an SSH key. A key that servers still use cannot be deleted: give them another key first. Asks for the key's name unless --yes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve ssh-keys rm deploy\n  serve ssh-keys rm deploy --yes")]
    Rm {
        name: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
}

/// A file with a key or a certificate. "~/" is the home folder, also where the shell did not put it in.
pub fn read_key_file(path: &str) -> Result<String> {
    let file = match (path.strip_prefix("~/"), home()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    };
    let about = file.metadata().with_context(|| format!("cannot read {path}"))?;
    if about.is_dir() {
        bail!("{path} is a folder, not a file");
    }
    if about.len() > 1 << 20 {
        bail!("{path} is larger than 1 MB: is it the right file?");
    }
    std::fs::read_to_string(&file).with_context(|| format!("cannot read {path}"))
}

fn all(app: &App) -> Result<Vec<Value>> {
    needs(app.api()?.list("/ssh-keys", "keys"), SERVER_ADMIN)
}

/// The key for a new server: the one that was named, the only one, or a pick.
pub fn pick_key(app: &App, name: Option<&str>) -> Result<String> {
    let keys = all(app)?;
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        return pick(&keys, name, "SSH key", "serve ssh-keys", &["name"]).map(|k| k.s("id").to_owned());
    }
    match &keys[..] {
        [] => bail!("there is no SSH key yet. Add one with `serve ssh-keys add <name>`, put its public key on the server, then pass --key <name>"),
        [one] => Ok(one.s("id").to_owned()),
        _ => {
            let options = keys.iter().map(|k| (format!("{}  {}", k.s("name"), k.s("fingerprint")), k.s("id").to_owned())).collect();
            need_choice(ui::select("Which SSH key?", options), "there are several SSH keys: pass --key <name>")
        }
    }
}

impl SshKeys {
    pub fn run(self, app: &App) -> Result {
        match self.command {
            None => list(app, self.out.json),
            Some(SshKeysCommand::Ls(out)) => list(app, out.json || self.out.json),
            Some(SshKeysCommand::Add { name, file, description, out }) => add(app, &name, file, description, out.json || self.out.json),
            Some(SshKeysCommand::Rm { name, yes }) => {
                is_list_only(self.out.json)?;
                let keys = all(app)?;
                let k = pick(&keys, &name, "SSH key", "serve ssh-keys", &["name"])?;
                confirm_name("an SSH key", k.s("name"), yes)?;
                needs(app.api()?.delete(&format!("/ssh-keys/{}", p(k.s("id")))), SERVER_ADMIN)?;
                ui::success(&format!("Deleted the SSH key {}.", ui::bold(k.s("name"))));
                Ok(())
            }
        }
    }
}

fn list(app: &App, json: bool) -> Result {
    let keys = all(app)?;
    if json {
        return ui::json(&keys.into());
    }
    if keys.is_empty() {
        ui::info("No SSH keys yet. Add one with `serve ssh-keys add <name>`.");
        return Ok(());
    }
    let rows = keys.iter().map(|k| vec![k.s("name").into(), k.s("fingerprint").into(), ui::ago(k.s("createdAt")), k.s("id").into()]);
    ui::table(&["NAME", "FINGERPRINT", "CREATED", "ID"], rows.collect());
    Ok(())
}

fn private_key(file: &str) -> Result<String> {
    let text = read_key_file(file)?;
    let text = text.trim();
    if text.starts_with("ssh-") || text.starts_with("ecdsa-") || file.ends_with(".pub") {
        return Err(usage(format!("{file} is a public key. Pass the private key file (the one without .pub)")));
    }
    if !text.contains("PRIVATE KEY") {
        return Err(usage(format!("{file} does not look like a private key (OpenSSH or PEM)")));
    }
    Ok(format!("{text}\n"))
}

fn add(app: &App, name: &str, file: Option<String>, description: Option<String>, json: bool) -> Result {
    let mut body = json!({ "name": name });
    if let Some(d) = description.filter(|d| !d.is_empty()) {
        body["description"] = d.into();
    }
    if let Some(f) = file.filter(|f| !f.is_empty()) {
        body["privateKey"] = private_key(&f)?.into();
    }
    let r = needs(app.api()?.post("/ssh-keys", &body), SERVER_ADMIN)?;
    if json {
        return ui::json(&r);
    }
    ui::success(&format!("Added the SSH key {} ({}).", ui::bold(name), r.s("fingerprint")));
    ui::info("Put this public key in ~/.ssh/authorized_keys on the server:");
    ui::out(r.s("publicKey"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_private_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path.to_str().unwrap().to_owned()
        };
        assert_eq!(private_key(&file("a", "-----BEGIN OPENSSH PRIVATE KEY-----\nx\n\n")).unwrap(), "-----BEGIN OPENSSH PRIVATE KEY-----\nx\n");
        assert!(private_key(&file("b", "ssh-ed25519 AAAA me")).unwrap_err().to_string().contains("is a public key"));
        assert!(private_key(&file("c", "hello")).unwrap_err().to_string().contains("does not look like"));
        assert!(private_key(dir.path().to_str().unwrap()).unwrap_err().to_string().contains("is a folder"));
    }
}
