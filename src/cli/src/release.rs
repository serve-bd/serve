//! The CLI's own releases. They are in Serve's repository, tagged cli-v1.2.3, and never marked "latest" there: that is what
//! instances update to. So the CLI looks through the list.

use std::{
    fs,
    io::{Cursor, Read},
    path::PathBuf,
    sync::mpsc::{Receiver, channel},
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use chrono::{DateTime, TimeDelta, Utc};
use clap::Args;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    VERSION,
    config::{cache_dir, var},
    errors::{Result, usage},
    text::hex,
    ui,
};

const PAGE: &str = "https://github.com/serve-bd/serve/releases";
const INSTALL: &str = "curl -fsSL https://serve.bd/cli.sh | sh";
/// The most a download and the program in it may have.
const MOST: u64 = 256 << 20;

/// v1.2.3, 1.2.3 or cli-v1.2.3.
pub fn version(text: &str) -> Option<Version> {
    let text = text.trim();
    let text = text.strip_prefix("cli-").unwrap_or(text);
    Version::parse(text.strip_prefix('v').unwrap_or(text)).ok()
}

/// A build of a release, and not from source.
fn own() -> Option<Version> {
    version(VERSION)
}

fn is_newer(v: &Version) -> bool {
    own().is_some_and(|o| *v > o)
}

/* The newest one */

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

fn newest_of(all: Vec<Release>) -> Option<Version> {
    all.into_iter().filter(|r| !r.draft && !r.prerelease && r.tag_name.starts_with("cli-v")).filter_map(|r| version(&r.tag_name)).filter(|v| v.pre.is_empty()).max()
}

/// For GitHub. --insecure does not count here: it is for a dashboard, and a new program has to come over a checked line.
fn client(limit: Duration) -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder().user_agent(format!("serve-cli ({}/{})", crate::os(), crate::arch())).timeout(limit).build()?)
}

fn fetch_newest(limit: Duration) -> Result<Option<Version>> {
    let url = var("SERVE_CLI_API").unwrap_or_else(|| "https://api.github.com/repos/serve-bd/serve/releases?per_page=100".into());
    let res = client(limit)?.get(url).header("accept", "application/vnd.github+json").send()?;
    match res.status().as_u16() {
        200 => Ok(newest_of(res.json().context("could not read GitHub's list of releases")?)),
        403 | 429 => bail!("GitHub answered {} (its rate limit for this address is probably used up; try again in an hour)", res.status()),
        _ => bail!("GitHub answered {}", res.status()),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Known {
    checked_at: DateTime<Utc>,
    latest: String,
}

fn known_file() -> Option<PathBuf> {
    Some(cache_dir()?.join("cli-update-check.json"))
}

/// What is remembered, and whether that is of today.
fn known() -> (Known, bool) {
    let found: Known = known_file().and_then(|f| fs::read(f).ok()).and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default();
    let age = Utc::now() - found.checked_at;
    let is_fresh = (TimeDelta::zero()..TimeDelta::days(1)).contains(&age);
    (found, is_fresh)
}

fn remember(k: &Known) {
    if let (Some(file), Ok(text)) = (known_file(), serde_json::to_vec(k)) {
        let _ = crate::config::write_private(&file, &text);
    }
}

/// Asks GitHub and keeps the answer. When that fails, what was known stays, and it is asked again after an hour.
fn refresh(old: Known, limit: Duration) -> String {
    let now = Utc::now();
    let next = match fetch_newest(limit) {
        Ok(v) => Known { checked_at: now, latest: v.map(|v| format!("v{v}")).unwrap_or_default() },
        Err(_) => Known { checked_at: now - TimeDelta::hours(23), latest: old.latest },
    };
    remember(&next);
    next.latest
}

/* The hint after everyday commands */

/// A line that says when a newer version is out. It never holds a command up: what is not known when it ends is not said.
pub struct Hint {
    known: String,
    fresh: Option<Receiver<String>>,
}

impl Hint {
    pub fn new(is_wanted: bool) -> Option<Self> {
        let is_ci = var("CI").is_some_and(|v| !matches!(v.trim().to_lowercase().as_str(), "" | "0" | "false" | "no"));
        if !is_wanted || is_ci || var("SERVE_NO_UPDATE_CHECK").is_some() || !ui::err_is_terminal() || own().is_none() {
            return None;
        }
        let (old, is_fresh) = known();
        let mut hint = Self { known: old.latest.clone(), fresh: None };
        if !is_fresh {
            let (send, fresh) = channel();
            std::thread::spawn(move || send.send(refresh(old, Duration::from_secs(2))));
            hint.fresh = Some(fresh);
        }
        Some(hint)
    }

    pub fn say(self) {
        let latest = self.fresh.and_then(|f| f.try_recv().ok()).unwrap_or(self.known);
        if version(&latest).is_some_and(|v| is_newer(&v)) {
            ui::line(&format!("  {} (you have {VERSION}). Run: {}", ui::yellow(&format!("serve {latest} is out")), ui::bold("serve upgrade")));
        }
    }
}

/* serve version */

/// Print the version and check for a newer one
#[derive(Args)]
pub struct ShowVersion {
    /// Print JSON
    #[arg(long)]
    json: bool,
    /// Do not look for a newer version
    #[arg(long)]
    no_check: bool,
}

impl ShowVersion {
    pub fn run(self) -> Result {
        let (commit, date) = (option_env!("SERVE_CLI_COMMIT").unwrap_or_default(), option_env!("SERVE_CLI_DATE").unwrap_or_default());
        let latest = if self.no_check || var("SERVE_NO_UPDATE_CHECK").is_some() {
            String::new()
        } else {
            match known() {
                (k, true) => k.latest,
                (k, false) => refresh(k, Duration::from_secs(5)),
            }
        };
        let newer = version(&latest).is_some_and(|v| is_newer(&v));
        if self.json {
            return ui::json(&json!({ "version": VERSION, "commit": commit, "date": date, "latest": latest, "updateAvailable": newer }));
        }
        let built: Vec<&str> = [commit, date].into_iter().filter(|t| !t.is_empty()).collect();
        ui::info(&format!("serve {VERSION}{}", if built.is_empty() { String::new() } else { format!(" ({})", built.join(", ")) }));
        if newer {
            ui::info(&format!("{} {} is out. Run: {}", ui::yellow("A newer version,"), ui::bold(&latest), ui::bold("serve upgrade")));
        }
        Ok(())
    }
}

/* serve upgrade */

/// Replace this serve with the newest release
///
/// Download the newest serve CLI for this machine from GitHub, check its SHA-256 against the release's checksums.txt and
/// replace the running binary.
///
/// The CLI has its own releases (tags like cli-v1.2.0), apart from Serve's. It works with any recent Serve.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve upgrade\n  serve upgrade --check\n  serve upgrade --version v1.2.0")]
pub struct Upgrade {
    /// Only say whether a newer version is out
    #[arg(long)]
    check: bool,
    /// Install this version (like v1.2.0) instead of the newest; can go back too
    #[arg(long, value_name = "VERSION")]
    version: Option<String>,
    /// Replace a development build, or reinstall the same version
    #[arg(long)]
    force: bool,
}

impl Upgrade {
    pub fn run(self) -> Result {
        let target = match &self.version {
            Some(v) => version(v).ok_or_else(|| usage(format!("--version wants a version like v1.2.3 (got \"{v}\")")))?,
            None => {
                let newest = fetch_newest(Duration::from_secs(15)).context("could not find the newest serve release")?;
                let newest = newest.ok_or_else(|| anyhow!("there is no serve CLI release yet at {PAGE} (tags cli-v*)"))?;
                remember(&Known { checked_at: Utc::now(), latest: format!("v{newest}") });
                newest
            }
        };
        let own = own();
        if self.check {
            match &own {
                _ if self.version.is_some() => ui::info(&format!("serve {VERSION} is installed. v{target} would be installed.")),
                None => ui::info(&format!("This is a development build ({VERSION}). The newest release is v{target}.")),
                Some(o) if target > *o => ui::info(&format!("serve {} is out (you have {VERSION}). Run: {}", ui::bold(&format!("v{target}")), ui::bold("serve upgrade"))),
                Some(_) => ui::success(&format!("serve {VERSION} is the newest version.")),
            }
            return Ok(());
        }
        if !self.force {
            match &own {
                None => bail!("this serve is a development build ({VERSION}), so it is not replaced. Pass --force to replace it with v{target}"),
                Some(o) if *o == target => {
                    ui::success(&format!("serve {VERSION} {}.", if self.version.is_some() { "is already installed" } else { "is the newest version" }));
                    return Ok(());
                }
                Some(o) if self.version.is_none() && *o > target => {
                    ui::success(&format!("serve {VERSION} is newer than the newest release (v{target}). Nothing to do."));
                    return Ok(());
                }
                Some(_) => {}
            }
        }
        let exe = std::env::current_exe().and_then(fs::canonicalize).with_context(|| format!("could not find this serve binary. Reinstall with:\n  {INSTALL}"))?;
        let locked = |why: &dyn std::fmt::Display| {
            let fix = if cfg!(windows) {
                format!("Run the terminal as administrator and try again, or download the new .zip from {PAGE}")
            } else {
                format!("Run `sudo serve upgrade`, or reinstall with:\n  {INSTALL}")
            };
            anyhow!("cannot replace {}: {why}. {fix}", exe.display())
        };
        // Said before the download, and not after.
        let dir = exe.parent().context("the serve binary has no folder")?;
        let mut file = tempfile::Builder::new().prefix(".serve-upgrade-").tempfile_in(dir).map_err(|e| locked(&e))?;
        let program = {
            let _wheel = ui::Spinner::new(&format!("Downloading serve v{target} for {}/{}", crate::os(), crate::arch()));
            download(&target)?
        };
        std::io::Write::write_all(&mut file, &program).context("could not write the new serve")?;
        // It is put in place whole, and on Windows the running one is moved out of the way.
        self_replace::self_replace(file.path()).map_err(|e| locked(&e))?;
        let what = if own.is_some_and(|o| target > o) { format!("Upgraded serve from {VERSION} to") } else { format!("Replaced serve {VERSION} with") };
        ui::success(&format!("{what} {} ({})", ui::bold(&format!("v{target}")), exe.display()));
        Ok(())
    }
}

/// serve_1.2.0_linux_amd64.tar.gz
fn asset(v: &Version, os: &str, arch: &str) -> String {
    format!("serve_{v}_{os}_{arch}.{}", if os == "windows" { "zip" } else { "tar.gz" })
}

/// The program of a version, from an archive whose checksum is right.
fn download(v: &Version) -> Result<Vec<u8>> {
    let base = var("SERVE_CLI_BASE").unwrap_or_else(|| PAGE.into());
    let http = client(Duration::from_secs(600))?;
    let get = |tag: &str, file: &str| -> Result<Option<Vec<u8>>> {
        let url = format!("{base}/download/{tag}/{file}");
        let res = http.get(&url).send()?;
        match res.status().as_u16() {
            404 => return Ok(None),
            200 => {}
            _ => bail!("{url} answered {}", res.status()),
        }
        read_all(res).map(Some)
    };
    let name = asset(v, crate::os(), crate::arch());
    // Up to v0.3 the CLI was part of Serve's own releases.
    for tag in [format!("cli-v{v}"), format!("v{v}")] {
        if let Some(archive) = get(&tag, &name).with_context(|| format!("could not download {name}"))? {
            let sums = get(&tag, "checksums.txt")?.with_context(|| format!("could not download the checksums of {tag}"))?;
            verify(&String::from_utf8_lossy(&sums), &name, &archive)?;
            return extract(&archive, &name);
        }
    }
    bail!("there is no serve v{v} for {}/{} (looked for {name} in release cli-v{v}). See {PAGE}", crate::os(), crate::arch())
}

fn read_all(from: impl Read) -> Result<Vec<u8>> {
    let mut all = Vec::new();
    from.take(MOST + 1).read_to_end(&mut all)?;
    if all.len() as u64 > MOST {
        bail!("it is larger than {} MB", MOST >> 20);
    }
    Ok(all)
}

/// Checks data against its line in the output of sha256sum.
fn verify(sums: &str, name: &str, data: &[u8]) -> Result {
    let want = sums.lines().find_map(|l| {
        let (sum, file) = l.split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| sum.to_lowercase())
    });
    let want = want.with_context(|| format!("checksums.txt has no line for {name}. Nothing was changed"))?;
    let got = hex(&Sha256::digest(data));
    if got != want {
        bail!("the download of {name} does not match its checksum (want {want}, got {got}). Nothing was changed. Try again");
    }
    Ok(())
}

fn extract(archive: &[u8], name: &str) -> Result<Vec<u8>> {
    let is_program = |path: &str| matches!(path.rsplit(['/', '\\']).next(), Some("serve" | "serve.exe"));
    if name.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(Cursor::new(archive)).with_context(|| format!("could not open {name}"))?;
        let at = (0..zip.len()).find(|i| zip.by_index(*i).is_ok_and(|f| f.is_file() && f.name().is_ok_and(|n| is_program(&n))));
        return read_all(zip.by_index(at.with_context(|| format!("{name} has no serve binary in it"))?)?);
    }
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for e in tar.entries()? {
        let e = e.with_context(|| format!("could not read {name}"))?;
        if e.header().entry_type().is_file() && is_program(&e.path()?.to_string_lossy()) {
            return read_all(e);
        }
    }
    bail!("{name} has no serve binary in it")
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn reads_versions() {
        assert!(["v1.2.3", "1.2.3", "cli-v1.2.3", " v1.2.3-rc.1+x"].iter().all(|v| version(v).is_some()));
        assert!(["dev", "v1.2", "1.2.x", ""].iter().all(|v| version(v).is_none()));
        assert!(version("v1.2.3") > version("cli-v1.2.3-rc.1") && version("1.10.0") > version("1.9.9"));
    }

    #[test]
    fn finds_the_newest_of_its_own() {
        let list = r#"[{"tag_name":"v9.0.0","draft":false,"prerelease":false},{"tag_name":"cli-v1.2.0","draft":false,"prerelease":false},
            {"tag_name":"cli-v1.10.0","draft":false,"prerelease":false},{"tag_name":"cli-v2.0.0","draft":true,"prerelease":false},
            {"tag_name":"cli-v2.1.0","draft":false,"prerelease":true},{"tag_name":"cli-v3.0.0-rc.1","draft":false,"prerelease":false},{"tag_name":"cli-vx","draft":false,"prerelease":false}]"#;
        assert_eq!(newest_of(serde_json::from_str(list).unwrap()), version("1.10.0"));
        assert_eq!(newest_of(Vec::new()), None);
    }

    #[test]
    fn opens_an_archive_only_with_its_checksum() {
        let v = version("1.2.0").unwrap();
        assert_eq!((asset(&v, "linux", "arm64"), asset(&v, "windows", "amd64")), ("serve_1.2.0_linux_arm64.tar.gz".into(), "serve_1.2.0_windows_amd64.zip".into()));
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (path, text) in [("serve_1/README.md", "read me"), ("serve_1/serve", "program")] {
            let mut h = tar::Header::new_gnu();
            h.set_size(text.len() as u64);
            tar.append_data(&mut h, path, text.as_bytes()).unwrap();
        }
        let tgz = tar.into_inner().unwrap().finish().unwrap();
        assert_eq!(extract(&tgz, "a.tar.gz").unwrap(), b"program");
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, text) in [("serve_1/LICENSE", "x"), ("serve_1/serve.exe", "program")] {
            zip.start_file(path, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        assert_eq!(extract(&zip.finish().unwrap().into_inner(), "a.zip").unwrap(), b"program");
        let sum: String = Sha256::digest(&tgz).iter().map(|b| format!("{b:02x}")).collect();
        assert!(verify(&format!("00  b.tar.gz\n{sum} *a.tar.gz\n"), "a.tar.gz", &tgz).is_ok());
        assert!(verify(&format!("{sum}  a.tar.gz"), "a.tar.gz", b"other").unwrap_err().to_string().contains("Nothing was changed"));
        assert!(verify("", "a.tar.gz", &tgz).is_err());
    }
}
