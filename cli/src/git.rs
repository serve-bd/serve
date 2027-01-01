//! The commit, the branch and the changes of a folder in git.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::config::{home, var};

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Info {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub commit: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub branch: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subject: String,
    /// There is work that is not committed.
    pub dirty: bool,
}

/// Runs git. None: it failed, is not there, or took long. A huge or broken repository must not hold up a deploy.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // It never asks for a password.
        .envs([("GIT_TERMINAL_PROMPT", "0"), ("GIT_OPTIONAL_LOCKS", "0")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut all = Vec::new();
        std::io::Read::read_to_end(&mut out, &mut all).map(|_| all)
    });
    let until = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait().ok()? {
            Some(s) => break s,
            None if Instant::now() > until => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let text = reader.join().ok()?.ok()?;
    status.success().then(|| String::from_utf8_lossy(&text).into_owned())
}

/// None: the folder is not in git. A repository without commits has no commit, and a detached one no branch.
pub fn read(dir: &Path) -> Option<Info> {
    let mut info = parse(&git(dir, &["status", "--porcelain=v2", "--branch"])?);
    if !info.commit.is_empty() {
        info.subject = git(dir, &["log", "-1", "--format=%s"]).unwrap_or_default().trim().to_owned();
    }
    Some(info)
}

fn parse(status: &str) -> Info {
    let mut info = Info::default();
    for line in status.lines().filter(|l| !l.is_empty()) {
        if let Some(c) = line.strip_prefix("# branch.oid ") {
            info.commit = Some(c).filter(|c| *c != "(initial)").unwrap_or_default().to_owned();
        } else if let Some(b) = line.strip_prefix("# branch.head ") {
            info.branch = Some(b).filter(|b| *b != "(detached)").unwrap_or_default().to_owned();
        } else if !line.starts_with('#') {
            info.dirty = true;
        }
    }
    info
}

/// The person's own ignore file for all repositories.
pub fn excludes_file(dir: &Path) -> Option<PathBuf> {
    let set = git(dir, &["config", "--path", "--get", "core.excludesfile"]).map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
    let file = match set {
        Some(p) => match p.strip_prefix("~/") {
            Some(rest) => home()?.join(rest),
            None => p.into(),
        },
        None => var("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| Some(home()?.join(".config")))?.join("git/ignore"),
    };
    file.exists().then_some(file)
}

/// Whether the repository takes names for the same whatever their case.
pub fn ignores_case(dir: &Path) -> bool {
    git(dir, &["config", "--bool", "--get", "core.ignorecase"]).is_some_and(|o| o.trim() == "true")
}

/// A commit's hash, as the server takes it.
pub fn is_sha(s: &str) -> bool {
    (4..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_state_of_a_repository() {
        let clean = parse("# branch.oid abc123\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +0 -0\n");
        assert_eq!(clean, Info { commit: "abc123".into(), branch: "main".into(), ..Info::default() });
        let new = parse("# branch.oid (initial)\n# branch.head (detached)\n? file\n");
        assert_eq!(new, Info { dirty: true, ..Info::default() });
    }

    #[test]
    fn reads_a_real_repository() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| git(dir.path(), args).is_some();
        assert!(read(dir.path()).is_none());
        assert!(run(&["init", "-q", "-b", "work"]));
        std::fs::write(dir.path().join("a"), "1").unwrap();
        assert!(run(&["add", "."]) && run(&["-c", "user.name=a", "-c", "user.email=a@b.test", "commit", "-qm", "First one"]));
        let info = read(dir.path()).unwrap();
        assert_eq!((info.branch.as_str(), info.subject.as_str(), info.dirty, is_sha(&info.commit), short(&info.commit).len()), ("work", "First one", false, true, 7));
    }

    #[test]
    fn knows_a_hash() {
        assert!(is_sha("abcd") && is_sha(&"a1".repeat(20)) && !is_sha("abc") && !is_sha("main") && !is_sha(&"a".repeat(65)));
    }
}
