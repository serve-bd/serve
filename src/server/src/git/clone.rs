//! Getting a repository. It runs git itself.

use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{Context, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use reqwest::{Method, header::HeaderMap};
use serde_json::{Value, json};
use tokio::{fs, process::Command, sync::mpsc};
use url::Url;

use super::{Login, github, origin, token};
use crate::{
    App,
    common::{
        net,
        retry::{passes, retry},
        settings,
    },
    machine::{Options, Process},
};

/// Lines for a deployment's log.
pub type Lines = mpsc::Sender<String>;

/// owner/repository means GitHub.
pub fn address(repository: &str) -> String {
    static SHORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").expect("the pattern is valid"));
    let v = repository.trim();
    if SHORT.is_match(v) { format!("https://github.com/{v}.git") } else { v.to_owned() }
}

/// user@host:path, git's own form of an SSH address. Its host.
fn ssh_host(url: &str) -> Option<&str> {
    static SCP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+@([A-Za-z0-9_.-]+):[^\s:][^\s]*$").expect("the pattern is valid"));
    Some(SCP.captures(url)?.get(1)?.as_str())
}

/// Why git may not get this address: it would take it for an option, a local folder or a program to run.
pub fn problem(url: &str) -> Option<&'static str> {
    let v = url.trim();
    if v.is_empty() {
        return Some("Enter a repository.");
    }
    if v.starts_with('-') || v.contains(char::is_whitespace) {
        return Some("Enter a repository address like https://github.com/owner/repo.");
    }
    let lower = v.to_lowercase();
    let rest = ["https://", "http://", "ssh://"].iter().find_map(|s| lower.strip_prefix(s));
    let whole = rest.and_then(|r| r.split_once('/')).is_some_and(|(host, path)| !host.is_empty() && !path.is_empty());
    if whole || ssh_host(v).is_some() { None } else { Some("Use an https:// or ssh address for the repository.") }
}

/// What git gets to reach a repository.
struct Access {
    /// To show.
    url: String,
    clone_url: String,
    env: BTreeMap<String, String>,
    /// What no log may show.
    hide: Vec<String>,
    /// Only servers on the internet: the clone runs beside Serve.
    public_only: bool,
    /// Holds an SSH key while git runs.
    _key: Option<Folder>,
}

/// A folder that is removed with its value.
struct Folder(PathBuf);

impl Folder {
    async fn new(name: &str) -> anyhow::Result<Self> {
        let path = std::env::temp_dir().join(format!("serve-{name}-{}", crate::common::ids::new_id()));
        fs::create_dir(&path).await?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One `git -c key=value`, given where no list of processes shows it.
fn configure(env: &mut BTreeMap<String, String>, key: &str, value: &str) {
    let n: usize = env.get("GIT_CONFIG_COUNT").and_then(|n| n.parse().ok()).unwrap_or(0);
    env.insert(format!("GIT_CONFIG_KEY_{n}"), key.into());
    env.insert(format!("GIT_CONFIG_VALUE_{n}"), value.into());
    env.insert("GIT_CONFIG_COUNT".into(), (n + 1).to_string());
}

/// How git sends a token. Data Center wants a person's name with one, and takes any as a Bearer.
fn authorization(provider: &str, token: &str) -> String {
    let user = match provider {
        "github" | "github-app" => "x-access-token",
        "bitbucket" => "x-token-auth",
        "bitbucket-dc" => return format!("Bearer {token}"),
        _ => "oauth2",
    };
    format!("Basic {}", STANDARD.encode(format!("{user}:{token}")))
}

/// A token goes to the login's own server only: whoever may write the address of a repository could otherwise
/// have it sent to a server of theirs.
pub fn check_host(login: &Login, url: &str) -> anyhow::Result<()> {
    let own = login.origin();
    if own.is_some() && origin(url) == own {
        return Ok(());
    }
    let place = own.and_then(|o| Url::parse(&o).ok()).and_then(|u| u.host_str().map(|h| u.port().map_or_else(|| h.to_owned(), |p| format!("{h}:{p}"))));
    bail!("This git connection is for {}, not for this repository. Choose a connection of the repository's own server.", place.as_deref().unwrap_or("another server"))
}

async fn access(app: &App, source: &Value, organization_id: Option<&str>) -> anyhow::Result<Access> {
    let url = address(source["repository"].as_str().unwrap_or_default());
    if let Some(why) = problem(&url) {
        bail!(why);
    }
    let ssh = "ssh -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR";
    let mut env: BTreeMap<String, String> = [
        ("GIT_TERMINAL_PROMPT", "0"),
        // Nothing that runs a program or reads this machine's files.
        ("GIT_ALLOW_PROTOCOL", "http:https:ssh:git"),
        ("GIT_PROTOCOL_FROM_USER", "0"),
        ("GIT_SSH_COMMAND", ssh),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .into();
    let (mut hide, mut key) = (Vec::new(), None);
    if let Some(id) = source["credentialId"].as_str().filter(|i| !i.is_empty()) {
        let login =
            Login::find(app, id).await?.filter(|l| organization_id.is_none_or(|o| o == l.organization_id)).context("The git credential for this service no longer exists.")?;
        let secret = if login.provider == "github-app" { github::token(app, &login).await? } else { token(app, &login, false).await? };
        hide.push(secret.clone());
        if login.provider == "ssh" || ssh_host(&url).is_some() || url.starts_with("ssh://") {
            let folder = Folder::new("key").await?;
            let file = folder.0.join("key");
            fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file).await?;
            fs::write(&file, format!("{}\n", secret.trim())).await?;
            env.insert("GIT_SSH_COMMAND".into(), format!("ssh -i {} -o IdentitiesOnly=yes{}", file.display(), &ssh[3..]));
            key = Some(folder);
        } else {
            check_host(&login, &url)?;
            let value = authorization(&login.provider, &secret);
            let place = origin(&url).unwrap_or_default();
            configure(&mut env, &format!("http.{place}/.extraHeader"), &format!("Authorization: {value}"));
            hide.extend(value.split_once(' ').map(|(_, v)| v.to_owned()));
        }
    }
    let public_only = match organization_id {
        Some(id) => settings::root_organization(&app.db).await?.as_deref() != Some(id),
        None => false,
    };
    let mut clone_url = url.clone();
    if public_only {
        pin(&url, &mut env).await?;
        // A redirect leads to a host nobody checked.
        configure(&mut env, "http.followRedirects", "false");
        clone_url = moved(&url, &env).await;
    }
    Ok(Access { url, clone_url, env, hide, public_only, _key: key })
}

/// The addresses of a repository's server, as looked up now.
async fn server_of(url: &str) -> (Option<String>, Vec<std::net::IpAddr>) {
    let host = ssh_host(url).map(str::to_owned).or_else(|| Url::parse(url).ok()?.host_str().map(|h| h.trim_matches(['[', ']']).to_owned()));
    let found = match &host {
        Some(h) => net::addresses(h).await.unwrap_or_default(),
        None => Vec::new(),
    };
    (host, found)
}

/// Whether a repository's server is on the internet.
pub async fn is_public(url: &str) -> bool {
    let (_, found) = server_of(url).await;
    !found.is_empty() && !found.iter().any(|ip| net::is_private(*ip))
}

/// Checks a host when git is about to connect, not only when its address was saved. Over HTTP git connects to
/// the address checked here, so the name cannot lead elsewhere a moment later.
async fn pin(url: &str, env: &mut BTreeMap<String, String>) -> anyhow::Result<()> {
    let parsed = if ssh_host(url).is_some() { None } else { Url::parse(url).ok() };
    let (host, found) = server_of(url).await;
    let Some(address) = found.first().filter(|_| !found.iter().any(|ip| net::is_private(*ip))) else {
        bail!("That git server is on a private network or does not resolve.");
    };
    if let (Some(url), Some(host)) = (parsed.filter(|u| matches!(u.scheme(), "http" | "https")), host) {
        let address = if address.is_ipv6() { format!("[{address}]") } else { address.to_string() };
        configure(env, "http.curloptResolve", &format!("{host}:{}:{address}", url.port_or_known_default().unwrap_or(443)));
    }
    Ok(())
}

/// Where a repository that was renamed is now, when git may not follow redirects itself. Only a move on the
/// same server is taken: that host was checked.
async fn moved(url: &str, env: &BTreeMap<String, String>) -> String {
    let start = url.trim_end_matches('/');
    let Some(place) = origin(start).filter(|_| start.starts_with("http")) else { return url.to_owned() };
    let mut headers = HeaderMap::new();
    headers.insert("user-agent", "git/serve".parse().expect("a plain name"));
    let wanted = format!("http.{place}/.extraHeader");
    if let Some((key, _)) = env.iter().find(|(_, v)| **v == wanted)
        && let Some(value) = env.get(&key.replace("_KEY_", "_VALUE_")).and_then(|v| v.strip_prefix("Authorization: "))
        && let Ok(value) = value.parse()
    {
        headers.insert("authorization", value);
    }
    let mut now = start.to_owned();
    for _ in 0..5 {
        let asked = net::ask(Method::GET, &format!("{now}/info/refs?service=git-upload-pack"), headers.clone(), None, std::time::Duration::from_secs(10), 256 * 1024).await;
        let Ok((status, answer, _)) = asked else { break };
        let next = answer.get("location").filter(|_| status.is_redirection()).and_then(|l| Url::parse(&now).ok()?.join(l.to_str().ok()?).ok());
        let Some(path) = next.filter(|n| origin(n.as_str()).as_ref() == Some(&place)).and_then(|n| n.path().strip_suffix("/info/refs").map(str::to_owned)) else { break };
        now = format!("{place}{path}");
    }
    if now == start { url.to_owned() } else { now }
}

/* Running git */

/// Git on one checkout. `own`: its files are outside of the folder, where no container can write.
struct Git<'a> {
    base: Vec<String>,
    dir: &'a Path,
    access: &'a Access,
    lines: &'a Lines,
}

fn hidden(text: &str, hide: &[String]) -> String {
    hide.iter().filter(|h| h.len() > 3).fold(text.to_owned(), |t, h| t.replace(h.as_str(), "***"))
}

/// Runs git; what it wrote. Its lines go to the log, without secrets.
async fn git(args: &[&str], dir: &Path, access: Option<&Access>, lines: Option<&Lines>) -> anyhow::Result<String> {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir);
    if let Some(a) = access {
        command.envs(&a.env);
    }
    let (sender, mut waiting) = mpsc::channel::<String>(100);
    let options = Options { lines: lines.map(|_| sender), keep: 64_000_000, ..Options::default() };
    let process: Process = crate::machine::spawn(&mut command).context("Could not start git")?;
    let hide = access.map(|a| a.hide.as_slice()).unwrap_or_default();
    let tell = async {
        while let Some(line) = waiting.recv().await {
            if let Some(lines) = lines {
                let _ = lines.send(hidden(&line, hide)).await;
            }
        }
    };
    let (out, ()) = tokio::join!(process.run(options), tell);
    if out.code == 0 {
        return Ok(out.stdout);
    }
    let said = if out.stderr.trim().is_empty() { out.stdout } else { out.stderr };
    let last: Vec<&str> = said.trim().lines().rev().take(8).collect();
    bail!("git {} failed: {}", args.iter().find(|a| !a.starts_with('-')).unwrap_or(&""), hidden(&last.into_iter().rev().collect::<Vec<_>>().join("\n"), hide))
}

impl Git<'_> {
    async fn run(&self, args: &[&str], say: bool) -> anyhow::Result<String> {
        let all: Vec<&str> = self.base.iter().map(String::as_str).chain(args.iter().copied()).collect();
        git(&all, self.dir, Some(self.access), say.then_some(self.lines)).await
    }

    async fn say(&self, line: impl Into<String>) {
        let _ = self.lines.send(line.into()).await;
    }

    /// The folders of its submodules.
    async fn submodules(&self) -> anyhow::Result<Vec<String>> {
        let list = self.run(&["ls-files", "--stage", "-z"], false).await?;
        Ok(list.split('\0').filter_map(|e| e.split_once('\t')).filter(|(meta, file)| meta.starts_with("160000 ") && !file.is_empty()).map(|(_, f)| f.to_owned()).collect())
    }

    /// Files kept in Git LFS. Without this a build gets small text files in their place. For Root only: the LFS
    /// server says where to download from, and that may be anywhere.
    async fn large_files(&self) -> anyhow::Result<()> {
        let list = self.run(&["ls-files", "-z", "--", ":(glob)**/.gitattributes"], false).await.unwrap_or_default();
        let mut uses = false;
        for file in list.split('\0').filter(|f| !f.is_empty()) {
            uses |= fs::read_to_string(self.dir.join(file)).await.is_ok_and(|t| t.contains("filter=lfs"));
        }
        if !uses {
            return Ok(());
        }
        if self.access.public_only {
            self.say("This repository keeps files in Git LFS. Only services of the Root organization fetch them: the build gets the small pointer files.").await;
            return Ok(());
        }
        if git(&["lfs", "version"], self.dir, None, None).await.is_err() {
            self.say("Warning: this repository keeps files in Git LFS, and Git LFS is not installed on this server. The build gets the small pointer files.").await;
            return Ok(());
        }
        self.say("Fetching Git LFS files").await;
        let filter = ["process=git-lfs filter-process", "smudge=git-lfs smudge -- %f", "clean=git-lfs clean -- %f", "required=true"].map(|f| format!("filter.lfs.{f}"));
        let args: Vec<&str> = filter.iter().flat_map(|f| ["-c", f.as_str()]).chain(["lfs", "pull"]).collect();
        self.run(&args, true).await.map(drop)
    }
}

/// Submodules where only public servers are allowed. A repository can name any host in them, so each is
/// checked like the repository itself, one level at a time: what is inside one is known once it is there.
async fn public_submodules(git: Git<'_>, access: &Access, lines: &Lines, depth: usize) -> anyhow::Result<()> {
    if depth > 8 {
        bail!("Submodules are nested too deeply.");
    }
    if !fs::try_exists(git.dir.join(".gitmodules")).await.unwrap_or(false) {
        return Ok(());
    }
    git.run(&["submodule", "--quiet", "init"], true).await?;
    git.run(&["submodule", "--quiet", "sync"], true).await?;
    let config = git.run(&["config", "--get-regexp", r"^submodule\..*\.url$"], false).await.unwrap_or_default();
    let mut next = Access { url: access.url.clone(), clone_url: String::new(), env: access.env.clone(), hide: access.hide.clone(), public_only: true, _key: None };
    for (key, url) in config.lines().filter_map(|l| l.split_once(' ')) {
        let (url, name) = (url.trim(), key.trim_start_matches("submodule.").trim_end_matches(".url"));
        if let Some(why) = problem(url) {
            bail!("Submodule {name}: {why}");
        }
        pin(url, &mut next.env).await.with_context(|| format!("Submodule {name}"))?;
        let now = moved(url, &next.env).await;
        if now != url {
            git.run(&["config", key, &now], false).await?;
        }
    }
    let (dir, base) = (git.dir, git.base);
    let git = Git { base, dir, access: &next, lines };
    git.run(&["submodule", "--quiet", "update", "--depth", "1"], true).await?;
    for file in git.submodules().await? {
        let inside = dir.join(&file);
        if fs::try_exists(inside.join(".git")).await.unwrap_or(false) {
            let base = ["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"].map(str::to_owned).into();
            Box::pin(public_submodules(Git { base, dir: &inside, access: &next, lines }, &next, lines, depth + 1)).await?;
        }
    }
    Ok(())
}

/* What a deployment asks for */

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Checkout {
    pub sha: String,
    pub author: String,
    pub message: String,
    /// What git tracks; only for a folder that is kept.
    pub files: Vec<String>,
}

pub struct Wanted<'a> {
    pub source: &'a Value,
    /// Whose service it is; None for Serve's own work.
    pub organization_id: Option<&'a str>,
    pub submodules: bool,
}

async fn read(git: &Git<'_>) -> anyhow::Result<Checkout> {
    let out = git.run(&["log", "-1", "--format=%H%x1f%an%x1f%s"], false).await?;
    let mut parts = out.trim().split('\u{1f}').map(str::to_owned);
    let mut next = || parts.next().unwrap_or_default();
    let found = Checkout { sha: next(), author: next(), message: next(), files: Vec::new() };
    git.say(format!("Checked out {} — {}", found.sha.chars().take(7).collect::<String>(), found.message)).await;
    Ok(found)
}

fn branch(source: &Value) -> &str {
    source["branch"].as_str().filter(|b| !b.is_empty()).unwrap_or("main")
}

/// Clones a repository's newest commit into a folder that is made anew.
pub async fn clone(app: &App, w: &Wanted<'_>, dir: &Path, lines: &Lines) -> anyhow::Result<Checkout> {
    let parent = dir.parent().context("The folder has a parent")?;
    fs::create_dir_all(parent).await?;
    let branch = branch(w.source);
    // The retry's own lines wait here until it is done with the attempt.
    let (told, mut waiting) = mpsc::unbounded_channel::<String>();
    let forward = async {
        while let Some(line) = waiting.recv().await {
            let _ = lines.send(line).await;
        }
    };
    let work = async {
        let done = retry("Cloning", &[3, 10], &mut |l| drop(told.send(l)), || {
            Box::pin(async move {
                if fs::try_exists(dir).await? {
                    fs::remove_dir_all(dir).await?;
                }
                let access = access(app, w.source, w.organization_id).await?;
                let _ = lines.send(format!("Cloning {} (branch {branch})", access.url)).await;
                let place = dir.to_string_lossy();
                let mut args = vec!["clone", "--depth", "1", "--branch", branch, "--single-branch"];
                if w.submodules && !access.public_only {
                    args.extend(["--recurse-submodules", "--shallow-submodules"]);
                }
                args.extend(["--", &access.clone_url, &place]);
                git(&args, parent, Some(&access), Some(lines)).await?;
                let here = || Git { base: Vec::new(), dir, access: &access, lines };
                if w.submodules && access.public_only {
                    public_submodules(here(), &access, lines, 0).await?;
                }
                here().large_files().await?;
                read(&here()).await
            })
        })
        .await;
        drop(told);
        done
    };
    tokio::join!(work, forward).0
}

/// Brings a folder to the newest commit without deleting it: files the repository does not track (the data of
/// mounts beside them) stay. Git's own files are in `<dir>.git`: containers write in the folder, and git must
/// never read settings they could put there. `commit`: this one instead of the branch's newest.
pub async fn update(app: &App, w: &Wanted<'_>, dir: &Path, commit: Option<&str>, lines: &Lines) -> anyhow::Result<Checkout> {
    let own = PathBuf::from(format!("{}.git", dir.display()));
    fs::create_dir_all(dir).await?;
    remove(&dir.join(".git")).await?;
    remove_locks(&own).await;
    let access = access(app, w.source, w.organization_id).await?;
    let base: Vec<String> =
        ["--git-dir", &own.to_string_lossy(), "--work-tree", &dir.to_string_lossy(), "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "-c", "safe.directory=*"]
            .map(str::to_owned)
            .into();
    let here = || Git { base: base.clone(), dir, access: &access, lines };
    let branch = branch(w.source);
    let bring = async || {
        let git = here();
        if !fs::try_exists(own.join("HEAD")).await? {
            git.run(&["init", "--quiet"], false).await?;
        }
        git.run(&["config", "remote.origin.url", &access.clone_url], false).await?;
        git.run(&["fetch", "--depth", "1", "--no-tags", "--", &access.clone_url, commit.unwrap_or(branch)], true).await?;
        git.run(&["reset", "--quiet", "--hard", "FETCH_HEAD"], true).await?;
        if w.submodules {
            // Their folders are made anew: a container could have put settings for git in one.
            let real = fs::canonicalize(dir).await?;
            for file in git.submodules().await? {
                let target = dir.join(&file);
                let above = fs::canonicalize(target.parent().unwrap_or(dir)).await.ok().filter(|p| p.starts_with(&real));
                let above = above.with_context(|| format!("Submodule path {file} leads outside the repository."))?;
                remove(&above.join(target.file_name().context("A submodule has a name")?)).await?;
            }
            if access.public_only {
                public_submodules(here(), &access, lines, 0).await?;
            } else {
                git.run(&["submodule", "sync", "--quiet", "--recursive"], true).await?;
                git.run(&["submodule", "update", "--init", "--recursive", "--depth", "1"], true).await?;
            }
        }
        git.large_files().await
    };
    let what = commit.map_or_else(|| format!("branch {branch}"), |c| format!("commit {}", c.chars().take(7).collect::<String>()));
    here().say(format!("Fetching {} ({what})", access.url)).await;
    let mut done = bring().await;
    for wait in [3, 10] {
        match &done {
            Err(e) if passes(e) => here().say(format!("Fetching failed ({}). Trying again in {wait}s.", format!("{e:#}").lines().next().unwrap_or_default())).await,
            _ => break,
        }
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        done = bring().await;
    }
    if let Err(e) = done {
        static FINAL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new("(?i)could not read|authentication failed|not found|couldn't find remote ref|could not resolve host|unable to access|private network|not our ref")
                .expect("the pattern is valid")
        });
        if FINAL.is_match(&format!("{e:#}")) {
            return Err(e);
        }
        here().say(format!("Git update failed ({e:#}); fetching again into a new git directory")).await;
        remove(&own).await?;
        bring().await?;
    }
    let mut args = vec!["ls-files", "-z"];
    if w.submodules {
        args.push("--recurse-submodules");
    }
    let files = here().run(&args, false).await?.split('\0').filter(|f| !f.is_empty()).map(str::to_owned).collect();
    let found = Checkout { files, ..read(&here()).await? };
    if let Some(wanted) = commit.filter(|c| *c != found.sha) {
        bail!("Checked out {} instead of commit {wanted}.", found.sha);
    }
    Ok(found)
}

/// Removes a file, a link or a folder; nothing there is fine.
async fn remove(path: &Path) -> anyhow::Result<()> {
    let gone = match fs::symlink_metadata(path).await {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path).await,
        Ok(_) => fs::remove_file(path).await,
        Err(_) => Ok(()),
    };
    gone.with_context(|| format!("Could not remove {}", path.display()))
}

/// Locks a git that was stopped left behind.
async fn remove_locks(dir: &Path) {
    let mut open = vec![dir.to_owned()];
    while let Some(dir) = open.pop() {
        let Ok(mut list) = fs::read_dir(&dir).await else { continue };
        while let Ok(Some(e)) = list.next_entry().await {
            let path = e.path();
            match e.file_type().await {
                Ok(t) if t.is_dir() => open.push(path),
                Ok(_) if path.extension().is_some_and(|x| x == "lock") => drop(fs::remove_file(&path).await),
                _ => {}
            }
        }
    }
}

/// What a copy of an older checkout loses before the new files are put over it: files that are no longer
/// tracked, and folders that are files now.
pub fn stale(before: &[String], now: &[String]) -> Vec<String> {
    let there: HashSet<&str> = now.iter().map(String::as_str).collect();
    let folders: HashSet<&str> = before.iter().flat_map(|f| f.match_indices('/').map(|(i, _)| &f[..i])).collect();
    let gone = before.iter().filter(|f| !there.contains(f.as_str()));
    gone.chain(now.iter().filter(|f| folders.contains(f.as_str()))).cloned().collect()
}

/// The branches of a repository. It also shows whether Serve can reach it.
pub async fn branches(app: &App, repository: &str, credential_id: Option<&str>, organization_id: &str) -> anyhow::Result<Vec<String>> {
    let access = access(app, &json!({ "repository": repository, "credentialId": credential_id }), Some(organization_id)).await?;
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), git(&["ls-remote", "--heads", "--", &access.clone_url], &std::env::temp_dir(), Some(&access), None))
        .await
        .context("The git server did not answer in time.")??;
    Ok(out.lines().filter_map(|l| l.split_once("refs/heads/")).map(|(_, b)| b.to_owned()).collect())
}

/* Logins that are gone */

/// The organization's logins for the server of a repository: a GitHub App first, then the newest.
pub async fn logins_for(app: &App, organization_id: &str, repository: &str) -> sqlx::Result<Vec<Login>> {
    let url = address(repository);
    let ssh = ssh_host(&url).is_some() || url.starts_with("ssh://");
    let place = origin(&url);
    let all: Vec<Login> = sqlx::query_as(
        "select id, organization_id, oauth_app_id, name, provider, secret, base_url from git_credential where organization_id = $1 order by provider <> 'github-app', created_at desc",
    )
    .bind(organization_id)
    .fetch_all(&app.db)
    .await?;
    Ok(all.into_iter().filter(|l| if ssh { l.provider == "ssh" } else { l.provider != "ssh" && place.is_some() && l.origin() == place }).collect())
}

/// Before a clone: a service whose login was removed takes another one for the same server, which is saved.
pub async fn mend_login(app: &App, service_id: &str, source: &mut Value, organization_id: &str, lines: &Lines) -> anyhow::Result<()> {
    let Some(id) = source["credentialId"].as_str().filter(|i| !i.is_empty() && source["type"] == "git") else { return Ok(()) };
    if Login::of(app, id, organization_id).await?.is_some() {
        return Ok(());
    }
    let other = logins_for(app, organization_id, source["repository"].as_str().unwrap_or_default()).await?.into_iter().next();
    let other = other.context("The git login this service used was removed, and no other login fits this repository. Choose one in Settings → Source.")?;
    source["credentialId"] = json!(other.id);
    sqlx::query("update service set source = source || jsonb_build_object('credentialId', $2::text) where id = $1").bind(service_id).bind(&other.id).execute(&app.db).await?;
    let _ = lines.send(format!("The git login this service used was removed: using {} instead (saved on the service).", other.name)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(address(" a/b "), "https://github.com/a/b.git");
        for good in ["https://x.test/a", "ssh://git@x.test/a", "git@x.test:a/b.git"] {
            assert_eq!(problem(good), None, "{good}");
        }
        for bad in ["", "-u x", "--upload-pack=x", "ext::sh -c x", "file:///etc", "/etc", "https://x.test", "git@x.test::x", "https://a b/c"] {
            assert!(problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn stale_files() {
        let list = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(stale(&list(&["a", "b/c", "d/e/f"]), &list(&["a", "b", "g"])), ["b/c", "d/e/f", "b"]);
    }

    fn login(provider: &str, base: Option<&str>) -> Login {
        Login {
            id: "l".into(),
            organization_id: "o".into(),
            oauth_app_id: None,
            name: "l".into(),
            provider: provider.into(),
            secret: String::new(),
            base_url: base.map(str::to_owned),
        }
    }

    #[test]
    fn tokens_stay_at_home() {
        check_host(&login("github", None), "https://github.com/a/b").unwrap();
        check_host(&login("gitea", Some("https://git.test:8443/x")), "https://git.test:8443/x/a/b").unwrap();
        for (l, url) in [
            (login("github", None), "https://github.com.evil.test/a/b"),
            (login("gitea", Some("https://git.test")), "http://git.test/a/b"),
            (login("bitbucket-dc", None), "https://x.test/a"),
        ] {
            assert!(check_host(&l, url).is_err(), "{url}");
        }
    }

    /// A real git server is a folder here: file:// is refused outside of tests.
    #[tokio::test]
    async fn checkouts() {
        let place = Folder::new("test").await.unwrap();
        let (from, own, dir) = (place.0.join("from"), place.0.join("work.git"), place.0.join("work"));
        fs::create_dir_all(&from).await.unwrap();
        let sh = async |script: &str| {
            let done = Command::new("sh").arg("-ec").arg(script).current_dir(&from).output().await.unwrap();
            assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        };
        sh("git init -qb main; git config user.name T; git config user.email t@t; mkdir a; echo 1 > a/x; echo 1 > y; git add .; git commit -qm 'first — one'").await;
        let (lines, mut told) = mpsc::channel(1000);
        let mut access = Access { url: "x".into(), clone_url: from.display().to_string(), env: BTreeMap::new(), hide: vec!["first".into()], public_only: false, _key: None };
        configure(&mut access.env, "protocol.file.allow", "always");
        fs::create_dir_all(&dir).await.unwrap();
        let base = ["--git-dir", &own.to_string_lossy(), "--work-tree", &dir.to_string_lossy()].map(str::to_owned).into();
        let git = Git { base, dir: &dir, access: &access, lines: &lines };
        git.run(&["init", "--quiet"], false).await.unwrap();
        git.run(&["fetch", "--depth", "1", "--", &access.clone_url, "main"], true).await.unwrap();
        git.run(&["reset", "--quiet", "--hard", "FETCH_HEAD"], true).await.unwrap();
        let found = read(&git).await.unwrap();
        assert_eq!((found.sha.len(), found.author.as_str(), found.message.as_str()), (40, "T", "first — one"));
        assert!(fs::try_exists(dir.join("a/x")).await.unwrap());
        let failed = git.run(&["checkout", "first"], true).await.unwrap_err().to_string();
        assert!(failed.contains("***") && !failed.contains("first"), "{failed}");
        drop(lines);
        assert!(told.recv().await.is_some());
    }
}
