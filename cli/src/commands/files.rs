//! Files on a server and in a service's container: `serve ls`, `upload` and `download`.

use std::{
    fs,
    io::{PipeReader, PipeWriter, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread::JoinHandle,
};

use anyhow::{Context, anyhow, bail};
use cap_std::{ambient_authority, fs::Dir};
use chrono::{DateTime, Local, TimeDelta, Utc};
use clap::Args;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use percent_encoding::percent_decode_str;
use reqwest::{
    Method,
    blocking::Body,
    header::{CONTENT_DISPOSITION, CONTENT_TYPE},
};
use serde_json::Value;
use tar::{EntryType, Header, HeaderMode};

use super::{Output, needs, servers};
use crate::{
    api::{Ask, Json, is_status, p},
    app::{App, Kind},
    errors::{Result, usage},
    pack::Exact,
    ui,
};

#[derive(Args)]
struct Pick {
    /// The compose service or container name to use (services)
    #[arg(long, short, value_name = "NAME")]
    container: Option<String>,
    /// The replica to use, by its number (services)
    #[arg(long, short, value_name = "NUMBER", value_parser = clap::value_parser!(u32).range(1..))]
    replica: Option<u32>,
}

/// Where the files are: a server, or a service's container.
struct Place {
    base: String,
    query: Vec<(&'static str, String)>,
    /// As it is shown: name:/path.
    name: String,
}

/// "web-1:/etc" is a path on a server. A single letter is a drive of Windows.
fn on_server(typed: &str) -> Option<(&str, &str)> {
    let (name, path) = typed.split_once(':')?;
    (name.len() > 1 && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))).then_some((name, path))
}

impl Place {
    fn server(app: &App, name: &str, pick: &Pick) -> Result<Self> {
        if pick.container.is_some() || pick.replica.is_some() {
            return Err(usage("--container and --replica are for a service's files, not a server's"));
        }
        let s = servers::find(app, name)?;
        Ok(Self { base: format!("/servers/{}", p(s.s("id"))), query: Vec::new(), name: s.s("name").into() })
    }

    fn service(app: &App, pick: &Pick) -> Result<Self> {
        let s = app.target(Kind::Any)?;
        let mut query = Vec::new();
        query.extend(pick.container.clone().filter(|c| !c.is_empty()).map(|c| ("container", c)));
        query.extend(pick.replica.map(|n| ("replica", n.to_string())));
        Ok(Self { base: format!("/services/{}", p(s.s("id"))), query, name: s.s("name").into() })
    }

    /// "<server>:<path>" or ":<path>", and the path. `bare`: a path alone is the service's too, where it cannot be taken for one
    /// of this computer.
    fn find(app: &App, typed: &str, pick: &Pick, bare: bool) -> Result<(Self, String)> {
        let whole = |path: &str| if path.is_empty() { "/".to_owned() } else { path.to_owned() };
        if app.service_asked().is_none()
            && let Some((name, path)) = on_server(typed)
        {
            return Ok((Self::server(app, name, pick)?, whole(path)));
        }
        let path = match typed.strip_prefix(':') {
            Some(path) => path,
            None if bare || typed.is_empty() => typed,
            None => return Err(usage(format!("\"{typed}\" is not a remote path. Write <server>:<path> for a server, or :<path> for the service"))),
        };
        let path = whole(path);
        if !path.starts_with('/') {
            return Err(usage(format!("\"{path}\" is not a remote path. Write <server>:/path for a server, or :/path (an absolute path) for the service")));
        }
        Ok((Self::service(app, pick)?, path))
    }

    fn with(&self, path: &str, more: &[&'static str]) -> Vec<(&'static str, String)> {
        let more = more.iter().map(|k| (*k, "1".to_owned()));
        self.query.iter().cloned().chain([("path", path.to_owned())]).chain(more).collect()
    }

    fn list(&self, app: &App, path: &str) -> Result<Value> {
        app.api()?.get_with(&format!("{}/files", self.base), &self.with(path, &[]))
    }

    fn send(&self, app: &App, query: &[(&str, String)], body: Body, kind: &str) -> Result {
        let path = format!("{}/files/content", self.base);
        app.api()?.call(Method::PUT, &path, Ask { query, body: Some((body, kind, None)), ..Ask::default() }).map(drop)
    }
}

fn rights<T>(r: Result<T>) -> Result<T> {
    needs(r, "the Console permission (console.access); a server's files are for admins who manage it")
}

/// A path of a server, without "." and "..".
fn tidy(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

fn base_of(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
}

/* ls */

/// List a folder on a server or in a service's container
///
/// List the files of a folder, like ls -l: on a server (<server>:<path>, the whole disk), or in a running container of a service (:<path>,
/// with --service or the linked service; the colon may be left out of an absolute path).
///
/// Folders come first. A link shows where it points; a volume or mount of a container is marked. A server's files are for admins who manage
/// it, like serve ssh. A service's files need the Console permission, like serve exec.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve ls web-1:/etc/nginx\n  serve ls web-1:                    # the top folder of web-1\n  serve ls :/app                     # the linked service\n  serve ls -s postgres :/var/lib/postgresql/data\n  serve ls -s stack -c worker /app --json"
)]
pub struct Ls {
    #[arg(value_name = "SERVER:PATH | :PATH")]
    path: Option<String>,
    #[command(flatten)]
    pick: Pick,
    #[command(flatten)]
    out: Output,
}

/// As `ls -l` shows a time: with the hour for a near one, and with the year for others.
fn file_time(millis: i64) -> String {
    let Some(t) = DateTime::from_timestamp_millis(millis) else { return String::new() };
    let age = Utc::now() - t;
    let is_far = age > TimeDelta::days(180) || age < TimeDelta::days(-1);
    t.with_timezone(&Local).format(if is_far { "%b %e  %Y" } else { "%b %e %H:%M" }).to_string()
}

impl Ls {
    pub fn run(self, app: &App) -> Result {
        let (place, path) = Place::find(app, self.path.as_deref().unwrap_or_default(), &self.pick, true)?;
        let r = rights(place.list(app, &path))?;
        if self.out.json {
            return ui::json(&r);
        }
        ui::line(&ui::dim(&format!("{}:{}", place.name, r.s("path"))));
        if r.list("entries").is_empty() {
            ui::info("The folder is empty.");
            return Ok(());
        }
        let rows = r.list("entries").iter().map(|e| {
            let kind = match e.s("type") {
                "dir" => "d",
                "link" => "l",
                "file" => "-",
                _ => "?",
            };
            let mut name = e.s("name").to_owned();
            let whole = tidy(&format!("{}/{name}", r.s("path")));
            if let Some(to) = e["link"].text("target") {
                name += &format!(" -> {to}");
            }
            if let Some(m) = r.list("mounts").iter().find(|m| m.s("path") == whole) {
                name += &ui::out_dim(&format!(" ({} {})", m.s("kind"), m.s("name")));
            }
            let size = if kind == "d" { "-".into() } else { ui::bytes(e.int("size")) };
            vec![format!("{kind}{}", e.s("mode")), e.s("owner").into(), e.s("group").into(), size, file_time(e.int("mtime")), name]
        });
        ui::table(&["MODE", "OWNER", "GROUP", "SIZE", "MODIFIED", "NAME"], rows.collect());
        Ok(())
    }
}

/* upload */

/// Upload files to a server or into a service's container
///
/// Upload files and folders to a server or into a running container of a service. The remote path is always written with a colon, like scp:
/// <server>:<path> for a server, :<path> for the service (--service, or the linked one). Every other argument is a local file or folder.
///
/// When the remote path is a folder (it exists, or ends with /), the files go inside it with their own names. Otherwise it is the new name,
/// for one file or folder. Without a remote path, they go to /tmp/. A server's name alone (serve upload ./a.txt web-1) also means its /tmp/.
///
/// A folder is sent as one archive and unpacked there, symbolic links included. An existing file or folder is kept unless --force: a file is
/// then replaced (its owner and mode stay), a folder is merged into (its other files stay).
///
/// A server's files are for admins who manage it, like serve ssh. A service's files need the Console permission, like serve exec.
#[derive(Args)]
#[command(
    override_usage = "serve upload [OPTIONS] <LOCAL>... [SERVER:PATH | :PATH]",
    after_help = "Examples:\n  serve upload ./backup.sql web-1:/root/\n  serve upload ./backup.sql web-1                # web-1:/tmp/\n  serve upload ./nginx.conf web-1:/etc/nginx/nginx.conf --force\n  serve upload ./public :/app/                   # into the linked service\n  serve upload -s api ./seed.json :/app/data/seed.json\n  serve upload -s stack -c worker ./fix.php :/var/www/"
)]
pub struct Upload {
    /// Local files and folders, and where they go
    #[arg(required = true, value_name = "LOCAL")]
    paths: Vec<String>,
    /// Replace files that already exist, merge into folders
    #[arg(long, short)]
    force: bool,
    #[command(flatten)]
    pick: Pick,
}

const TMP: &str = ":/tmp/";

/// Which of the arguments is the place they go to. Only one with a colon is, and the name of a server alone at the end, when no file
/// here has it.
fn split_paths(app: &App, mut paths: Vec<String>) -> Result<(Vec<String>, String)> {
    let (last, for_service) = (paths.last().cloned().unwrap_or_default(), app.service_asked().is_some());
    let mut to = TMP.to_owned();
    if last.starts_with(':') || (!for_service && on_server(&last).is_some()) {
        to = paths.pop().unwrap_or_default();
    } else if !for_service && paths.len() > 1 && !last.contains(['/', '\\']) {
        match (Path::new(&last).symlink_metadata().is_ok(), servers::find(app, &last)) {
            (false, Ok(_)) => to = format!("{}{TMP}", paths.pop().unwrap_or_default()),
            (false, Err(_)) => return Err(usage(format!("{last} is neither a local file nor a server (see `serve servers`)"))),
            (true, Ok(s)) => {
                return Err(usage(format!("{last} is both a local file and a server. Write {}: to upload to the server, or ./{last} to upload the file", s.s("name"))));
            }
            (true, Err(_)) => {}
        }
    }
    if paths.is_empty() {
        return Err(usage("name what to upload: serve upload <local>... <server>:<path>"));
    }
    Ok((paths, to))
}

impl Upload {
    pub fn run(self, app: &App) -> Result {
        let (locals, to) = split_paths(app, self.paths)?;
        for l in &locals {
            Path::new(l).symlink_metadata().with_context(|| format!("cannot upload {l}"))?;
        }
        let (place, path) = Place::find(app, &to, &self.pick, false)?;
        let is_folder = path.ends_with('/')
            || match place.list(app, &path) {
                Ok(_) => true,
                // Not a folder: the new name.
                Err(e) if is_status(&e, 404) || is_status(&e, 400) => false,
                Err(e) => return rights(Err(e)),
            };
        if !is_folder && locals.len() > 1 {
            return Err(usage(format!("{}:{path} is not a folder. To upload several files, name a folder (end it with /)", place.name)));
        }
        let mut skipped = 0;
        for l in &locals {
            let to = if is_folder { format!("{path}/{}", own_name(Path::new(l))?) } else { path.clone() };
            skipped += put(app, &place, Path::new(l), &tidy(&to), self.force)?;
        }
        if skipped > 0 {
            ui::warn(&format!("Skipped {skipped} special file(s) (devices, sockets, pipes)."));
        }
        Ok(())
    }
}

/// The name of a file, also of "." and "..".
fn own_name(path: &Path) -> Result<String> {
    let name = path.file_name().map(ToOwned::to_owned).or_else(|| path.canonicalize().ok()?.file_name().map(ToOwned::to_owned));
    name.map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| anyhow!("cannot upload {}: it has no name", path.display()))
}

/// Gives how many things were left out.
fn put(app: &App, place: &Place, local: &Path, remote: &str, force: bool) -> Result<u64> {
    let (about, shown) = (local.symlink_metadata()?, local.display());
    let more: &[&str] = if force { &["replace"] } else { &[] };
    let name = own_name(local)?;
    let failed = |e: anyhow::Error, what: &str| match rights::<()>(Err(e)) {
        Err(e) if is_status(&e, 409) && !force => anyhow!("{}:{remote} already exists. Pass --force to {what}", place.name),
        Err(e) => anyhow!("cannot upload {shown}: {e:#}"),
        Ok(()) => unreachable!("it is an error"),
    };
    if about.is_file() {
        let (size, file) = (about.len(), fs::File::open(local).with_context(|| format!("cannot upload {shown}"))?);
        let bar = ui::Progress::new(&name, i64::try_from(size)?);
        // A file that grows meanwhile ends where it was: the server was told its size.
        let sent = place.send(app, &place.with(remote, more), Body::sized(bar.wrap(file.take(size)), size), "application/octet-stream");
        bar.end();
        sent.map_err(|e| failed(e, "replace it"))?;
        ui::success(&format!("Uploaded {shown} → {}:{remote} ({})", place.name, ui::bytes(i64::try_from(size)?)));
        return Ok(0);
    }
    if !about.is_dir() {
        return Ok(1);
    }
    let (count, size) = measure(local)?;
    let (folder, new_name) = remote.rsplit_once('/').unwrap_or_default();
    let bar = ui::Progress::new(&name, i64::try_from(size)?);
    let skipped = Arc::new(AtomicU64::new(0));
    let packed = Packed::new(local.to_owned(), new_name.to_owned(), bar.clone(), skipped.clone())?;
    let more = [&["extract"][..], more].concat();
    let sent = place.send(app, &place.with(if folder.is_empty() { "/" } else { folder }, &more), Body::new(packed), "application/gzip");
    bar.end();
    sent.map_err(|e| failed(e, "merge into it"))?;
    ui::success(&format!("Uploaded {shown} → {}:{remote} ({count} files, {})", place.name, ui::bytes(i64::try_from(size)?)));
    Ok(skipped.load(Relaxed))
}

/// How many files a folder has, and their size.
fn measure(dir: &Path) -> Result<(u64, u64)> {
    let (mut count, mut size) = (0, 0);
    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let entry = entry?;
        let about = entry.metadata()?;
        if about.is_dir() {
            let (c, s) = measure(&entry.path())?;
            (count, size) = (count + c, size + s);
        } else if about.is_file() {
            (count, size) = (count + 1, size + about.len());
        }
    }
    Ok((count, size))
}

/// A folder as a .tar.gz that is made while it is read: one request for any number of files, and no copy on the disk.
struct Packed {
    from: PipeReader,
    writer: Option<JoinHandle<Result>>,
}

impl Packed {
    fn new(dir: PathBuf, name: String, bar: ui::Progress, skipped: Arc<AtomicU64>) -> Result<Self> {
        let (from, to) = std::io::pipe()?;
        let writer = std::thread::spawn(move || {
            let mut tar: Archive = tar::Builder::new(GzEncoder::new(to, Compression::default()));
            add(&mut tar, &dir, &name, &bar, &skipped)?;
            tar.into_inner()?.finish()?;
            Ok(())
        });
        Ok(Self { from, writer: Some(writer) })
    }
}

impl Read for Packed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.from.read(buf)?;
        // A file that could not be read must end the upload, and not look like the end of the archive.
        if n == 0
            && !buf.is_empty()
            && let Some(writer) = self.writer.take()
        {
            match writer.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(std::io::Error::other(format!("{e:#}"))),
                Err(_) => return Err(std::io::Error::other("the folder could not be packed")),
            }
        }
        Ok(n)
    }
}

type Archive = tar::Builder<GzEncoder<PipeWriter>>;

fn add(tar: &mut Archive, path: &Path, name: &str, bar: &ui::Progress, skipped: &AtomicU64) -> Result {
    let about = path.symlink_metadata()?;
    let mut h = Header::new_gnu();
    h.set_metadata_in_mode(&about, HeaderMode::Complete);
    // Only the rights: what it is has a field of its own.
    h.set_mode(h.mode()? & 0o7777);
    // The owners of this computer mean nothing there: the server takes that of the folder.
    h.set_uid(0);
    h.set_gid(0);
    if about.is_dir() {
        h.set_size(0);
        tar.append_data(&mut h, format!("{name}/"), std::io::empty())?;
        let mut all = fs::read_dir(path)?.map(|e| e.map(|e| e.file_name())).collect::<std::io::Result<Vec<_>>>()?;
        all.sort();
        for child in all {
            add(tar, &path.join(&child), &format!("{name}/{}", child.to_string_lossy()), bar, skipped)?;
        }
    } else if about.is_symlink() {
        h.set_size(0);
        tar.append_link(&mut h, name, fs::read_link(path)?)?;
    } else if about.is_file() {
        let file = fs::File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
        tar.append_data(&mut h, name, Exact::new(bar.wrap(file), about.len()))?;
    } else {
        skipped.fetch_add(1, Relaxed);
    }
    Ok(())
}

/* download */

/// Download a file or folder from a server or a service's container
///
/// Download a file or folder from a server (<server>:<path>) or from a running container of a service (:<path>, with --service or the linked
/// service; the colon may be left out of an absolute path). A folder arrives as a .tar.gz; --extract unpacks it instead.
///
/// <LOCAL> is where to save it: a folder (the file keeps its name) or a new file name. Without it, the file is saved in this folder. An
/// existing file is kept unless --force replaces it.
///
/// A server's files are for admins who manage it, like serve ssh. A service's files need the Console permission, like serve exec.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve download web-1:/etc/nginx/nginx.conf\n  serve download web-1:/var/log/nginx ./logs -x\n  serve download :/app/storage/app.db ./backup.db    # from the linked service\n  serve download -s postgres :/var/lib/postgresql/data/postgresql.conf"
)]
pub struct Download {
    #[arg(value_name = "SERVER:PATH | :PATH")]
    from: String,
    #[arg(default_value = ".", hide_default_value = true)]
    local: PathBuf,
    /// Replace local files that already exist
    #[arg(long, short)]
    force: bool,
    /// Unpack a folder instead of saving its .tar.gz
    #[arg(long, short = 'x')]
    extract: bool,
    #[command(flatten)]
    pick: Pick,
}

/// The name of a file that the server sends. Only the last part of it counts here.
fn sent_name(header: &str, or: &str) -> String {
    let wide = header.split("filename*=UTF-8''").nth(1).map(|v| percent_decode_str(v.split(';').next().unwrap_or_default().trim()).decode_utf8_lossy().into_owned());
    let plain = || header.split("filename=\"").nth(1).and_then(|v| v.split('"').next()).map(str::to_owned);
    let name = wide.or_else(plain).unwrap_or_else(|| or.to_owned());
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    if matches!(last, "" | "." | "..") { "download".into() } else { last.to_owned() }
}

impl Download {
    pub fn run(self, app: &App) -> Result {
        let (place, path) = Place::find(app, &self.from, &self.pick, true)?;
        let api = app.api()?;
        let answer = api.send(Method::GET, &format!("{}/files/content", place.base), Ask { query: &place.with(&path, &[]), ..Ask::default() });
        let answer = rights(answer.and_then(|a| api.checked(a)))?;
        let header = |name| answer.headers().get(name).map(|h| String::from_utf8_lossy(h.as_bytes()).into_owned()).unwrap_or_default();
        let (name, is_folder) = (sent_name(&header(CONTENT_DISPOSITION), base_of(&path)), header(CONTENT_TYPE).starts_with("application/gzip"));
        let bar = ui::Progress::new(&name, answer.content_length().and_then(|n| i64::try_from(n).ok()).unwrap_or(0));
        let (from, local) = (format!("{}:{path}", place.name), self.local.display());
        if self.extract && is_folder {
            fs::create_dir_all(&self.local)?;
            let count = unpack(bar.wrap(answer), &self.local, self.force);
            bar.end();
            ui::success(&format!("Downloaded {from} into {local} ({} files)", count?));
            return Ok(());
        }
        if self.extract {
            ui::warn(&format!("{path} is a file, so there is nothing to extract: saving it as is."));
        }
        let to = if self.local.is_dir() { self.local.join(&name) } else { self.local.clone() };
        if to.symlink_metadata().is_ok() && !self.force {
            bail!("{} already exists. Pass --force to replace it", to.display());
        }
        let size = save(bar.wrap(answer), &to);
        bar.end();
        ui::success(&format!("Downloaded {from} → {} ({})", to.display(), ui::bytes(size.context("the download did not finish")?)));
        Ok(())
    }
}

/// Puts the file in place when it is whole.
fn save(mut from: impl Read, to: &Path) -> Result<i64> {
    let dir = to.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    let size = std::io::copy(&mut from, &mut tmp)?;
    tmp.persist(to)?;
    Ok(i64::try_from(size)?)
}

/// Unpacks into a folder, and gives how many files there were. Every write goes through a handle on that folder, which refuses a path
/// that leaves it, also by way of links. Links that point out of it are left out.
fn unpack(from: impl Read, dir: &Path, force: bool) -> Result<u64> {
    let (root, mut count) = (Dir::open_ambient_dir(dir, ambient_authority())?, 0);
    let mut archive = tar::Archive::new(GzDecoder::new(from));
    for entry in archive.entries()? {
        let mut entry = entry.context("the download did not finish")?;
        let name: PathBuf = entry.path()?.components().filter(|c| *c != Component::CurDir).collect();
        if name.as_os_str().is_empty() {
            continue;
        }
        let shown = name.display().to_string();
        let refused = || format!("refused \"{shown}\"");
        if !is_inside(&name) {
            bail!("{}: it would be written outside {}", refused(), dir.display());
        }
        let kind = entry.header().entry_type();
        if kind == EntryType::Directory {
            root.create_dir_all(&name).with_context(refused)?;
            continue;
        }
        let is_link = kind == EntryType::Symlink;
        let target = if is_link { entry.link_name()?.map(std::borrow::Cow::into_owned) } else { None };
        if is_link && !target.as_ref().is_some_and(|t| is_inside(&name.parent().unwrap_or(Path::new("")).join(t)) && !t.is_absolute()) || !(is_link || kind.is_file()) {
            continue;
        }
        let parent = name.parent().unwrap_or(Path::new(""));
        if !parent.as_os_str().is_empty() {
            root.create_dir_all(parent).with_context(refused)?;
        }
        if root.symlink_metadata(&name).is_ok() {
            if !force {
                bail!("{} already exists. Pass --force to replace it", dir.join(&name).display());
            }
            root.remove_file(&name).with_context(refused)?;
        }
        match target {
            Some(to) => link(&root, &to, &name).with_context(refused)?,
            None => {
                write_in(&root, &name, &mut entry).context("the download did not finish")?;
                count += 1;
            }
        }
    }
    Ok(count)
}

/// A relative path that never goes above where it starts.
fn is_inside(path: &Path) -> bool {
    let mut depth = 0;
    path.components().all(|c| {
        match c {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            _ => depth = -1,
        }
        depth >= 0
    })
}

#[cfg(unix)]
fn link(root: &Dir, to: &Path, name: &Path) -> std::io::Result<()> {
    root.symlink(to, name)
}

/// Windows makes links only for some users, so they are left out.
#[cfg(not(unix))]
fn link(_: &Dir, _: &Path, _: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Puts the file in place when it is whole, with the rights it had.
fn write_in(root: &Dir, name: &Path, entry: &mut tar::Entry<impl Read>) -> Result {
    let tmp = name.with_file_name(format!(".{}.serve-{}", name.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let write = |entry: &mut tar::Entry<_>| -> Result {
        let mut file = root.create(&tmp)?;
        std::io::copy(entry, &mut file)?;
        file.flush()?;
        #[cfg(unix)]
        {
            let mode = entry.header().mode().unwrap_or(0o644) & 0o777;
            file.set_permissions(cap_std::fs::Permissions::from_std(std::os::unix::fs::PermissionsExt::from_mode(mode)))?;
        }
        Ok(root.rename(&tmp, root, name)?)
    };
    write(entry).inspect_err(|_| drop(root.remove_file(&tmp)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_servers_from_paths() {
        assert_eq!(on_server("web-1:/etc"), Some(("web-1", "/etc")));
        assert_eq!(on_server("web-1:"), Some(("web-1", "")));
        assert!(["C:\\x", ":/app", "/a:b", "./a:b", "plain"].iter().all(|p| on_server(p).is_none()));
        assert_eq!((tidy("/a//b/../c/."), tidy("/../x"), base_of("/a/b/")), ("/a/c".into(), "/x".into(), "b"));
    }

    #[test]
    fn takes_only_the_name_of_a_file() {
        let name = |h| sent_name(h, "or");
        assert_eq!(name("attachment; filename=\"a_.txt\"; filename*=UTF-8''a%C3%A9.txt"), "aé.txt");
        assert_eq!(name("attachment; filename=\"../../x\""), "x");
        assert_eq!(name("attachment; filename*=UTF-8''..%2F..%5Cx"), "x");
        assert_eq!((name(""), name("attachment; filename=\"..\"")), ("or".into(), "download".into()));
    }

    fn archive(all: &[(&str, EntryType, &str)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (name, kind, text) in all {
            let mut h = Header::new_gnu();
            h.set_entry_type(*kind);
            h.set_mode(0o640);
            let is_link = *kind == EntryType::Symlink;
            h.set_size(if is_link { 0 } else { text.len() as u64 });
            // Straight into the header: the builder itself refuses names with "..".
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            if is_link {
                h.as_old_mut().linkname[..text.len()].copy_from_slice(text.as_bytes());
            }
            h.set_cksum();
            tar.append(&h, if is_link { &b""[..] } else { text.as_bytes() }).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn unpacks_only_into_its_folder() {
        use EntryType::{Directory as D, Regular as F, Symlink as L};
        let top = tempfile::tempdir().unwrap();
        let dir = top.path().join("in");
        fs::create_dir(&dir).unwrap();
        let run = |all: &[(&str, EntryType, &str)], force| unpack(&archive(all)[..], &dir, force);
        assert_eq!(run(&[("./a/", D, ""), ("./a/b.txt", F, "one"), ("./a/l", L, "b.txt"), ("./out", L, "../secret"), ("./abs", L, "/etc/passwd")], false).unwrap(), 1);
        assert_eq!(fs::read_to_string(dir.join("a/b.txt")).unwrap(), "one");
        #[cfg(unix)]
        assert_eq!(fs::read_to_string(dir.join("a/l")).unwrap(), "one");
        assert!(dir.join("out").symlink_metadata().is_err() && dir.join("abs").symlink_metadata().is_err());
        assert!(run(&[("a/b.txt", F, "two")], false).unwrap_err().to_string().contains("already exists"));
        assert_eq!(run(&[("a/b.txt", F, "two")], true).unwrap(), 1);
        assert_eq!(fs::read_to_string(dir.join("a/b.txt")).unwrap(), "two");
        for name in ["../evil", "a/../../evil", "/evil"] {
            assert!(run(&[(name, F, "x")], true).is_err() || !top.path().join("evil").exists(), "{name}");
        }
        // A link that was there before must not lead out.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(top.path(), dir.join("up")).unwrap();
            assert!(run(&[("up/evil", F, "x")], true).is_err());
        }
        assert!(!top.path().join("evil").exists() && !Path::new("/evil").exists());
    }

    #[test]
    fn packs_a_folder() {
        let top = tempfile::tempdir().unwrap();
        fs::create_dir_all(top.path().join("d/e")).unwrap();
        fs::write(top.path().join("d/e/f.txt"), "hello").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("e/f.txt", top.path().join("d/l")).unwrap();
        let skipped = Arc::new(AtomicU64::new(0));
        let mut packed = Packed::new(top.path().join("d"), "new".into(), ui::Progress::new("x", 5), skipped).unwrap();
        let mut bytes = Vec::new();
        packed.read_to_end(&mut bytes).unwrap();
        let out = top.path().join("out");
        fs::create_dir(&out).unwrap();
        assert_eq!(unpack(&bytes[..], &out, false).unwrap(), 1);
        assert_eq!(fs::read_to_string(out.join("new/e/f.txt")).unwrap(), "hello");
        assert_eq!(measure(&top.path().join("d")).unwrap(), (1, 5));
        // What cannot be read ends the reading with an error.
        let gone = Packed::new(top.path().join("gone"), "x".into(), ui::Progress::new("x", 0), Arc::default());
        assert!(gone.unwrap().read_to_end(&mut Vec::new()).is_err());
    }
}
