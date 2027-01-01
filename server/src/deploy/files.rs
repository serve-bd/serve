//! Paths inside a checkout, and the Dockerfiles in it.

use std::{
    collections::{BTreeSet, HashSet},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

use anyhow::bail;
use regex::Regex;
use serde_json::Value;
use tokio::fs;

use crate::common::crypto::Cipher;

/// A path with its `.` and `..` taken away, without looking at the disk.
pub fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// Joins a path someone wrote onto a folder. It never leaves the folder.
pub fn inside(base: &Path, relative: &str, label: &str) -> anyhow::Result<PathBuf> {
    let mut depth = 0;
    for part in relative.trim_start_matches(['/', '\\']).split('/') {
        match part {
            "" | "." => {}
            ".." => depth -= 1,
            _ => depth += 1,
        }
        if depth < 0 {
            bail!("{label} \"{relative}\" points outside the repository.");
        }
    }
    Ok(normal(&base.join(relative.trim_start_matches(['/', '\\']))))
}

/// The ones that lead outside a folder once links are followed. One that is not there is fine.
pub async fn outside(root: &Path, paths: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    let real = fs::canonicalize(root).await?;
    let mut out = Vec::new();
    for p in paths {
        if fs::canonicalize(p).await.is_ok_and(|p| !p.starts_with(&real)) {
            out.push(p.clone());
        }
    }
    Ok(out)
}

/// Writes a file in one step. A link at its place is replaced, never written through.
pub async fn write(path: &Path, content: impl AsRef<[u8]>, mode: u32) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let part = PathBuf::from(format!("{}.{}.tmp", path.display(), crate::common::ids::new_id()));
    let done = async {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&part).await?;
        file.write_all(content.as_ref()).await?;
        file.flush().await?;
        fs::rename(&part, path).await
    }
    .await;
    if done.is_err() {
        let _ = fs::remove_file(&part).await;
    }
    Ok(done?)
}

/* Build caches */

/// What an organization's cache mounts start with. Keyed, so nobody can aim at another organization's.
pub fn cache_scope(cipher: &Cipher, organization_id: &str) -> String {
    format!("serve-{}", &cipher.keyed(&format!("build-cache:{organization_id}"))[..20])
}

/// Gives every cache mount an id of its organization: builds on a server share them by id alone, and one
/// organization could fill a cache another one's build then trusts.
pub fn scope_caches(text: &str, scope: &str) -> String {
    static MOUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"--mount=("[^"]*"|\S+)"#).expect("the pattern is valid"));
    MOUNT
        .replace_all(text, |c: &regex::Captures<'_>| {
            let raw = &c[1];
            let plain = raw.strip_prefix('"').map(|r| r.trim_end_matches('"'));
            let parts: Vec<&str> = plain.unwrap_or(raw).split(',').collect();
            let get = |key: &str| parts.iter().find_map(|p| p.strip_prefix(key)?.strip_prefix('='));
            if get("type") != Some("cache") {
                return c[0].to_owned();
            }
            let id = ["id", "target", "dst", "destination"].iter().find_map(|k| get(k)).unwrap_or_default();
            let mut next: Vec<String> = parts.iter().filter(|p| !p.starts_with("id=")).map(|p| (*p).to_owned()).collect();
            next.push(format!("id={scope}-{id}"));
            let next = next.join(",");
            if plain.is_some() { format!("--mount=\"{next}\"") } else { format!("--mount={next}") }
        })
        .into_owned()
}

/// The same in Dockerfiles of a checkout.
pub async fn scope_dockerfiles(files: &[PathBuf], scope: &str, root: &Path) -> anyhow::Result<()> {
    let real_root = fs::canonicalize(root).await?;
    for file in files {
        let Ok(real) = fs::canonicalize(file).await else { continue };
        if !real.starts_with(&real_root) {
            bail!("The Dockerfile {} leads outside the repository.", file.strip_prefix(root).unwrap_or(file).display());
        }
        let Ok(text) = fs::read_to_string(&real).await else { continue };
        if text.contains("type=cache") {
            write(&real, scope_caches(&text, scope), 0o644).await?;
        }
    }
    Ok(())
}

pub fn is_name(key: &str) -> bool {
    !key.is_empty() && !key.as_bytes()[0].is_ascii_digit() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Declares these names as ARG in every stage of a Dockerfile: an argument reaches only the stages that do. A
/// stage that has one already keeps its own line.
pub fn declare_args(content: &str, keys: &[&str]) -> String {
    static FROM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*from\s").expect("the pattern is valid"));
    static ARG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*arg\s+([A-Za-z_][A-Za-z0-9_]*)").expect("the pattern is valid"));
    let mut seen = HashSet::new();
    let names: Vec<&str> = keys.iter().copied().filter(|k| is_name(k) && seen.insert(*k)).collect();
    let lines: Vec<&str> = content.lines().collect();
    if names.is_empty() || !lines.iter().any(|l| FROM.is_match(l)) {
        return content.to_owned();
    }
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        out.push(lines[i].to_owned());
        if FROM.is_match(lines[i]) {
            while lines[i].trim_end().ends_with('\\') && i + 1 < lines.len() {
                i += 1;
                out.push(lines[i].to_owned());
            }
            let own: HashSet<&str> = lines[i + 1..].iter().take_while(|l| !FROM.is_match(l)).filter_map(|l| Some(ARG.captures(l)?.get(1)?.as_str())).collect();
            out.extend(names.iter().filter(|k| !own.contains(*k)).map(|k| format!("ARG {k}")));
        }
        i += 1;
    }
    let end = if content.ends_with('\n') { "\n" } else { "" };
    out.join("\n") + end
}

/* What a compose file reads beside itself */

/// An address, not a path.
fn is_address(text: &str) -> bool {
    text.split_once(':')
        .is_some_and(|(scheme, _)| scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
}

fn services(doc: &Value) -> impl Iterator<Item = &Value> {
    doc["services"].as_object().into_iter().flat_map(|s| s.values())
}

/// Docker follows links in these, so each is checked on disk once the repository is here: mounted folders, env
/// files, build folders and Dockerfiles, files of secrets and configs.
pub fn local_paths(doc: &Value, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut add = |p: &Value, base: &Path| {
        if let Some(p) = p.as_str().filter(|p| !p.is_empty() && !is_address(p)) {
            out.push(normal(&base.join(p)));
        }
    };
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    for s in services(doc) {
        for v in list(&s["volumes"]) {
            match v.as_str() {
                Some(text) if text.starts_with('.') => add(&text.split(':').next().into(), dir),
                Some(_) => {}
                None if v["type"] == "bind" => add(&v["source"], dir),
                None => {}
            }
        }
        let env = if s["env_file"].is_string() { vec![s["env_file"].clone()] } else { list(&s["env_file"]) };
        for f in env {
            add(if f.is_string() { &f } else { &f["path"] }, dir);
        }
        let build = &s["build"];
        let context = if build.is_string() { build } else { &build["context"] };
        let context_dir = context.as_str().filter(|c| !c.is_empty() && !is_address(c)).map_or_else(|| dir.to_owned(), |c| normal(&dir.join(c)));
        add(context, dir);
        if build.is_object() {
            add(&build["dockerfile"], &context_dir);
            for e in list(&build["additional_contexts"]) {
                add(&e.as_str().and_then(|e| e.split_once('=')).map(|(_, p)| p).into(), dir);
            }
            for (_, c) in build["additional_contexts"].as_object().into_iter().flatten() {
                add(c, dir);
            }
        }
    }
    for kind in ["secrets", "configs"] {
        for (_, def) in doc[kind].as_object().into_iter().flatten() {
            add(&def["file"], dir);
        }
    }
    out
}

/// The Dockerfiles a compose file builds from.
pub fn dockerfiles(doc: &Value, dir: &Path) -> Vec<PathBuf> {
    let of = |s: &Value| {
        let build = &s["build"];
        let context = if build.is_object() { build["context"].as_str().unwrap_or(".") } else { build.as_str().filter(|b| !b.is_empty())? };
        let file = build["dockerfile"].as_str().filter(|f| !f.is_empty()).unwrap_or("Dockerfile");
        (!is_address(context)).then(|| normal(&dir.join(context).join(file)))
    };
    services(doc).filter_map(of).collect::<BTreeSet<_>>().into_iter().collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn paths_stay_inside() {
        let get = |p| inside(Path::new("/a/b"), p, "Path").map(|p| p.display().to_string());
        assert_eq!(get("/x/../y/./z").unwrap(), "/a/b/y/z");
        assert_eq!(get("").unwrap(), "/a/b");
        assert!(get("../b2").is_err() && get("x/../../b/y").is_err());
    }

    #[test]
    fn caches_are_an_organizations_own() {
        let get = |t: &str| scope_caches(t, "s");
        assert_eq!(get("RUN --mount=type=cache,target=/root/.npm npm ci"), "RUN --mount=type=cache,target=/root/.npm,id=s-/root/.npm npm ci");
        assert_eq!(get(r#"RUN --mount="type=cache,id=x,target=/c" y"#), r#"RUN --mount="type=cache,target=/c,id=s-x" y"#);
        assert_eq!(get("RUN --mount=type=secret,id=x y"), "RUN --mount=type=secret,id=x y");
    }

    #[test]
    fn arguments_reach_every_stage() {
        let file = "ARG V=1\nFROM a:$V AS x\nRUN y\nfrom b \\\n  AS z\nARG A=own\nRUN z\n";
        assert_eq!(declare_args(file, &["A", "B", "A", "no-name"]), "ARG V=1\nFROM a:$V AS x\nARG A\nARG B\nRUN y\nfrom b \\\n  AS z\nARG B\nARG A=own\nRUN z\n");
        assert_eq!(declare_args("RUN x", &["A"]), "RUN x");
    }

    #[test]
    fn what_a_stack_reads() {
        let doc = json!({
            "services": {
                "a": { "build": { "context": "app", "dockerfile": "../D", "additional_contexts": ["x=./more", "y=docker-image://z"] }, "volumes": ["./data:/data", "named:/n", { "type": "bind", "source": "conf" }], "env_file": [{ "path": "a.env" }] },
                "b": { "build": "https://github.com/x/y.git", "env_file": "b.env" },
                "c": { "build": "." },
            },
            "secrets": { "s": { "file": "secret" } },
        });
        let shown = |all: Vec<PathBuf>| all.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(" ");
        assert_eq!(shown(local_paths(&doc, Path::new("/r"))), "/r/data /r/conf /r/a.env /r/app /r/D /r/more /r/b.env /r /r/secret");
        assert_eq!(shown(dockerfiles(&doc, Path::new("/r"))), "/r/D /r/Dockerfile");
    }
}
