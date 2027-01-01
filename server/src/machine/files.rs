//! Files on a server's disk. Both kinds of server run the same small shell scripts, so what works here works there;
//! each call is one trip to the server.

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};

use super::{Input, Machine, Options, sh};
use crate::common::ids::new_id;

#[derive(Debug, Clone, PartialEq)]
pub struct Stat {
    pub size: u64,
    pub modified: DateTime<Utc>,
    pub is_dir: bool,
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |(dir, _)| if dir.is_empty() { "/" } else { dir })
}

impl Machine {
    pub async fn read(&self, file: &str) -> anyhow::Result<Vec<u8>> {
        if self.is_local() {
            return tokio::fs::read(file).await.with_context(|| format!("Could not read {file}"));
        }
        // As text the bytes would change: they travel as base64.
        let text = self.run(&format!("base64 < {}", sh(file))).await?.ok()?;
        let packed: String = text.split_whitespace().collect();
        Ok(base64::Engine::decode(&base64::engine::general_purpose::STANDARD, packed)?)
    }

    pub async fn read_text(&self, file: &str) -> anyhow::Result<String> {
        Ok(String::from_utf8_lossy(&self.read(file).await?).into_owned())
    }

    /// Bytes from a place in a file on, for following a log.
    pub async fn read_from(&self, file: &str, offset: u64, most: u64) -> anyhow::Result<Vec<u8>> {
        let text = self.run(&format!("tail -c +{} -- {} | head -c {most} | base64", offset + 1, sh(file))).await?.ok()?;
        let packed: String = text.split_whitespace().collect();
        Ok(base64::Engine::decode(&base64::engine::general_purpose::STANDARD, packed)?)
    }

    /// Writes a file in one step: nobody ever sees half of it. A file that holds the same already stays as
    /// it is. True when it changed. `mode`: like 0o600, set before anything is in it.
    pub async fn write(&self, file: &str, content: impl Into<Vec<u8>>, mode: Option<u32>) -> anyhow::Result<bool> {
        let (target, tmp) = (sh(file), sh(&format!("{file}.{}.tmp", new_id())));
        let (guard, set) = match mode {
            Some(mode) => ("umask 077 && ", format!("chmod {mode:o} {tmp} && ")),
            None => ("", String::new()),
        };
        // The same content with another mode is a change too: `mv` brings the mode along.
        let same = if mode.is_some() { format!("[ \"$(stat -c %a -- {target} 2>/dev/null)\" = \"$(stat -c %a -- {tmp})\" ] && ") } else { String::new() };
        let script = format!(
            "mkdir -p {dir} && ({guard}cat > {tmp}) && {set}if {same}cmp -s {tmp} {target}; then rm -f {tmp}; echo same; else mv -f {tmp} {target} && echo changed; fi || {{ rm -f {tmp}; exit 1; }}",
            dir = sh(parent(file)),
        );
        let out = self.run_with(&script, Options { input: Input::Text(content.into()), ..Options::default() }).await?.ok().with_context(|| format!("Could not write {file}"))?;
        Ok(out.trim() == "changed")
    }

    /// None when there is nothing there.
    pub async fn stat(&self, path: &str) -> anyhow::Result<Option<Stat>> {
        let out = self.run(&format!("[ -e {p} ] || exit 0; stat -L -c '%s %Y %F' -- {p}", p = sh(path))).await?.ok()?;
        let mut parts = out.trim().splitn(3, ' ');
        let (Some(size), Some(time), Some(kind)) = (parts.next(), parts.next(), parts.next()) else { return Ok(None) };
        let modified = time.parse().ok().and_then(|t| DateTime::from_timestamp(t, 0)).unwrap_or_default();
        Ok(Some(Stat { size: size.parse().unwrap_or(0), modified, is_dir: kind == "directory" }))
    }

    pub async fn exists(&self, path: &str) -> anyhow::Result<bool> {
        Ok(self.run(&format!("[ -e {} ]", sh(path))).await?.code == 0)
    }

    /// The names in a folder; none when it is not there.
    pub async fn list(&self, dir: &str) -> anyhow::Result<Vec<String>> {
        let out = self
            .run(&format!("cd {} 2>/dev/null || exit 0; for f in * .[!.]* ..?*; do [ -e \"$f\" ] || [ -L \"$f\" ] || continue; printf '%s\\0' \"$f\"; done", sh(dir)))
            .await?
            .ok()?;
        Ok(out.split('\0').filter(|n| !n.is_empty()).map(str::to_owned).collect())
    }

    pub async fn make_dir(&self, dir: &str) -> anyhow::Result<()> {
        self.run(&format!("mkdir -p {}", sh(dir))).await?.ok().map(drop)
    }

    /// Removes a file or a folder with all in it. Never the root or a relative path.
    pub async fn remove(&self, path: &str) -> anyhow::Result<()> {
        if !path.starts_with('/') || path.split('/').filter(|p| !p.is_empty()).count() < 2 || path.split('/').any(|p| p == "..") {
            bail!("{path} is not a path Serve removes.");
        }
        self.run(&format!("rm -rf -- {}", sh(path))).await?.ok().map(drop)
    }

    /// Removes paths within a folder. One whose own folder leads outside it (through a link a container
    /// planted) is left alone.
    pub async fn remove_inside(&self, root: &str, paths: &[String]) -> anyhow::Result<()> {
        for some in paths.chunks(200) {
            let list = some.iter().map(|p| sh(p)).collect::<Vec<_>>().join(" ");
            let script = format!(
                "root=$(cd -P -- {} 2>/dev/null && pwd -P) || exit 0; for p in {list}; do parent=$(cd -P -- \"$root/$(dirname -- \"$p\")\" 2>/dev/null && pwd -P) || continue; \
                 case \"$parent/\" in \"$root\"/*) rm -rf -- \"$parent/$(basename -- \"$p\")\" ;; esac; done",
                sh(root)
            );
            self.run(&script).await?.ok()?;
        }
        Ok(())
    }

    /// Copies a folder of this machine to the server, over the files that are there; others stay (data of
    /// mounted folders).
    pub async fn upload_dir(&self, from: &str, to: &str) -> anyhow::Result<()> {
        if self.is_local() {
            if from.trim_end_matches('/') == to.trim_end_matches('/') {
                return Ok(());
            }
            return self.run(&format!("mkdir -p {to} && cp -a {from}/. {to}/", to = sh(to), from = sh(from))).await?.ok().map(drop);
        }
        let mut tar = super::process::spawn(tokio::process::Command::new("tar").args(["-C", from, "-cf", "-", "."]))?;
        let packed = std::mem::replace(&mut tar.stdout, Box::new(tokio::io::empty()));
        let options = Options { input: Input::From(packed), limit: Some(std::time::Duration::from_secs(900)), ..Options::default() };
        self.run_with(&format!("mkdir -p {to} && tar -xf - -C {to}", to = sh(to)), options).await?.ok().context("Upload to the server failed")?;
        Ok(())
    }
}
