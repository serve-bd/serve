//! The files of servers and of services' containers. A small helper container does the work, in the
//! same way here and on other servers: one of a server has its "/" at /host, and one of a container shares its processes
//! and so reads what the container sees, its volumes too, at /proc/1/root. A helper ends after ten minutes without work.

pub mod http;

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use bollard::{
    models::{ContainerCreateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum},
    query_parameters::CreateContainerOptionsBuilder,
};
use icu_collator::{
    Collator, CollatorBorrowed,
    options::{CollatorOptions, Strength},
    preferences::CollationNumericOrdering,
};
use serde::Serialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy},
    sync::Mutex as AsyncMutex,
};

use crate::{
    access::{permissions::Permission, session::Member},
    common::{
        activity::{self, Entry},
        crypto::sha256_hex_of,
    },
    dashboard::Service,
    docker::{
        self,
        console::{self, HOST_SHELL},
        label,
    },
    machine::{Machine, Process, Reader, Row, sh},
};

const SCRIPT: &str = include_str!("../../data/files/files.sh");
const IMAGE: &str = "alpine:3.22.6";
const KEEP_ALIVE: &str = "touch /tmp/alive; while sleep 20; do [ $(( $(date +%s) - $(stat -c %Y /tmp/alive) )) -lt 600 ] || exit 0; done";
/// How long a helper that was seen running is not looked at again: each look is a way to the server and back.
const SEEN: Duration = Duration::from_secs(300);
/// Larger ones are downloaded, and not opened in the editor.
pub const MOST_TEXT: u64 = 2 << 20;

/// Why it did not work. The code is the script's own.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Failed {
    pub code: i32,
    pub message: String,
}

impl Failed {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    pub fn status(&self) -> u16 {
        match self.code {
            2 => 404,
            3 => 403,
            5 => 400,
            6 => 409,
            7 => 412,
            9 => 503,
            0 => 502,
            _ => 500,
        }
    }
}

/// The server, or the way there, did not answer.
impl From<anyhow::Error> for Failed {
    fn from(e: anyhow::Error) -> Self {
        Self::new(0, format!("Could not reach the files: {e:#}"))
    }
}

pub type Result<T> = std::result::Result<T, Failed>;

#[derive(Clone)]
enum Place {
    Host,
    Container(String),
}

/// Where the files are, and who changes them.
pub struct Target {
    app: crate::Shared,
    machine: Arc<Machine>,
    place: Place,
    /// "on hetzner", "in web": for messages.
    pub where_: String,
    user_id: String,
    of: Of,
}

enum Of {
    Server { id: String, organization_id: String },
    Service { id: String, project_id: String },
}

#[derive(Clone, Serialize)]
pub struct Mount {
    path: String,
    kind: &'static str,
    name: String,
}

/// A server's files are a root shell on it: for those who manage it.
pub async fn of_server(app: &crate::Shared, me: &Member, id: &str) -> Result<Target> {
    let row = Row::find(&app.db, id).await.map_err(anyhow::Error::from)?.ok_or_else(|| Failed::new(2, "Server not found."))?;
    if !row.managed_by(me) {
        return Err(Failed::new(3, "Only admins who manage this server can open its files."));
    }
    Ok(Target {
        machine: app.machine(id).await?,
        app: app.clone(),
        place: Place::Host,
        where_: format!("on {}", if row.is_local { "the host" } else { &row.name }),
        user_id: me.user.id.clone(),
        of: Of::Server { id: row.id, organization_id: me.org.id.clone() },
    })
}

/// A service's files are its console.
pub async fn of_service(app: &crate::Shared, me: &Member, s: &Service, container: Option<&str>, replica: Option<i64>) -> Result<Target> {
    if !me.can(Permission::ConsoleAccess) {
        return Err(Failed::new(3, "Your role cannot open the console, so it cannot open files either."));
    }
    if console::is_refused(s, me) {
        return Err(Failed::new(3, HOST_SHELL));
    }
    let t = console::pick(app, s, container, replica).await.map_err(|e| Failed::new(9, format!("{e:#}")))?;
    Ok(Target {
        machine: t.machine,
        app: app.clone(),
        place: Place::Container(t.id),
        where_: format!("in {}", s.name),
        user_id: me.user.id.clone(),
        of: Of::Service { id: s.id.clone(), project_id: s.project_id.clone() },
    })
}

impl Target {
    pub async fn log(&self, message: String) {
        let entry = match &self.of {
            Of::Server { id, organization_id } => {
                Entry { action: "server.files", target: Some(("server", id)), organization_id: Some(organization_id), message, user_id: Some(&self.user_id), ..Entry::default() }
            }
            Of::Service { id, project_id } => {
                Entry { action: "service.files", target: Some(("service", id)), project_id: Some(project_id), message, user_id: Some(&self.user_id), ..Entry::default() }
            }
        };
        activity::log(&self.app.db, entry).await;
    }

    /// A container's volumes, to mark them in lists. They do not change while it exists.
    pub async fn mounts(&self) -> Vec<Mount> {
        static KNOWN: LazyLock<Mutex<HashMap<String, Vec<Mount>>>> = LazyLock::new(Mutex::default);
        let Place::Container(id) = &self.place else { return Vec::new() };
        if let Some(all) = KNOWN.lock().expect("nothing panics while it is held").get(id) {
            return all.clone();
        }
        let Ok(info) = self.machine.docker.inspect_container(id, None).await else { return Vec::new() };
        let all: Vec<Mount> = info
            .mounts
            .into_iter()
            .flatten()
            .map(|m| {
                let kind = m.typ.map(|t| t.to_string()).unwrap_or_default();
                let (kind, name) = match kind.as_str() {
                    "volume" => ("volume", m.name),
                    "bind" => ("bind", m.source),
                    _ => ("other", m.source),
                };
                Mount { path: m.destination.unwrap_or_default(), kind, name: name.unwrap_or_default() }
            })
            .collect();
        let mut known = KNOWN.lock().expect("nothing panics while it is held");
        if known.len() > 500 {
            known.clear();
        }
        known.insert(id.clone(), all.clone());
        all
    }

    /* The helper */

    fn helper(&self) -> String {
        match &self.place {
            Place::Host => "serve-files-host".into(),
            Place::Container(id) => format!("serve-files-{}", &id[..12.min(id.len())]),
        }
    }

    async fn start_helper(&self) -> anyhow::Result<()> {
        match self.start_helper_with("/:/host:rslave").await {
            // A system without systemd may not hand on mounts: what is mounted later is then not seen until the helper starts again.
            Err(e) if matches!(self.place, Place::Host) && format!("{e:#}").contains("shared or slave mount") => self.start_helper_with("/:/host").await,
            done => done,
        }
    }

    async fn start_helper_with(&self, disk: &str) -> anyhow::Result<()> {
        let (d, name) = (&self.machine.docker, self.helper());
        if let Some(info) = docker::found(d.inspect_container(&name, None).await)? {
            if info.state.and_then(|s| s.running) == Some(true) {
                return Ok(());
            }
            docker::remove_now(d, &name).await?;
        }
        docker::need_image(d, IMAGE).await?;
        let (binds, pid_mode) = match &self.place {
            Place::Host => (Some(vec![disk.to_owned()]), None),
            Place::Container(id) => (None, Some(format!("container:{id}"))),
        };
        let body = ContainerCreateBody {
            image: Some(IMAGE.into()),
            cmd: Some(["sh", "-c", KEEP_ALIVE].map(str::to_owned).into()),
            labels: Some(HashMap::from([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), "files".to_owned())])),
            host_config: Some(HostConfig {
                binds,
                pid_mode,
                network_mode: Some("none".into()),
                auto_remove: Some(true),
                restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None }),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        match d.create_container(Some(CreateContainerOptionsBuilder::default().name(&name).build()), body).await {
            // Someone else made it in the same moment.
            Err(e) if docker::status(&e) == Some(409) => {}
            done => drop(done.map_err(|e| anyhow::anyhow!(docker::reason(&e)))?),
        }
        d.start_container(&name, None).await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))
    }

    async fn need_helper(&self, again: bool) -> anyhow::Result<()> {
        type Kept = HashMap<String, Arc<AsyncMutex<Option<Instant>>>>;
        static ALL: LazyLock<Mutex<Kept>> = LazyLock::new(Mutex::default);
        let key = format!("{}@{}", self.helper(), self.machine.row.id);
        let one = ALL.lock().expect("nothing panics while it is held").entry(key).or_default().clone();
        let mut seen = one.lock().await;
        if again || seen.is_none_or(|t| t.elapsed() > SEEN) {
            self.start_helper().await?;
            *seen = Some(Instant::now());
        }
        Ok(())
    }

    /// Starts an operation. `takes`: it reads its input.
    async fn start(&self, args: &[&str], takes: bool) -> Result<Process> {
        // One that takes a file cannot be tried twice, so the helper is looked at first.
        self.need_helper(takes).await?;
        let root = if matches!(self.place, Place::Host) { "/host" } else { "/proc/1/root" };
        let script = format!("touch /tmp/alive 2>/dev/null\n{SCRIPT}");
        let words = [self.helper().as_str(), "sh", "-c", &script, "files", root].into_iter().chain(args.iter().copied()).map(sh).collect::<Vec<_>>().join(" ");
        Ok(self.machine.spawn(&format!("{} exec {}{words}", self.machine.docker_command(), if takes { "-i " } else { "" })).await?)
    }

    /// Runs an operation to its end, and gives what it wrote.
    async fn run(&self, args: &[&str], input: Option<Reader>, most: u64) -> Result<Vec<u8>> {
        let takes = input.is_some();
        let mut input = input;
        for first in [true, false] {
            let p = self.start(args, takes).await?;
            match finish(p, input.take(), most).await {
                // It ended since it was seen last.
                Err(e) if first && !takes && ["No such container", "is not running"].iter().any(|w| e.message.contains(w)) => self.need_helper(true).await?,
                done => return done,
            }
        }
        unreachable!("the second try returns")
    }
}

async fn finish(mut p: Process, input: Option<Reader>, most: u64) -> Result<Vec<u8>> {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let stdin = p.stdin.take();
    let feed = async {
        let Some(mut stdin) = stdin else { return Ok(()) };
        let sent = match input {
            Some(mut from) => copy(&mut from, &mut stdin).await.map(drop),
            None => Ok(()),
        };
        let _ = stdin.shutdown().await;
        sent
    };
    let (mut stdout, mut stderr) = (&mut p.stdout, (&mut p.stderr).take(8000));
    let read = async {
        // One byte more tells that there is more.
        let _ = (&mut stdout).take(most + 1).read_to_end(&mut out).await;
        let _ = copy(&mut stdout, &mut tokio::io::sink()).await;
    };
    let (fed, (), _) = tokio::join!(feed, read, stderr.read_to_end(&mut err));
    let code = p.wait().await;
    // The one who sends a file went away: what came so far is not the file.
    fed.map_err(|e| Failed::new(1, format!("The upload did not finish: {e}"))).or_else(|e| if code == 0 { Err(e) } else { Ok(()) })?;
    if code != 0 {
        return Err(why(code, &err));
    }
    if out.len() as u64 > most {
        return Err(Failed::new(5, "The answer is too large"));
    }
    Ok(out)
}

fn why(code: i32, err: &[u8]) -> Failed {
    let text = String::from_utf8_lossy(err);
    Failed::new(code, text.trim().lines().last().filter(|l| !l.is_empty()).unwrap_or("The operation failed"))
}

/* Operations */

#[derive(Debug, Serialize, PartialEq)]
pub struct Link {
    target: String,
    /// What is there: "missing" for nothing, or for something out of reach.
    kind: &'static str,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Found {
    name: String,
    r#type: &'static str,
    size: u64,
    /// Milliseconds.
    mtime: i64,
    /// As ls has it: rwxr-xr-x.
    mode: String,
    owner: String,
    group: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<Link>,
}

fn type_of(mode: u32) -> &'static str {
    match mode & 0o170_000 {
        0o040_000 => "dir",
        0o100_000 => "file",
        0o120_000 => "link",
        _ => "other",
    }
}

fn names_of(text: &str) -> HashMap<&str, &str> {
    text.split_whitespace().filter_map(|p| p.rsplit_once(':')).map(|(name, id)| (id, name)).collect()
}

/// "a2" before "a10", whatever the case.
fn in_order(a: &str, b: &str) -> std::cmp::Ordering {
    static ORDER: LazyLock<Option<CollatorBorrowed<'static>>> = LazyLock::new(|| {
        let mut options = CollatorOptions::default();
        options.strength = Some(Strength::Primary);
        let mut wishes = icu_collator::CollatorPreferences::default();
        wishes.numeric_ordering = Some(CollationNumericOrdering::True);
        Collator::try_new(wishes, options).ok()
    });
    ORDER.as_ref().map_or_else(|| a.cmp(b), |o| o.compare(a, b))
}

/// What the script wrote: the path, the names of users and groups, the entries, and the links.
fn listing(out: &[u8]) -> (String, Vec<Found>) {
    let text = String::from_utf8_lossy(out);
    let mut parts = text.split('\0');
    let mut next = || parts.next().unwrap_or_default();
    let (path, users, groups, stats) = (next().to_owned(), names_of(next()), names_of(next()), next());
    let links: Vec<&str> = parts.collect();
    let mut all: Vec<Found> = Vec::new();
    for line in stats.split('\n') {
        let f: Vec<&str> = line.splitn(6, '/').collect();
        let read = (|| Some((u32::from_str_radix(f.first()?, 16).ok()?, f.get(1)?.parse().ok()?, f.get(2)?.parse::<i64>().ok()?, *f.get(3)?, *f.get(4)?, *f.get(5)?)))();
        let Some((mode, size, time, user, group, name)) = read else {
            // A name with a line break goes on here.
            if let Some(last) = all.last_mut().filter(|_| !line.is_empty()) {
                last.name += &format!("\n{line}");
            }
            continue;
        };
        all.push(Found {
            name: name.rsplit('/').next().unwrap_or_default().to_owned(),
            r#type: type_of(mode),
            size,
            mtime: time * 1000,
            mode: (0..9).map(|i| if mode & (1 << (8 - i)) != 0 { char::from(b"rwxrwxrwx"[i]) } else { '-' }).collect(),
            owner: (*users.get(user).unwrap_or(&user)).to_owned(),
            group: (*groups.get(group).unwrap_or(&group)).to_owned(),
            link: None,
        });
    }
    for l in links.as_chunks::<3>().0 {
        if let Some(e) = all.iter_mut().find(|e| e.name == l[0] && e.r#type == "link") {
            let kind = match l[2] {
                "d" => "dir",
                "f" => "file",
                _ => "missing",
            };
            e.link = Some(Link { target: l[1].into(), kind });
        }
    }
    let is_dir = |e: &Found| e.r#type == "dir" || e.link.as_ref().is_some_and(|l| l.kind == "dir");
    all.sort_by(|a, b| is_dir(b).cmp(&is_dir(a)).then_with(|| in_order(&a.name, &b.name)));
    (path, all)
}

pub struct Stat {
    pub path: String,
    pub r#type: &'static str,
    pub size: u64,
    pub name: String,
}

pub fn clean(path: &str) -> Result<&str> {
    if !path.starts_with('/') || path.contains('\0') || path.len() > 4096 {
        return Err(Failed::new(5, "Use an absolute path, like /etc/hosts."));
    }
    Ok(path)
}

fn text(out: Vec<u8>) -> String {
    String::from_utf8_lossy(&out).into_owned()
}

impl Target {
    pub async fn list(&self, path: &str) -> Result<(String, Vec<Found>)> {
        Ok(listing(&self.run(&["list", clean(path)?], None, 64 << 20).await?))
    }

    pub async fn stat(&self, path: &str) -> Result<Stat> {
        let out = text(self.run(&["stat", clean(path)?], None, 1 << 20).await?);
        let (path, rest) = out.split_once('\0').unwrap_or((&out, ""));
        let mut parts = rest.trim().split('/');
        let mode = parts.next().and_then(|m| u32::from_str_radix(m, 16).ok()).unwrap_or_default();
        let name = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("root");
        Ok(Stat { r#type: type_of(mode), size: parts.next().and_then(|s| s.parse().ok()).unwrap_or_default(), name: name.into(), path: path.into() })
    }

    /// A text for the editor: its path, the text, and its mark. Saving gives the mark back, so a change that was made
    /// meanwhile is not written over.
    pub async fn read_text(&self, path: &str) -> Result<(String, String, String)> {
        let s = self.stat(path).await?;
        if s.r#type != "file" {
            return Err(Failed::new(5, "Only files open in the editor."));
        }
        if s.size > MOST_TEXT {
            let size = s.size as f64 / 1_048_576.0;
            return Err(Failed::new(5, format!("This file is {size:.1} MB. Files up to 2 MB open in the editor; download it instead.")));
        }
        let data = self.run(&["read", &s.path], None, MOST_TEXT).await?;
        if data.iter().take(8192).any(|b| *b == 0) {
            return Err(Failed::new(5, "This is not a text file. Download it instead."));
        }
        let hash = sha256_hex_of(&data);
        let content = String::from_utf8(data).map_err(|_| Failed::new(5, "This file is not UTF-8 text. Download it instead."))?;
        Ok((s.path, content, hash))
    }

    /// `hash`: the mark that was read; None for a new file.
    pub async fn write_text(&self, path: &str, content: &str, hash: Option<&str>) -> Result<String> {
        let data = content.as_bytes().to_vec();
        let new = sha256_hex_of(&data);
        self.run(&["write", clean(path)?, hash.unwrap_or("new")], Some(Box::new(std::io::Cursor::new(data))), 1 << 20).await?;
        Ok(new)
    }

    /// A file, or a folder as a .tar.gz. `names`: only these of the folder.
    pub async fn download(&self, path: &str, names: &[String]) -> Result<(Stat, String, Process)> {
        let s = self.stat(path).await?;
        let is_dir = s.r#type == "dir";
        if !names.is_empty() && !is_dir {
            return Err(Failed::new(5, "Pick entries of a folder."));
        }
        if !is_dir && s.r#type != "file" {
            return Err(Failed::new(5, "Only files and folders can be downloaded."));
        }
        let mut args = vec![if is_dir { "archive" } else { "read" }, &s.path];
        args.extend(names.iter().map(String::as_str));
        let p = self.start(&args, false).await?;
        let file = match (is_dir, names.is_empty(), s.path.as_str()) {
            (true, false, "/") => "files.tar.gz".into(),
            (true, ..) => format!("{}.tar.gz", s.name),
            _ => s.name.clone(),
        };
        Ok((s, file, p))
    }

    /// `replace`: over a file that is there.
    pub async fn upload(&self, path: &str, body: Reader, replace: bool) -> Result<()> {
        self.run(&["write", clean(path)?, if replace { "-" } else { "new" }], Some(body), 1 << 20).await.map(drop)
    }

    /// Unpacks a .tar.gz into a folder. `replace`: into what is there.
    pub async fn extract(&self, dir: &str, body: Reader, replace: bool) -> Result<()> {
        self.run(&["extract", clean(dir)?, if replace { "replace" } else { "new" }], Some(body), 1 << 20).await.map(drop)
    }

    pub async fn make_dir(&self, path: &str) -> Result<String> {
        self.run(&["mkdir", clean(path)?], None, 1 << 20).await.map(text)
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<String> {
        self.run(&["move", clean(from)?, clean(to)?], None, 1 << 20).await.map(text)
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        self.run(&["delete", clean(path)?], None, 1 << 20).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        let out = b"/srv\0root:0 me:1000 \0root:0 \081a4/5/1700000000/0/0//host/srv/a10\n41ed/4096/1/1000/7//host/srv/B\na1ff/3/1/0/0//host/srv/l\n81a4/0/1/0/0//host/srv/a2\n81a4/1/1/0/0//host/srv/two\nlines\n\0l\0/etc\0d\0";
        let (path, all) = listing(out);
        assert_eq!((path.as_str(), all.iter().map(|e| e.name.as_str()).collect::<Vec<_>>()), ("/srv", vec!["B", "l", "a2", "a10", "two\nlines"]));
        assert_eq!((all[0].owner.as_str(), all[0].group.as_str(), all[0].mode.as_str(), all[0].r#type), ("me", "7", "rwxr-xr-x", "dir"));
        assert_eq!((all[1].link.as_ref().unwrap(), all[3].mtime), (&Link { target: "/etc".into(), kind: "dir" }, 1_700_000_000_000));
        assert!(clean("etc").is_err() && clean("/a\0").is_err() && clean("/a/../b").is_ok());
    }
}
