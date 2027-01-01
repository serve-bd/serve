//! What goes into the upload of a folder: all but what the ignore files name, as a .tar.gz.

mod rules;

use std::{
    collections::BTreeMap,
    fs::{self, File, FileType, Metadata},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, bail};
use flate2::{Compression, write::GzEncoder};
use tempfile::NamedTempFile;

use crate::errors::Result;
use rules::Rules;

#[derive(Default)]
pub struct Options {
    /// .env files go too.
    pub include_env: bool,
    /// The person's own ignore file of git.
    pub global_excludes: Option<PathBuf>,
    pub any_case: bool,
}

#[derive(Debug, PartialEq)]
enum What {
    Folder,
    File(u64),
    /// Its target, from where the link is.
    Link(String),
}

struct Entry {
    path: String,
    what: What,
    mode: u32,
    modified: u64,
}

#[derive(Default)]
pub struct Found {
    root: PathBuf,
    entries: Vec<Entry>,
    /// Files and links.
    pub count: usize,
    pub size: i64,
    pub skipped_env: Vec<String>,
    /// Links that lead out of the folder.
    pub skipped_links: Vec<String>,
    pub unreadable: Vec<String>,
    /// The ignore files that were used, like ".gitignore (2 files)".
    pub rules: Vec<String>,
    /// "file: line" of each line that is no pattern.
    pub bad_rules: Vec<String>,
}

/// .env, .env.local, .env-prod, .envrc, production.env and the like.
pub fn is_env_file(name: &str) -> bool {
    let n = name.to_lowercase();
    n == ".env" || n == ".envrc" || n.starts_with(".env.") || n.starts_with(".env-") || n.ends_with(".env")
}

/// A build with Docker needs them, also when the .dockerignore names them.
fn is_for_docker(name: &str) -> bool {
    let n = name.to_lowercase();
    n == ".dockerignore" || n == "dockerfile" || n.starts_with("dockerfile.") || n.ends_with(".dockerfile")
}

/// Whether a folder has a file that a build starts from.
pub fn is_project(dir: &Path) -> bool {
    const SIGNS: [&str; 30] = [
        "package.json",
        "Dockerfile",
        "dockerfile",
        "go.mod",
        "requirements.txt",
        "pyproject.toml",
        "Pipfile",
        "setup.py",
        "index.html",
        "Gemfile",
        "composer.json",
        "Cargo.toml",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "deno.json",
        "deno.jsonc",
        "bun.lockb",
        "mix.exs",
        "Procfile",
        "nixpacks.toml",
        "railpack.json",
        "project.json",
        "pubspec.yaml",
        "Package.swift",
        "CMakeLists.txt",
        "Makefile",
        "docker-compose.yml",
        "compose.yml",
        "compose.yaml",
    ];
    let dotnet = |d: fs::ReadDir| d.flatten().any(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".csproj") || n.ends_with(".sln")));
    SIGNS.iter().any(|s| dir.join(s).exists()) || fs::read_dir(dir).is_ok_and(dotnet)
}

/// The root of the repository a folder is in, and its git folder. .git can be a file that names it (worktrees, submodules).
fn repository(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let top = dir.ancestors().find(|d| d.join(".git").exists())?;
    let git = top.join(".git");
    let named = fs::read_to_string(&git).ok().and_then(|t| Some(top.join(t.trim().strip_prefix("gitdir:")?.trim())));
    let Some(own) = named else { return Some((top.into(), git)) };
    // A worktree has its excludes in the folder it shares.
    let shared = fs::read_to_string(own.join("commondir")).map(|c| own.join(c.trim()));
    Some((top.into(), shared.unwrap_or(own)))
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") }
}

struct Walk {
    options: Options,
    rules: Rules,
    found: Found,
    /// The .serveignore files count in place of git's.
    own_rules: bool,
    /// How many ignore files of folders were used.
    files: usize,
}

/// Lists what goes up. With a .serveignore in the folder these files replace the rules of git, so that what a build made can
/// be sent. Else git's count: each .gitignore from the repository's root down (which may be above the folder),
/// .git/info/exclude and the person's own. A .dockerignore counts on top of both.
pub fn scan(root: &Path, options: Options) -> Result<Found> {
    let root = std::path::absolute(root)?;
    if !root.is_dir() {
        bail!("{} is not a folder", root.display());
    }
    let own_rules = root.join(".serveignore").exists();
    let mut w = Walk { options, rules: Rules::default(), found: Found { root: root.clone(), ..Found::default() }, own_rules, files: 0 };
    if !own_rules {
        if let Some(file) = w.options.global_excludes.clone()
            && w.load(&file, "", "global git ignore").is_some_and(|n| n > 0)
        {
            w.found.rules.push("global git ignore".into());
        }
        if let Some((top, git)) = repository(&root) {
            if w.load(&git.join("info/exclude"), "", ".git/info/exclude").is_some_and(|n| n > 0) {
                w.found.rules.push(".git/info/exclude".into());
            }
            let between: Vec<String> = root.strip_prefix(&top).into_iter().flat_map(Path::components).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            for i in 0..between.len() {
                let dir = between[..i].join("/");
                w.files += usize::from(w.load(&top.join(&dir).join(".gitignore"), &dir, &join(&dir, ".gitignore")).is_some());
            }
            w.rules.prefix = between.join("/");
        }
    }
    if let Ok(text) = fs::read(root.join(".dockerignore")) {
        let (rules, bad) = rules::parse(&String::from_utf8_lossy(&text), "", true, false);
        w.rules.docker = Some(rules);
        w.found.bad_rules.extend(bad.iter().map(|b| format!(".dockerignore: {b}")));
    }
    w.walk("", false)?;
    let name = if own_rules { ".serveignore" } else { ".gitignore" };
    match w.files {
        0 => {}
        1 => w.found.rules.push(name.into()),
        n => w.found.rules.push(format!("{name} ({n} files)")),
    }
    if w.rules.docker.is_some() {
        w.found.rules.push(".dockerignore".into());
    }
    Ok(w.found)
}

impl Walk {
    /// Adds the rules of a file, and gives how many there are. None: there is no such file.
    fn load(&mut self, file: &Path, base: &str, name: &str) -> Option<usize> {
        let text = fs::read(file).ok()?;
        let (rules, bad) = rules::parse(&String::from_utf8_lossy(&text), base, false, self.options.any_case && !self.own_rules);
        self.found.bad_rules.extend(bad.iter().map(|b| format!("{name}: {b}")));
        let count = rules.len();
        self.rules.git.extend(rules);
        Some(count)
    }

    fn walk(&mut self, at: &str, in_ignored: bool) -> Result {
        let dir = self.found.root.join(at);
        let mut entries: Vec<_> = match fs::read_dir(&dir) {
            Ok(all) => all.flatten().collect(),
            Err(e) if at.is_empty() => return Err(e).with_context(|| format!("cannot read {}", dir.display())),
            Err(_) => {
                self.found.unreadable.push(format!("{at}/"));
                return Ok(());
            }
        };
        entries.sort_by_key(fs::DirEntry::file_name);
        let (file, base) =
            if self.own_rules { (".serveignore", at.to_owned()) } else { (".gitignore", if at.is_empty() { self.rules.prefix.clone() } else { join(&self.rules.prefix, at) }) };
        self.files += usize::from(self.load(&dir.join(file), &base, &join(at, file)).is_some());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            // .git may be a file too.
            if matches!(name.as_str(), ".git" | ".serve" | "node_modules") {
                continue;
            }
            let (path, Ok(kind)) = (join(at, &name), e.file_type()) else { continue };
            let (mut git, mut docker) = self.rules.of(&path, kind.is_dir());
            if !kind.is_dir() && is_env_file(&name) && !self.options.include_env {
                if !in_ignored && !git && !docker {
                    self.found.skipped_env.push(path);
                }
                continue;
            }
            if !kind.is_dir() && !in_ignored && is_for_docker(&name) {
                (git, docker) = (false, false);
            }
            if kind.is_dir() {
                // Nothing comes back out of a folder git ignores. Out of one that only Docker ignores it can.
                if git || (docker && !self.rules.can_bring_back()) {
                    continue;
                }
                let Ok(meta) = e.metadata() else {
                    self.found.unreadable.push(format!("{path}/"));
                    continue;
                };
                if !docker {
                    self.found.entries.push(Entry { path: path.clone(), what: What::Folder, mode: mode(&meta, None), modified: modified(&meta) });
                }
                self.walk(&path, docker)?;
            } else if !git && !docker {
                self.file(path, &e.path(), kind, e.metadata());
            }
        }
        Ok(())
    }

    fn file(&mut self, path: String, full: &Path, kind: FileType, meta: io::Result<Metadata>) {
        let Ok(meta) = meta else { return self.found.unreadable.push(path) };
        let (what, mode) = if kind.is_symlink() {
            let Some(target) = self.target(full) else { return self.found.skipped_links.push(path) };
            (What::Link(target), 0o777)
        } else if kind.is_file() {
            let Ok(mut f) = File::open(full) else { return self.found.unreadable.push(path) };
            (What::File(meta.len()), mode(&meta, Some(&mut f)))
        } else {
            // Sockets and devices do not go into an archive.
            return;
        };
        self.found.count += 1;
        if let What::File(n) = what {
            self.found.size += i64::try_from(n).unwrap_or(0);
        }
        self.found.entries.push(Entry { path, what, mode, modified: modified(&meta) });
    }

    /// Where a link leads, when that is in the folder: by its text, and after all links on the way.
    fn target(&self, link: &Path) -> Option<String> {
        let dir = link.parent()?;
        let to = clean(&dir.join(fs::read_link(link).ok()?));
        if !to.starts_with(&self.found.root) {
            return None;
        }
        // One that leads nowhere stays as it is.
        if let Ok(real) = link.canonicalize()
            && !real.starts_with(self.found.root.canonicalize().ok()?)
        {
            return None;
        }
        Some(relative(dir, &to))
    }
}

/// A path without "." and "..", by its text alone.
fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// The way from a folder to a path, with slashes.
pub fn relative(from: &Path, to: &Path) -> String {
    let (from, to): (Vec<_>, Vec<_>) = (from.components().collect(), to.components().collect());
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts = vec!["..".to_owned(); from.len() - same];
    parts.extend(to[same..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

fn modified(meta: &Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

#[cfg(unix)]
fn mode(meta: &Metadata, _: Option<&mut File>) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777
}

#[cfg(not(unix))]
fn mode(_: &Metadata, file: Option<&mut File>) -> u32 {
    file.map_or(0o755, |f| mode_by_start(f))
}

/// Windows has no bit for a program: a file that starts with #! is one.
#[cfg(any(test, not(unix)))]
fn mode_by_start(file: &mut impl Read) -> u32 {
    let mut head = [0; 2];
    if file.read_exact(&mut head).is_ok() && &head == b"#!" { 0o755 } else { 0o644 }
}

/// Reads exactly as much as the archive says: a file that changed since the scan is cut or filled up, and the archive stays
/// whole.
pub struct Exact<R> {
    inner: R,
    left: u64,
    is_over: bool,
}

impl<R> Exact<R> {
    pub fn new(inner: R, size: u64) -> Self {
        Self { inner, left: size, is_over: false }
    }
}

impl<R: Read> Read for Exact<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        if most == 0 {
            return Ok(0);
        }
        let mut n = if self.is_over { 0 } else { self.inner.read(&mut buf[..most])? };
        if n == 0 {
            self.is_over = true;
            buf[..most].fill(0);
            n = most;
        }
        self.left -= n as u64;
        Ok(n)
    }
}

impl Found {
    /// The biggest folders and files at the top, with their size.
    pub fn largest(&self, most: usize) -> Vec<(String, i64)> {
        let mut sizes: BTreeMap<String, i64> = BTreeMap::new();
        for e in &self.entries {
            if let What::File(n) = e.what {
                let top = e.path.split_once('/').map_or(e.path.clone(), |(t, _)| format!("{t}/"));
                *sizes.entry(top).or_default() += i64::try_from(n).unwrap_or(0);
            }
        }
        let mut all: Vec<_> = sizes.into_iter().collect();
        all.sort_by_key(|(_, n)| -n);
        all.truncate(most);
        all
    }

    /// Writes the archive. It ends early when `is_stopped` says so.
    fn write(&self, to: impl Write, is_stopped: &dyn Fn() -> bool) -> Result {
        let mut tar = tar::Builder::new(GzEncoder::new(to, Compression::fast()));
        for e in &self.entries {
            if is_stopped() {
                bail!("stopped");
            }
            let mut h = tar::Header::new_gnu();
            h.set_mode(e.mode);
            h.set_mtime(e.modified);
            h.set_size(0);
            h.set_entry_type(tar::EntryType::Regular);
            match &e.what {
                What::Folder => {
                    h.set_entry_type(tar::EntryType::Directory);
                    tar.append_data(&mut h, format!("{}/", e.path), io::empty())?;
                }
                What::Link(target) => {
                    h.set_entry_type(tar::EntryType::Symlink);
                    tar.append_link(&mut h, &e.path, target)?;
                }
                What::File(size) => {
                    let path = self.root.join(&e.path);
                    let why = || format!("cannot read {}", path.display());
                    h.set_size(*size);
                    let file = Exact::new(File::open(&path).with_context(why)?, *size);
                    tar.append_data(&mut h, &e.path, file).with_context(why)?;
                }
            }
        }
        tar.into_inner()?.finish()?;
        Ok(())
    }

    /// The archive in a file that goes when it is dropped, and its size.
    pub fn archive(&self, is_stopped: &dyn Fn() -> bool) -> Result<(NamedTempFile, u64)> {
        let mut file = tempfile::Builder::new().prefix("serve-upload-").suffix(".tar.gz").tempfile()?;
        self.write(io::BufWriter::new(file.as_file_mut()), is_stopped)?;
        let size = file.as_file().metadata()?.len();
        Ok((file, size))
    }
}

#[cfg(test)]
mod tests {
    use flate2::read::GzDecoder;

    use super::*;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        dir
    }

    fn files(f: &Found) -> Vec<&str> {
        let mut all: Vec<&str> = f.entries.iter().filter(|e| e.what != What::Folder).map(|e| e.path.as_str()).collect();
        all.sort_unstable();
        all
    }

    fn of(root: &Path) -> Found {
        scan(root, Options::default()).unwrap()
    }

    #[test]
    fn keeps_out_what_git_ignores() {
        let t = tree(&[
            (".gitignore", "*.log\n/build\ndist/\n!keep.log\n# note\n\ntmp*\ncache/**\n"),
            ("a.log", "x"),
            ("keep.log", "x"),
            ("build/out.js", "x"),
            ("src/build/inner.js", "x"),
            ("dist/x.js", "x"),
            ("src/dist/y.js", "x"),
            ("src/main.go", "x"),
            ("src/tmpfile", "x"),
            ("cache/a/b.txt", "x"),
            ("lib/.gitignore", "secret.txt\n!*.keep\n"),
            ("lib/secret.txt", "x"),
            ("lib/code.js", "x"),
            ("other/secret.txt", "x"),
            ("node_modules/x/y.js", "x"),
            ("web/node_modules/z.js", "x"),
            (".git/HEAD", "x"),
            (".serve/project.json", "x"),
            (".env", "SECRET=1"),
            (".env.local", "SECRET=2"),
            ("config/.env.example", "A=1"),
        ]);
        let f = of(t.path());
        assert_eq!(files(&f), [".gitignore", "keep.log", "lib/.gitignore", "lib/code.js", "other/secret.txt", "src/build/inner.js", "src/main.go"]);
        assert_eq!(
            (f.skipped_env.as_slice(), f.rules.as_slice()),
            (&[".env".to_owned(), ".env.local".into(), "config/.env.example".into()][..], &[".gitignore (2 files)".to_owned()][..])
        );
        let all = scan(t.path(), Options { include_env: true, ..Options::default() }).unwrap();
        assert!(files(&all).contains(&".env") && all.skipped_env.is_empty());
    }

    #[test]
    fn a_dockerignore_brings_back() {
        let t = tree(&[
            (".dockerignore", "*\n!src\n!package.json\n!docs/**/*.md\nDockerfile\n"),
            ("Dockerfile", "FROM scratch"),
            ("package.json", "{}"),
            ("README.md", "x"),
            ("src/index.js", "x"),
            ("src/deep/a.js", "x"),
            ("docs/guide/one.md", "x"),
            ("docs/guide/img.png", "x"),
            (".serveignore", "src/deep\n"),
        ]);
        assert_eq!(files(&of(t.path())), [".dockerignore", "Dockerfile", "docs/guide/one.md", "package.json", "src/index.js"]);
    }

    #[test]
    fn a_dockerignore_never_brings_back_what_git_ignores() {
        let t = tree(&[
            (".gitignore", "*.pem\nsecret/\n"),
            (".dockerignore", "*\n!src\n!package.json\n!secret\n"),
            ("package.json", "{}"),
            ("src/index.js", "x"),
            ("src/key.pem", "KEY"),
            ("secret/a.txt", "s"),
            ("README.md", "x"),
        ]);
        assert_eq!(files(&of(t.path())), [".dockerignore", "package.json", "src/index.js"]);
        let t = tree(&[(".gitignore", "dist/\n"), (".serveignore", "tmp/\n"), (".dockerignore", "*.log\n"), ("dist/a.js", "x"), ("tmp/b", "x"), ("a.log", "x")]);
        assert_eq!(files(&of(t.path())), [".dockerignore", ".gitignore", ".serveignore", "dist/a.js"]);
    }

    #[test]
    fn a_serveignore_replaces_every_gitignore() {
        let t = tree(&[
            (".gitignore", "dist/\n*.log\n"),
            (".serveignore", "*.log\n"),
            ("web/.gitignore", "build/\n"),
            ("web/build/a.js", "x"),
            ("dist/app.js", "x"),
            ("debug.log", "x"),
        ]);
        let f = of(t.path());
        assert_eq!(files(&f), [".gitignore", ".serveignore", "dist/app.js", "web/.gitignore", "web/build/a.js"]);
        assert_eq!(f.rules, [".serveignore"]);
    }

    #[test]
    fn the_files_of_git_itself_count() {
        let t = tree(&[
            (".git/info/exclude", "secret.txt\n"),
            (".gitignore", "a.tmp\n"),
            ("sub/.gitignore", "b.tmp\n"),
            ("secret.txt", "x"),
            ("notes.swp", "x"),
            ("a.tmp", "x"),
            ("sub/b.tmp", "x"),
            ("main.go", "x"),
        ]);
        let own = tree(&[("ignore", "*.swp\n")]);
        let f = scan(t.path(), Options { global_excludes: Some(own.path().join("ignore")), ..Options::default() }).unwrap();
        assert_eq!(files(&f), [".gitignore", "main.go", "sub/.gitignore"]);
        assert_eq!(f.rules, ["global git ignore", ".git/info/exclude", ".gitignore (2 files)"]);
    }

    #[test]
    fn the_rules_above_a_folder_count() {
        let t = tree(&[
            (".gitignore", "*.pem\nsecrets.json\napps/web/local.key\ndist/\n"),
            ("apps/.gitignore", "/web/notes.txt\n"),
            ("apps/web/package.json", "{}"),
            ("apps/web/server.pem", "KEY"),
            ("apps/web/secrets.json", "{}"),
            ("apps/web/local.key", "k"),
            ("apps/web/notes.txt", "n"),
            ("apps/web/creds.txt", "c"),
            ("apps/web/index.js", "x"),
            ("apps/web/lib/.gitignore", "gen/\n"),
            ("apps/web/lib/gen/a.js", "x"),
            ("apps/web/lib/b.js", "x"),
            ("apps/web/dist/index.html", "x"),
            (".git/info/exclude", "creds.txt\n"),
        ]);
        assert_eq!(files(&of(&t.path().join("apps/web"))), ["index.js", "lib/.gitignore", "lib/b.js", "package.json"]);
    }

    #[test]
    fn a_worktree_has_its_excludes_elsewhere() {
        let t = tree(&[
            ("main/.git/info/exclude", "secret\n"),
            ("main/.git/worktrees/w/commondir", "../..\n"),
            ("w/.git", "gitdir: ../main/.git/worktrees/w\n"),
            ("w/secret", "x"),
            ("w/app.js", "x"),
        ]);
        assert_eq!(files(&of(&t.path().join("w"))), ["app.js"]);
    }

    #[test]
    fn says_which_rules_it_cannot_read() {
        let t = tree(&[
            (".gitignore", "\u{feff}secrets.json\nkey[[:digit:]].txt\nbad[[:nope:]]\nfoo**bar\n"),
            ("secrets.json", "{}"),
            ("key1.txt", "x"),
            ("keyA.txt", "x"),
            ("foo/x/bar", "x"),
            ("fooxbar", "x"),
            ("index.js", "x"),
        ]);
        let f = of(t.path());
        assert_eq!(files(&f), [".gitignore", "foo/x/bar", "index.js", "keyA.txt"]);
        assert_eq!(f.bad_rules, [".gitignore: bad[[:nope:]]"]);
        let t = tree(&[(".gitignore", "secrets.json\n"), (".dockerignore", "*.LOG\n"), ("Secrets.JSON", "{}"), ("a.log", "x")]);
        let f = scan(t.path(), Options { any_case: true, ..Options::default() }).unwrap();
        assert_eq!(files(&f), [".dockerignore", ".gitignore", "a.log"]);
    }

    #[cfg(unix)]
    #[test]
    fn links_stay_inside() {
        use std::os::unix::fs::symlink;
        let (out, t) = (tree(&[("passwd", "x")]), tree(&[("real/a.txt", "x"), ("other/b.txt", "x")]));
        let (root, outside) = (t.path(), out.path());
        for (to, at) in [
            (PathBuf::from("real/a.txt"), "rel.txt"),
            (root.join("real/a.txt"), "abs.txt"),
            (outside.join("passwd"), "out.txt"),
            (Path::new("../..").join(outside.file_name().unwrap()), "other/up"),
            (outside.into(), "outdir"),
            ("out.txt".into(), "chain.txt"),
            ("missing.txt".into(), "dangling.txt"),
        ] {
            symlink(to, root.join(at)).unwrap();
        }
        let f = of(root);
        let links: Vec<(&str, &What)> = f.entries.iter().filter(|e| matches!(e.what, What::Link(_))).map(|e| (e.path.as_str(), &e.what)).collect();
        let link = |to: &str| What::Link(to.into());
        assert_eq!(links, [("abs.txt", &link("real/a.txt")), ("dangling.txt", &link("missing.txt")), ("rel.txt", &link("real/a.txt"))]);
        assert_eq!(f.skipped_links, ["chain.txt", "other/up", "out.txt", "outdir"]);
    }

    #[cfg(unix)]
    #[test]
    fn leaves_out_what_it_cannot_read() {
        use std::os::unix::fs::PermissionsExt;
        let t = tree(&[("ok.txt", "x"), ("locked.txt", "x"), ("closed/in.txt", "x")]);
        let set = |name: &str, mode| fs::set_permissions(t.path().join(name), fs::Permissions::from_mode(mode)).unwrap();
        set("locked.txt", 0);
        set("closed", 0);
        // Root reads all.
        if File::open(t.path().join("locked.txt")).is_err() {
            let f = of(t.path());
            assert_eq!((files(&f), f.unreadable.as_slice()), (vec!["ok.txt"], &["closed/".to_owned(), "locked.txt".into()][..]));
        }
        set("closed", 0o755);
    }

    #[test]
    fn packs_what_it_found() {
        let t = tree(&[("app/main.sh", "#!/bin/sh\necho hi\n"), ("README.md", "hello"), (&format!("{}/deep.txt", "long".repeat(40)), "x")]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(t.path().join("app/main.sh"), fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("README.md", t.path().join("link.md")).unwrap();
        }
        let f = of(t.path());
        // One that shrank since, and one that grew.
        fs::write(t.path().join("README.md"), "he").unwrap();
        fs::write(t.path().join("app/main.sh"), "#!/bin/sh\necho hi\nmore").unwrap();
        let (file, size) = f.archive(&|| false).unwrap();
        assert!(size > 0);
        let mut got = BTreeMap::new();
        for e in tar::Archive::new(GzDecoder::new(file.reopen().unwrap())).entries().unwrap() {
            let mut e = e.unwrap();
            let mut text = String::new();
            e.read_to_string(&mut text).unwrap();
            got.insert(e.path().unwrap().to_string_lossy().into_owned(), (e.header().mode().unwrap(), text));
        }
        assert_eq!(got["README.md"].1, "he\0\0\0");
        assert_eq!(got["app/main.sh"], (if cfg!(unix) { 0o755 } else { 0o644 }, "#!/bin/sh\necho hi\n".into()));
        assert!(got.contains_key("app/") && got.keys().any(|k| k.ends_with("deep.txt") && k.len() > 160));
        let path = file.path().to_owned();
        drop(file);
        assert!(!path.exists() && f.archive(&|| true).is_err());
    }

    #[test]
    fn knows_names() {
        for (name, is) in
            [(".env", true), (".env.local", true), (".env-prod", true), (".envrc", true), ("prod.env", true), (".ENV", true), ("env.js", false), (".environment", false)]
        {
            assert_eq!(is_env_file(name), is, "{name}");
        }
        assert!(!is_project(tree(&[("notes.txt", "x")]).path()) && is_project(tree(&[("go.mod", "x")]).path()) && is_project(tree(&[("App.csproj", "")]).path()));
        assert_eq!([mode_by_start(&mut &b"#!/bin/sh"[..]), mode_by_start(&mut &b"x"[..])], [0o755, 0o644]);
        assert_eq!(relative(Path::new("/a/b"), Path::new("/a/c/d")), "../c/d");
    }

    #[test]
    fn says_what_is_big() {
        let t = tree(&[("big/a.bin", &"x".repeat(3000)), ("big/b/c.bin", &"x".repeat(2000)), ("small/a", "x"), ("top.txt", &"x".repeat(100))]);
        let f = of(t.path());
        assert_eq!((f.largest(2), f.size, f.count), (vec![("big/".into(), 5000), ("top.txt".into(), 100)], 5101, 4));
    }
}
