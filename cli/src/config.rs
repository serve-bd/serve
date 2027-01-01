//! The logins (contexts) in the person's config folder, the login of a machine that runs Serve, and the link of a folder to
//! its service (.serve/project.json).

use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use url::Url;

use crate::errors::{Result, usage};

/// A variable that is set and not empty.
pub fn var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn home() -> Option<PathBuf> {
    env::home_dir().filter(|h| !h.as_os_str().is_empty())
}

/// One login: a dashboard, a token and the organization the token is of.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Context {
    pub name: String,
    pub url: String,
    pub token: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub org_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub org_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user_email: String,
    /// Certificates are not checked: a dashboard that signed its own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub insecure: bool,
    /// Made from SERVE_URL and SERVE_TOKEN, and never saved.
    #[serde(skip)]
    pub from_env: bool,
    /// That of this machine's own Serve, and never saved.
    #[serde(skip)]
    pub from_host: bool,
    #[serde(skip)]
    pub public_url: String,
    /// Chosen with --context, SERVE_CONTEXT or SERVE_TOKEN.
    #[serde(skip)]
    pub explicit: bool,
}

impl Context {
    pub fn is_for(&self, url: &str) -> bool {
        is_same(&self.url, url) || (!self.public_url.is_empty() && is_same(&self.public_url, url))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub current: String,
    pub contexts: Vec<Context>,
    /// False after `serve logout` of this machine's own Serve.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_auto_login: Option<bool>,
    #[serde(skip)]
    path: PathBuf,
}

/// The login of this machine's own Serve, which keeps a token for the CLI in its data folder, readable by root.
pub const LOCAL: &str = "local";

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct HostFile {
    url: String,
    public_url: String,
    token: String,
    organization: Named,
    user: Named,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Named {
    id: String,
    name: String,
    email: String,
}

/// What was found of it on this machine.
#[derive(Debug, PartialEq)]
pub enum Host {
    None,
    Found(Context),
    /// Serve runs here, and this person may not read the file.
    Locked,
}

const HOST_LOCKED: &str = "Serve runs on this machine. Run with sudo to sign in automatically, or use serve login";
const HOST_FILE: &str = "/data/serve/cli.json";

/// Looks for it where SERVE_DATA_DIR says, then in the usual place.
pub fn host() -> Host {
    let places = var("SERVE_DATA_DIR").map(|d| Path::new(&d).join("cli.json")).into_iter().chain([PathBuf::from(HOST_FILE)]);
    for file in places {
        let text = match fs::read(&file) {
            Ok(t) => t,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => continue,
            Err(_) => return Host::Locked,
        };
        // Half written, or of another version: as if it were not there.
        let Ok(h) = serde_json::from_slice::<HostFile>(&text) else { continue };
        if h.url.is_empty() || h.token.is_empty() {
            continue;
        }
        return Host::Found(Context {
            name: LOCAL.into(),
            url: h.url,
            token: h.token,
            org_id: h.organization.id,
            org_name: h.organization.name,
            user_name: h.user.name,
            user_email: h.user.email,
            from_host: true,
            public_url: h.public_url,
            ..Context::default()
        });
    }
    Host::None
}

pub fn host_context() -> Result<Context> {
    match host() {
        Host::Found(c) => Ok(c),
        Host::Locked => bail!(HOST_LOCKED),
        Host::None => bail!("this machine has no readable Serve login file ({HOST_FILE}): it is not a Serve server, or the CLI needs sudo to read it"),
    }
}

/// There is no login to use.
#[derive(Debug)]
pub struct NoLogin;
impl std::fmt::Display for NoLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Not signed in. Run serve login <url>")
    }
}
impl std::error::Error for NoLogin {}

/// Writes a file by way of another, so that it is never half there. Only its owner can read it.
pub fn write_private(path: &Path, text: &[u8]) -> Result {
    let dir = path.parent().context("The file has no folder")?;
    make_private_dir(dir)?;
    // Made with mode 0600.
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(text)?;
    tmp.persist(path)?;
    Ok(())
}

fn make_private_dir(dir: &Path) -> Result {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    Ok(b.create(dir)?)
}

fn pretty(v: &impl Serialize) -> Result<Vec<u8>> {
    let mut text = serde_json::to_vec_pretty(v)?;
    text.push(b'\n');
    Ok(text)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// $XDG_CONFIG_HOME/serve, else ~/.config/serve, and %AppData%\serve on Windows.
fn config_dir() -> Result<PathBuf> {
    let base = match var("XDG_CONFIG_HOME") {
        Some(x) => PathBuf::from(x),
        None if cfg!(windows) => var("AppData").map(PathBuf::from).context("%AppData% is not set")?,
        None => home().context("$HOME is not set")?.join(".config"),
    };
    Ok(base.join("serve"))
}

pub fn cache_dir() -> Option<PathBuf> {
    let base = match var("XDG_CACHE_HOME") {
        Some(x) => PathBuf::from(x),
        None if cfg!(windows) => PathBuf::from(var("LocalAppData")?),
        None if cfg!(target_os = "macos") => home()?.join("Library/Caches"),
        None => home()?.join(".cache"),
    };
    Some(base.join("serve"))
}

impl Config {
    pub fn load() -> Result<Self> {
        Self::load_file(&config_dir()?.join("config.json"))
    }

    fn load_file(path: &Path) -> Result<Self> {
        let found: Option<Self> = read_json(path).map_err(|e| anyhow!("the config file {} could not be read: {e:#}", path.display()))?;
        Ok(Self { path: path.to_owned(), ..found.unwrap_or_default() })
    }

    pub fn save(&self) -> Result {
        write_private(&self.path, &pretty(self)?).context("cannot save the login")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn find(&self, name: &str) -> Option<&Context> {
        self.contexts.iter().find(|c| c.name == name)
    }

    /// Adds a login, in place of the one of that name.
    pub fn put(&mut self, c: Context) {
        self.contexts.retain(|x| x.name != c.name);
        self.contexts.push(c);
        self.contexts.sort_by(|a, b| a.name.cmp(&b.name));
    }

    /// Removes a login. When it was the current one, another becomes it.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.contexts.len();
        self.contexts.retain(|c| c.name != name);
        if self.contexts.len() == before {
            return false;
        }
        if self.current == name {
            self.current = self.contexts.first().map(|c| c.name.clone()).unwrap_or_default();
        }
        true
    }

    /// A name for a login: the host, or host/organization when another organization has the host.
    pub fn name_for(&self, url: &str, org_id: &str, org_name: &str) -> String {
        if let Some(c) = self.contexts.iter().find(|c| is_same(&c.url, url) && c.org_id == org_id) {
            return c.name.clone();
        }
        let host = host_of(url);
        if self.find(&host).is_none() {
            return host;
        }
        let slug = org_name.to_lowercase().split_whitespace().collect::<Vec<_>>().join("-");
        let name = format!("{host}/{}", if slug.is_empty() { org_id } else { &slug });
        (2..).map(|i| format!("{name}-{i}")).fold_until_free(name.clone(), |n| self.find(n).is_none())
    }

    pub fn uses_host(&self) -> bool {
        self.host_auto_login.unwrap_or(true)
    }

    /// The login to use. A token only ever goes to the address it was saved with: the address in a folder's link helps to
    /// pick, and no more, since a repository of somebody else can name any host. In order: SERVE_TOKEN with SERVE_URL,
    /// --context, SERVE_CONTEXT, one for the link, the current one, the only one, and that of this machine.
    pub fn resolve(&self, asked: Option<&str>, link: Option<&str>) -> Result<Context> {
        if let Some(token) = var("SERVE_TOKEN") {
            let url = var("SERVE_URL").ok_or_else(|| usage("Set SERVE_URL with SERVE_TOKEN: the token is only sent to the address named in SERVE_URL"))?;
            return Ok(Context { name: "env".into(), url: address(&url)?, token, from_env: true, explicit: true, ..Context::default() });
        }
        let asked = asked.filter(|a| !a.is_empty()).map(str::to_owned).or_else(|| var("SERVE_CONTEXT"));
        if let Some(name) = asked {
            let c =
                if name == LOCAL { host_context()? } else { self.find(&name).cloned().ok_or_else(|| anyhow!("there is no context named \"{name}\". See `serve context ls`"))? };
            return Ok(Context { explicit: true, ..c });
        }
        let found = if self.uses_host() { host() } else { Host::None };
        let own = match &found {
            Host::Found(c) => Some(c),
            _ => None,
        };
        let current = if self.current == LOCAL { own } else { self.find(&self.current) };
        if let Some(url) = link
            && current.is_none_or(|c| !c.is_for(url))
            && let Some(c) = self.contexts.iter().chain(own).find(|c| c.is_for(url))
        {
            return Ok(c.clone());
        }
        let only = Some(&self.contexts).filter(|c| c.len() == 1).map(|c| &c[0]);
        match current.or(only).or(own) {
            Some(c) => Ok(c.clone()),
            None if found == Host::Locked => bail!(HOST_LOCKED),
            None => Err(NoLogin.into()),
        }
    }
}

trait FreeName {
    fn fold_until_free(self, first: String, is_free: impl Fn(&str) -> bool) -> String;
}
impl<I: Iterator<Item = String>> FreeName for I {
    fn fold_until_free(mut self, first: String, is_free: impl Fn(&str) -> bool) -> String {
        if is_free(&first) { first } else { self.find(|n| is_free(n)).unwrap_or(first) }
    }
}

/// A dashboard's address as it was typed, made whole: http for this machine and https for others, without /api/v1.
pub fn address(typed: &str) -> Result<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err(usage("the URL is empty"));
    }
    let host = typed.split([':', '/']).next().unwrap_or_default();
    let whole = if typed.contains("://") {
        typed.to_owned()
    } else if host == "localhost" || host == "127.0.0.1" || host.ends_with(".localhost") {
        format!("http://{typed}")
    } else {
        format!("https://{typed}")
    };
    let mut url = Url::parse(&whole)
        .ok()
        .filter(|u| u.has_host() && matches!(u.scheme(), "http" | "https"))
        .ok_or_else(|| usage(format!("\"{whole}\" is not a valid address. Use one like https://serve.example.com")))?;
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_owned();
    let lower = path.to_lowercase();
    let cut = ["/api/v1", "/api"].iter().find(|s| lower.ends_with(**s)).map_or(path.len(), |s| path.len() - s.len());
    url.set_path(&path[..cut]);
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// host:port of an address.
pub fn host_of(url: &str) -> String {
    Url::parse(url).ok().and_then(|u| Some(format!("{}{}", u.host_str()?, u.port().map(|p| format!(":{p}")).unwrap_or_default()))).unwrap_or_else(|| url.to_owned())
}

fn is_same(a: &str, b: &str) -> bool {
    a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
}

/* The link of a folder */

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Link {
    pub url: String,
    pub project_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub project_name: String,
    pub environment_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub environment_name: String,
    pub service_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub service_name: String,
    #[serde(rename = "organizationId", skip_serializing_if = "String::is_empty")]
    pub org_id: String,
    #[serde(rename = "organizationName", skip_serializing_if = "String::is_empty")]
    pub org_name: String,
    /// The person agreed that uploads to an app from git are for once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub one_off_ok: bool,
    /// The folder it is in.
    #[serde(skip)]
    pub dir: PathBuf,
}

pub const LINK_DIR: &str = ".serve";

fn link_path(dir: &Path) -> PathBuf {
    dir.join(LINK_DIR).join("project.json")
}

impl Link {
    /// The link of a folder or of one above it, as git looks for .git.
    pub fn find(dir: &Path) -> Option<Self> {
        let start = std::path::absolute(dir).ok()?;
        let home = home();
        for at in start.ancestors() {
            // One in the home folder counts only there: made by accident, it would link all that is in it.
            if at != start && Some(at) == home.as_deref() {
                return None;
            }
            if let Ok(Some(link)) = read_json::<Self>(&link_path(at)) {
                return Some(Self { dir: at.to_owned(), ..link });
            }
        }
        None
    }

    /// Saves it in its folder. True: git was told to leave it out.
    pub fn save(&self) -> Result<bool> {
        fs::create_dir_all(self.dir.join(LINK_DIR)).and_then(|()| fs::write(link_path(&self.dir), pretty(self).unwrap_or_default())).context("cannot save the link")?;
        self.keep_from_git()
    }

    pub fn remove(&self) -> Result {
        fs::remove_file(link_path(&self.dir))?;
        // Only when nothing else is in it.
        let _ = fs::remove_dir(self.dir.join(LINK_DIR));
        Ok(())
    }

    fn keep_from_git(&self) -> Result<bool> {
        if !self.dir.ancestors().any(|d| d.join(".git").exists()) {
            return Ok(false);
        }
        let path = self.dir.join(".gitignore");
        let mut text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        if text.lines().any(|l| matches!(l.trim(), ".serve" | ".serve/" | "/.serve" | "/.serve/")) {
            return Ok(false);
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        fs::write(&path, text + ".serve/\n")?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(name: &str, url: &str, org: &str) -> Context {
        Context { name: name.into(), url: url.into(), token: format!("t-{name}"), org_id: org.into(), ..Context::default() }
    }

    #[test]
    fn makes_an_address_whole() {
        let ok = [
            ("serve.example.com", "https://serve.example.com"),
            ("localhost:3000/", "http://localhost:3000"),
            ("app.localhost", "http://app.localhost"),
            (" https://a.test/api/v1/?x=1#y ", "https://a.test"),
            ("https://a.test/serve/api", "https://a.test/serve"),
            ("http://10.0.0.1:8000", "http://10.0.0.1:8000"),
        ];
        for (typed, whole) in ok {
            assert_eq!(address(typed).unwrap(), whole);
        }
        assert!(["", "ftp://a.test", "https://"].iter().all(|a| address(a).is_err()));
        assert_eq!((host_of("https://a.test:8443/x"), host_of("nonsense")), ("a.test:8443".into(), "nonsense".into()));
    }

    #[test]
    fn keeps_logins_for_their_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep/config.json");
        let mut c = Config::load_file(&path).unwrap();
        c.put(context("b", "https://b.test", "o"));
        c.put(context("a", "https://a.test", "o"));
        c.put(Context { org_name: "New".into(), ..context("b", "https://b.test", "o") });
        c.current = "b".into();
        c.save().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let mut again = Config::load_file(&path).unwrap();
        assert_eq!(again.contexts.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(again.find("b").unwrap().org_name, "New");
        assert!(again.remove("b") && !again.remove("b") && again.current == "a");
        fs::write(&path, "{").unwrap();
        assert!(Config::load_file(&path).is_err());
    }

    #[test]
    fn names_a_login() {
        let mut c = Config::default();
        assert_eq!(c.name_for("https://a.test", "1", "My Shop"), "a.test");
        c.put(context("a.test", "https://a.test", "1"));
        assert_eq!(c.name_for("https://A.test/", "1", "x"), "a.test");
        assert_eq!(c.name_for("https://a.test", "2", "My Shop"), "a.test/my-shop");
        c.put(context("a.test/my-shop", "https://a.test", "2"));
        assert_eq!(c.name_for("https://a.test", "3", "My Shop"), "a.test/my-shop-2");
    }

    #[test]
    fn picks_a_login() {
        let c = Config {
            contexts: vec![context("a", "https://a.test", "1"), context("b", "https://b.test", "1")],
            current: "a".into(),
            host_auto_login: Some(false),
            ..Config::default()
        };
        let name = |asked, link| c.resolve(asked, link).unwrap().name;
        assert_eq!(name(None, None), "a");
        assert_eq!(name(None, Some("https://b.test/")), "b");
        // Nothing of ours is for that address: the caller says so, and its token does not go there.
        assert_eq!(name(None, Some("https://c.test")), "a");
        assert_eq!(name(Some("b"), Some("https://a.test")), "b");
        assert!(c.resolve(Some("b"), None).unwrap().explicit && c.resolve(Some("x"), None).is_err());
        let none = Config { host_auto_login: Some(false), ..Config::default() };
        assert!(none.resolve(None, None).unwrap_err().is::<NoLogin>());
    }

    #[test]
    fn links_a_folder() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("app");
        fs::create_dir_all(dir.join("src/deep")).unwrap();
        fs::create_dir(dir.join(".git")).unwrap();
        fs::write(dir.join(".gitignore"), "dist").unwrap();
        let link = Link { url: "https://a.test".into(), service_id: "s".into(), dir: dir.clone(), ..Link::default() };
        assert!(link.save().unwrap() && !link.save().unwrap());
        assert_eq!(fs::read_to_string(dir.join(".gitignore")).unwrap(), "dist\n.serve/\n");
        assert_eq!(Link::find(&dir.join("src/deep")).unwrap(), link);
        link.remove().unwrap();
        assert!(Link::find(&dir).is_none() && !dir.join(LINK_DIR).exists());
    }
}
