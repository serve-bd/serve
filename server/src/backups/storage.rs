//! Where backups are copied to. An S3 bucket, or a folder on an SFTP, FTPS or WebDAV server. The same settings with
//! other meanings: `endpoint` is the server's address, `bucket` the folder, `access_key_id` the person and `secret`
//! the password (or a private key, for SFTP).

use std::{
    borrow::Cow,
    net::{IpAddr, SocketAddr},
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context as Cx, Poll},
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::TryStreamExt;
use reqwest::{Body, Method, Response, StatusCode};
use russh::{
    client::{self, AuthResult, Handle},
    keys::{HashAlg, PrivateKeyWithHashAlg, decode_secret_key},
};
use russh_sftp::{client::SftpSession, protocol::StatusCode as SftpCode};
use rustls_pki_types::{CertificateDer, ServerName, pem::PemObject};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use sqlx::FromRow;
use suppaftp::{
    FtpError, Status,
    tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream},
    types::FileType,
};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf, copy},
    net::TcpStream,
    time::timeout,
};
use tokio_util::io::{ReaderStream, StreamReader};
use url::Url;

use crate::{
    App,
    common::net::{self, Trust, component},
    machine::Reader,
};

const TEST: &str = ".serve-write-test";
const ANSWER: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, FromRow)]
pub struct Storage {
    pub kind: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    #[sqlx(rename = "secret_access_key")]
    pub secret: String,
    pub path_prefix: String,
    /// SFTP: the server's key. FTPS and WebDAV: the certificate that was accepted as it is.
    pub host_key: Option<String>,
    /// Only on public addresses: storage of an organization that is not Root.
    #[sqlx(skip)]
    pub public_only: bool,
}

/// A file in the storage: what it holds, and its size where the server tells.
pub struct Found {
    pub body: Reader,
    pub size: Option<u64>,
}

impl Storage {
    /// A saved one, with its secret opened.
    pub async fn load(app: &App, id: &str) -> anyhow::Result<Option<Self>> {
        let row: Option<(String, Self)> =
            sqlx::query_as::<_, Owned>("select * from s3_destination where id = $1").bind(id).fetch_optional(&app.db).await?.map(|o| (o.organization_id, o.storage));
        let Some((organization, mut s)) = row else { return Ok(None) };
        s.secret = app.cipher.decrypt(&s.secret).context("The storage's secret cannot be read: the encryption key is another one.")?;
        s.public_only = crate::common::settings::root_organization(&app.db).await?.as_ref() != Some(&organization);
        Ok(Some(s))
    }

    /// What to call it in a log.
    pub fn label(&self) -> String {
        if self.kind == "s3" {
            return format!("S3 bucket {}", self.bucket);
        }
        let place = self.endpoint.split_once("://").map_or(self.endpoint.as_str(), |(_, r)| r);
        format!("{} on {}", self.bucket, place.split('/').next().unwrap_or_default())
    }

    /// Where a key is on a server. It never leads out of the folder.
    fn place(&self, key: &str) -> anyhow::Result<String> {
        let parts: Vec<&str> = key.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        if parts.is_empty() || parts.contains(&"..") || key.contains(['\0', '\r', '\n']) {
            bail!("That is not a path in the backup storage.");
        }
        let folder = self.bucket.trim_end_matches('/');
        // A folder that is only "/" is the top.
        Ok(if folder.is_empty() && self.bucket.is_empty() { parts.join("/") } else { format!("{folder}/{}", parts.join("/")) })
    }

    /// The server's name, address and port, looked up and checked once.
    async fn server(&self, port: u16) -> anyhow::Result<(String, SocketAddr)> {
        let url = Url::parse(&self.endpoint).context("The storage's address cannot be read.")?;
        let name = url.host_str().unwrap_or_default().trim_matches(['[', ']']).to_owned();
        let port = url.port().unwrap_or(port);
        let found = net::addresses(&name).await.with_context(|| format!("Could not resolve {name}"))?;
        if self.public_only && found.iter().any(|ip| net::is_private(*ip)) {
            bail!("The storage address is on a private network.");
        }
        let ip = found.first().with_context(|| format!("Could not resolve {name}"))?;
        Ok((name, SocketAddr::new(*ip, port)))
    }

    /// Puts a file into the storage.
    pub async fn upload(&self, key: &str, file: &Path) -> anyhow::Result<()> {
        let size = fs::metadata(file).await?.len();
        let from = fs::File::open(file).await?;
        match self.kind.as_str() {
            "sftp" => self.sftp_put(&self.place(key)?, from, size).await,
            "ftps" => self.ftp_put(&self.place(key)?, from, size).await,
            "webdav" => self.dav_put(&self.place(key)?, from, size).await,
            _ => self.s3(Method::PUT, key, Some((from, size))).await.map(drop),
        }
        .map_err(|e| self.explained(e))
    }

    /// Opens a file; None when it is not there. A connection that breaks is an error, never a short file.
    pub async fn open(&self, key: &str) -> anyhow::Result<Option<Found>> {
        let found = match self.kind.as_str() {
            "sftp" => self.sftp_get(&self.place(key)?).await,
            "ftps" => self.ftp_get(&self.place(key)?).await,
            "webdav" => self.dav(Method::GET, &self.place(key)?, None).await.and_then(|r| r.map(body).transpose()),
            _ => self.s3(Method::GET, key, None).await.and_then(|r| r.map(body).transpose()),
        }
        .map_err(|e| self.explained(e))?;
        Ok(found.map(|f| match f.size {
            Some(left) => Found { body: Box::new(Whole { from: f.body, left }), size: f.size },
            None => f,
        }))
    }

    /// Gets a file. It appears under its name only when all of it is there.
    pub async fn download(&self, key: &str, file: &Path) -> anyhow::Result<()> {
        let part = file.with_extension("part");
        let got = async {
            let mut found = self.open(key).await?.context("Backup not found in the storage")?;
            let mut to = fs::File::create(&part).await?;
            copy(&mut found.body, &mut to).await?;
            to.sync_all().await?;
            fs::rename(&part, file).await?;
            anyhow::Ok(())
        };
        let done = got.await;
        if done.is_err() {
            let _ = fs::remove_file(&part).await;
        }
        done
    }

    /// Deletes a file; one that is gone already is fine.
    pub async fn delete(&self, key: &str) -> anyhow::Result<()> {
        match self.kind.as_str() {
            "sftp" => {
                let s = self.sftp().await?;
                match s.files.remove_file(self.place(key)?).await {
                    Err(e) if !is_missing(&e) => Err(e.into()),
                    _ => Ok(()),
                }
            }
            "ftps" => {
                let mut ftp = self.ftp().await?;
                match ftp.rm(self.place(key)?).await {
                    Err(FtpError::UnexpectedResponse(r)) if r.status == Status::FileUnavailable => Ok(()),
                    done => done.map_err(Into::into),
                }
            }
            "webdav" => self.dav(Method::DELETE, &self.place(key)?, None).await.map(drop),
            _ => self.s3(Method::DELETE, key, None).await.map(drop),
        }
        .map_err(|e| self.explained(e))
    }

    /// Whether it works. S3 is asked for a list; the others get a small file, as a backup does. Returns what
    /// to keep of the server: its key for SFTP, or with `trust` the certificate it shows now.
    pub async fn test(&self, trust: bool) -> anyhow::Result<Option<String>> {
        if self.kind == "s3" {
            return self.s3_list().await.map(|()| None);
        }
        let mut s = self.clone();
        if self.kind == "sftp" && (trust || self.host_key.is_none()) {
            s.host_key = Some(self.shown_key().await?);
        } else if trust && (self.kind == "ftps" || self.endpoint.starts_with("https:")) {
            s.host_key = Some(self.shown_certificate().await?);
        }
        let file = std::env::temp_dir().join(format!("serve-storage-{}", crate::common::ids::new_id()));
        const TEXT: &str = "Serve checks that it can write here.\n";
        fs::write(&file, TEXT).await?;
        let sent = s.upload(TEST, &file).await;
        fs::remove_file(&file).await?;
        sent?;
        let mut back = String::new();
        s.open(TEST).await?.context("The file is not there after it was sent.")?.body.read_to_string(&mut back).await?;
        if back != TEXT {
            bail!("The file came back different from what was sent.");
        }
        s.delete(TEST).await?;
        Ok(s.host_key)
    }

    /// Says what to do about a certificate that is not trusted.
    fn explained(&self, e: anyhow::Error) -> anyhow::Error {
        let text = format!("{e:#}");
        if self.kind == "sftp" || !text.contains("certificate") {
            return e;
        }
        if self.host_key.is_some() {
            return anyhow!("The server shows another certificate than the one you accepted. If you changed it, edit this storage and save it again.");
        }
        anyhow!("The server's certificate is not trusted ({text}). If it signs its own, turn on Trust its certificate.")
    }

    fn trust(&self) -> anyhow::Result<Trust> {
        Ok(match &self.host_key {
            Some(pem) => Trust::Only(CertificateDer::from_pem_slice(pem.as_bytes()).map_err(|_| anyhow!("The saved certificate cannot be read."))?),
            None => Trust::Public,
        })
    }

    /// The certificate a server shows, before any password is sent to it.
    async fn shown_certificate(&self) -> anyhow::Result<String> {
        let shown = Arc::new(Mutex::new(None));
        let config = net::tls_with(Trust::Any(Some(shown.clone())))?;
        if self.kind == "ftps" {
            self.ftp_connect(config).await?;
        } else {
            let (name, address) = self.server(443).await?;
            let tcp = timeout(Duration::from_secs(20), TcpStream::connect(address)).await.context("The server did not answer in time.")??;
            let name = ServerName::try_from(name)?;
            timeout(Duration::from_secs(20), tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp)).await.context("The server did not answer in time.")??;
        }
        let der = shown.lock().expect("nothing panics while it is held").take().context("The server shows no certificate.")?;
        let text = STANDARD.encode(&der);
        let lines: Vec<&str> = text.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).expect("base64 is ASCII")).collect();
        Ok(format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", lines.join("\n")))
    }

    fn http(&self, trust: Trust) -> anyhow::Result<reqwest::Client> {
        net::client_with(!self.public_only, trust)
    }

    /* S3 */

    fn bucket(&self) -> anyhow::Result<Bucket> {
        let endpoint = if self.endpoint.contains("://") { self.endpoint.clone() } else { format!("https://{}", self.endpoint) };
        let url = Url::parse(&endpoint).context("The storage address must be http or https.")?;
        self.check_literal(&url)?;
        let region = if self.region.is_empty() { "auto" } else { &self.region };
        Bucket::new(url, UrlStyle::Path, self.bucket.clone(), region.to_owned()).map_err(|e| anyhow!("The storage address must be http or https: {e}"))
    }

    /// An IP address in a URL is not looked up, so nothing else would check it.
    fn check_literal(&self, url: &Url) -> anyhow::Result<()> {
        let ip = url.host_str().and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok());
        if self.public_only && ip.is_some_and(net::is_private) { bail!("The storage address is on a private network.") } else { Ok(()) }
    }

    fn login(&self) -> Credentials {
        Credentials::new(self.access_key_id.clone(), self.secret.clone())
    }

    async fn s3_send(&self, method: Method, url: Url, file: Option<(fs::File, u64)>) -> anyhow::Result<Option<Response>> {
        let mut ask = self.http(Trust::Public)?.request(method.clone(), url);
        if let Some((file, size)) = file {
            ask = ask.header("content-length", size).body(Body::wrap_stream(ReaderStream::with_capacity(file, 256 * 1024)));
        }
        let res = answer(ask.send()).await?;
        if res.status().is_success() {
            return Ok(Some(res));
        }
        if res.status() == StatusCode::NOT_FOUND && method != Method::PUT {
            return Ok(None);
        }
        let status = res.status().as_u16();
        let text = String::from_utf8_lossy(&net::read(res, 64 * 1024).await.unwrap_or_default()).into_owned();
        let tag = |name: &str| Some(text.split_once(&format!("<{name}>"))?.1.split_once("</")?.0.to_owned());
        let (code, said) = (tag("Code").map(|c| format!(" {c}")), tag("Message").map(|m| format!(" — {m}")));
        bail!("S3 {method} failed: {status}{}{}", code.unwrap_or_default(), said.unwrap_or_default())
    }

    async fn s3(&self, method: Method, key: &str, file: Option<(fs::File, u64)>) -> anyhow::Result<Option<Response>> {
        let (bucket, login) = (self.bucket()?, self.login());
        // Checked when the request begins; a long upload goes on after it.
        let valid = Duration::from_secs(15 * 60);
        let url = match method {
            Method::PUT => bucket.put_object(Some(&login), key).sign(valid),
            Method::DELETE => bucket.delete_object(Some(&login), key).sign(valid),
            _ => bucket.get_object(Some(&login), key).sign(valid),
        };
        self.s3_send(method, url, file).await
    }

    async fn s3_list(&self) -> anyhow::Result<()> {
        let (bucket, login) = (self.bucket()?, self.login());
        let mut action = bucket.get_object(Some(&login), "");
        for (k, v) in [("list-type", "2"), ("max-keys", "1")] {
            action.query_mut().insert(Cow::Borrowed(k), Cow::Borrowed(v));
        }
        self.s3_send(Method::GET, action.sign(Duration::from_secs(300)), None).await?.context("Bucket not found")?;
        Ok(())
    }

    /* SFTP */

    async fn sftp_open(&self, known: Option<String>) -> anyhow::Result<(Handle<Checks>, Arc<Mutex<Option<String>>>)> {
        let (name, address) = self.server(22).await?;
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(15));
        config.keepalive_max = 4;
        config.nodelay = true;
        let shown = Arc::new(Mutex::new(None));
        let checks = Checks { known, shown: shown.clone() };
        let handle = match timeout(Duration::from_secs(20), client::connect(Arc::new(config), address, checks)).await {
            Err(_) => bail!("The server did not answer in time."),
            Ok(Err(russh::Error::UnknownKey)) => {
                bail!("The server shows another host key than before. If you changed the server, edit this storage and accept its new host key.")
            }
            Ok(done) => done.with_context(|| format!("Could not connect to {name}"))?,
        };
        Ok((handle, shown))
    }

    async fn shown_key(&self) -> anyhow::Result<String> {
        let (_handle, shown) = self.sftp_open(None).await?;
        let shown = shown.lock().expect("nothing panics while it is held").take();
        shown.context("The server shows no host key.")
    }

    async fn sftp(&self) -> anyhow::Result<Sftp> {
        let known = self.host_key.clone().context("Test this storage first: its host key is not known yet.")?;
        let (mut handle, _) = self.sftp_open(Some(known)).await?;
        let person = self.access_key_id.as_str();
        let refused = || anyhow!("The server refused the user name or the password or key.");
        let entered = if self.secret.contains("-----BEGIN") {
            let key = decode_secret_key(&self.secret, None).map_err(|e| anyhow!("The private key cannot be read: {e}"))?;
            let hash = handle.best_supported_rsa_hash().await.ok().flatten().unwrap_or(Some(HashAlg::Sha512));
            handle.authenticate_publickey(person, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?.success()
        } else {
            match handle.authenticate_password(person, &self.secret).await? {
                AuthResult::Success => true,
                // Some servers take the password only as an answer to a question.
                AuthResult::Failure { .. } => self.answer_questions(&mut handle).await.unwrap_or(false),
            }
        };
        if !entered {
            return Err(refused());
        }
        let channel = handle.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await.map_err(|e| anyhow!("The server offers no SFTP: {e}"))?;
        let files = SftpSession::new(channel.into_stream()).await.map_err(|e| anyhow!("The server offers no SFTP: {e}"))?;
        files.set_timeout(ANSWER.as_secs());
        Ok(Sftp { files, _connection: handle })
    }

    async fn answer_questions(&self, handle: &mut Handle<Checks>) -> anyhow::Result<bool> {
        use client::KeyboardInteractiveAuthResponse as Asked;
        let mut asked = handle.authenticate_keyboard_interactive_start(self.access_key_id.as_str(), None).await?;
        for _ in 0..5 {
            asked = match asked {
                Asked::Success => return Ok(true),
                Asked::Failure { .. } => return Ok(false),
                Asked::InfoRequest { prompts, .. } => handle.authenticate_keyboard_interactive_respond(vec![self.secret.clone(); prompts.len()]).await?,
            };
        }
        Ok(false)
    }

    async fn sftp_put(&self, to: &str, mut from: fs::File, size: u64) -> anyhow::Result<()> {
        let s = self.sftp().await?;
        for folder in above(to) {
            // It is there already, mostly; the file itself tells when it is not.
            let _ = s.files.create_dir(folder).await;
        }
        let sent = async {
            let mut file = s.files.create(to).await?;
            copy(&mut from, &mut file).await?;
            file.shutdown().await?;
            let arrived = s.files.metadata(to).await?.size.unwrap_or(size);
            if arrived == size { anyhow::Ok(()) } else { bail!("Only {arrived} of {size} bytes arrived.") }
        }
        .await;
        if sent.is_err() {
            let _ = s.files.remove_file(to).await;
        }
        sent
    }

    async fn sftp_get(&self, from: &str) -> anyhow::Result<Option<Found>> {
        let s = self.sftp().await?;
        let size = match s.files.metadata(from).await {
            Ok(m) => m.size,
            Err(e) if is_missing(&e) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let file = s.files.open(from).await?;
        Ok(Some(Found { body: Box::new(Held { from: file, _with: s }), size }))
    }

    /* FTPS */

    /// An encrypted connection, before anyone signs in.
    async fn ftp_connect(&self, tls: rustls::ClientConfig) -> anyhow::Result<AsyncRustlsFtpStream> {
        let (name, address) = self.server(21).await?;
        let connector = AsyncRustlsConnector::from(tokio_rustls::TlsConnector::from(Arc::new(tls)));
        let open = async {
            let tcp = TcpStream::connect(address).await?;
            // Port 990 speaks TLS from the first byte.
            let mut ftp = if address.port() == 990 {
                let mut ftp = AsyncRustlsFtpStream::connect_secure_implicit_with_stream(tcp, connector, &name).await?;
                ftp.custom_command("PBSZ 0", &[Status::CommandOk]).await?;
                ftp.custom_command("PROT P", &[Status::CommandOk]).await?;
                ftp
            } else {
                AsyncRustlsFtpStream::connect_with_stream(tcp).await?.into_secure(connector, &name).await?
            };
            // Files go to the same server, whatever address it names: a NAS often names its private one.
            ftp.set_passive_nat_workaround(true);
            anyhow::Ok(ftp)
        };
        timeout(Duration::from_secs(30), open).await.context("The server did not answer in time.")?
    }

    async fn ftp(&self) -> anyhow::Result<AsyncRustlsFtpStream> {
        let mut ftp = self.ftp_connect(net::tls_with(self.trust()?)?).await?;
        match ftp.login(self.access_key_id.as_str(), self.secret.as_str()).await {
            Err(FtpError::UnexpectedResponse(r)) if r.status == Status::NotLoggedIn => bail!("The server refused the user name or the password."),
            done => done?,
        }
        ftp.transfer_type(FileType::Binary).await?;
        Ok(ftp)
    }

    async fn ftp_put(&self, to: &str, mut from: fs::File, size: u64) -> anyhow::Result<()> {
        let mut ftp = self.ftp().await?;
        for folder in above(to) {
            let _ = ftp.mkdir(folder).await;
        }
        let sent = async {
            let mut stream = ftp.put_with_stream(to).await?;
            copy(&mut from, &mut stream).await?;
            stream.finish().await?;
            // Not every server tells.
            let arrived = ftp.size(to).await.map_or(size, |n| n as u64);
            if arrived == size { anyhow::Ok(()) } else { bail!("Only {arrived} of {size} bytes arrived.") }
        }
        .await;
        if sent.is_err() {
            let _ = ftp.rm(to).await;
        }
        let _ = ftp.quit().await;
        sent
    }

    async fn ftp_get(&self, from: &str) -> anyhow::Result<Option<Found>> {
        let mut ftp = self.ftp().await?;
        let size = ftp.size(from).await.ok().map(|n| n as u64);
        let stream = match ftp.retr_as_stream(from).await {
            Err(FtpError::UnexpectedResponse(r)) if r.status == Status::FileUnavailable => return Ok(None),
            stream => stream?,
        };
        Ok(Some(Found { body: Box::new(Held { from: stream, _with: ftp }), size }))
    }

    /* WebDAV */

    async fn dav(&self, method: Method, at: &str, file: Option<(fs::File, u64)>) -> anyhow::Result<Option<Response>> {
        let base = Url::parse(&self.endpoint).context("The storage's address cannot be read.")?;
        self.check_literal(&base)?;
        let path: Vec<Cow<'_, str>> = at.trim_start_matches('/').split('/').map(|p| component(p).into()).collect();
        let url = format!("{}{}/{}", base.origin().ascii_serialization(), base.path().trim_end_matches('/'), path.join("/"));
        let mut ask = self.http(self.trust()?)?.request(method.clone(), url).basic_auth(&self.access_key_id, Some(&self.secret));
        if let Some((file, size)) = file {
            ask = ask.header("content-length", size).header("content-type", "application/octet-stream").body(Body::wrap_stream(ReaderStream::with_capacity(file, 256 * 1024)));
        }
        let res = answer(ask.send()).await?;
        let status = res.status();
        if status.is_success() {
            return Ok(Some(res));
        }
        let why = match status.as_u16() {
            404 if matches!(method, Method::GET | Method::DELETE) => return Ok(None),
            401 => "the user name or password is wrong".to_owned(),
            507 => "the storage is full".into(),
            413 => "the server does not take files this large".into(),
            300..=399 => format!("the address moved to {}", res.headers().get("location").and_then(|l| l.to_str().ok()).unwrap_or("another one")),
            _ => status.canonical_reason().unwrap_or_default().into(),
        };
        Err(Dav(status.as_u16(), format!("WebDAV {method} failed: {}{}", status.as_u16(), if why.is_empty() { why } else { format!(" ({why})") })).into())
    }

    async fn dav_put(&self, to: &str, file: fs::File, size: u64) -> anyhow::Result<()> {
        let make = Method::from_bytes(b"MKCOL").expect("a valid method");
        for folder in above(to) {
            match self.dav(make.clone(), &format!("{folder}/"), None).await {
                // Any other refusal means that it is there.
                Err(e) if e.downcast_ref::<Dav>().is_none_or(|d| d.0 == 401) => return Err(e),
                _ => {}
            }
        }
        let sent = self.dav(Method::PUT, to, Some((file, size))).await;
        if sent.is_err() {
            let _ = self.dav(Method::DELETE, to, None).await;
        }
        sent.map(drop)
    }
}

#[derive(FromRow)]
struct Owned {
    organization_id: String,
    #[sqlx(flatten)]
    storage: Storage,
}

#[derive(Debug, thiserror::Error)]
#[error("{1}")]
struct Dav(u16, String);

/// The folders above a file, the outermost first.
fn above(file: &str) -> Vec<&str> {
    file.match_indices('/').map(|(i, _)| &file[..i]).filter(|f| !f.is_empty()).collect()
}

/// A file may take hours, but the server has to begin its answer.
async fn answer(sent: impl Future<Output = reqwest::Result<Response>>) -> anyhow::Result<Response> {
    sent.await.map_err(|e| anyhow!(net::reason(&e)))
}

fn body(res: Response) -> anyhow::Result<Found> {
    let size = res.content_length();
    Ok(Found { body: Box::new(StreamReader::new(res.bytes_stream().map_err(std::io::Error::other))), size })
}

fn is_missing(e: &russh_sftp::client::error::Error) -> bool {
    matches!(e, russh_sftp::client::error::Error::Status(s) if s.status_code == SftpCode::NoSuchFile)
}

struct Checks {
    known: Option<String>,
    shown: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Checks {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let key = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let same = self.known.as_ref().is_none_or(|k| *k == key);
        *self.shown.lock().expect("nothing panics while it is held") = Some(key);
        if same { Ok(true) } else { Err(russh::Error::UnknownKey) }
    }
}

struct Sftp {
    files: SftpSession,
    /// The files are gone when this is.
    _connection: Handle<Checks>,
}

/// Reads from something that needs something else to stay.
struct Held<R, W> {
    from: R,
    _with: W,
}

impl<R: AsyncRead + Unpin, W: Unpin> AsyncRead for Held<R, W> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Cx<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.from).poll_read(cx, buf)
    }
}

/// Ends with an error when less came than was announced.
struct Whole {
    from: Reader,
    left: u64,
}

impl AsyncRead for Whole {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Cx<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        std::task::ready!(Pin::new(&mut self.from).poll_read(cx, buf))?;
        let came = (buf.filled().len() - before) as u64;
        if came == 0 && self.left > 0 && buf.remaining() > 0 {
            return Poll::Ready(Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "The connection to the storage broke before the whole file came.")));
        }
        self.left = self.left.saturating_sub(came);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage(kind: &str, endpoint: &str, bucket: &str) -> Storage {
        Storage {
            kind: kind.into(),
            endpoint: endpoint.into(),
            region: String::new(),
            bucket: bucket.into(),
            access_key_id: "serve".into(),
            secret: "secret-password".into(),
            path_prefix: String::new(),
            host_key: None,
            public_only: false,
        }
    }

    #[test]
    fn places() {
        let s = storage("sftp", "sftp://x", "backups/");
        assert_eq!(s.place("a//b/./c").unwrap(), "backups/a/b/c");
        assert_eq!(storage("sftp", "sftp://x", "/").place("a").unwrap(), "/a");
        for bad in ["", "../a", "a/../b", "a\nb", "."] {
            assert!(s.place(bad).is_err(), "{bad:?}");
        }
        assert_eq!(above("/a/b/c"), ["/a", "/a/b"]);
        assert_eq!((s.label().as_str(), storage("s3", "https://s3.x", "b").label().as_str()), ("backups/ on x", "S3 bucket b"));
    }

    #[tokio::test]
    async fn short_files_are_errors() {
        let mut out = Vec::new();
        assert!(Whole { from: Box::new(&b"abc"[..]), left: 4 }.read_to_end(&mut out).await.is_err());
        out.clear();
        assert_eq!(Whole { from: Box::new(&b"abc"[..]), left: 3 }.read_to_end(&mut out).await.unwrap(), 3);
    }

    /// Needs `tests/storage.sh up`: real servers of each kind, on this machine only.
    #[tokio::test]
    #[ignore = "needs servers"]
    async fn every_kind() {
        let _ = crate::common::net::crypto().install_default();
        let dir = std::env::temp_dir().join(format!("serve-storage-test-{}", crate::common::ids::new_id()));
        fs::create_dir(&dir).await.unwrap();
        let (file, back) = (dir.join("a"), dir.join("b"));
        let data: Vec<u8> = (0..9_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        fs::write(&file, &data).await.unwrap();
        for (mut s, trust) in [
            (Storage { region: "us-east-1".into(), ..storage("s3", "http://127.0.0.1:19000", "serve") }, false),
            (storage("sftp", "sftp://127.0.0.1:19022", "upload/backups"), false),
            (storage("ftps", "ftps://127.0.0.1:19021", "backups"), true),
            (storage("webdav", "http://127.0.0.1:19080", "backups"), false),
        ] {
            let kind = s.kind.clone();
            if trust {
                let e = s.test(false).await.unwrap_err().to_string();
                assert!(e.contains("turn on Trust its certificate"), "{kind}: {e}");
            }
            s.host_key = s.test(trust).await.unwrap_or_else(|e| panic!("{kind}: {e:#}"));
            assert_eq!(s.host_key.is_some(), trust || kind == "sftp", "{kind}");
            let key = "org/a file+1/x.dump";
            s.upload(key, &file).await.unwrap_or_else(|e| panic!("{kind}: {e:#}"));
            s.download(key, &back).await.unwrap_or_else(|e| panic!("{kind}: {e:#}"));
            assert!(fs::read(&back).await.unwrap() == data, "{kind}");
            assert_eq!(s.open(key).await.unwrap().unwrap().size, Some(data.len() as u64), "{kind}");
            s.delete(key).await.unwrap_or_else(|e| panic!("{kind}: {e:#}"));
            s.delete(key).await.unwrap_or_else(|e| panic!("{kind} again: {e:#}"));
            assert!(s.open(key).await.unwrap().is_none(), "{kind}");
            assert!(s.download(key, &back).await.is_err());
            // Another password, another server key, and an address other organizations may not use.
            let wrong = Storage { secret: "wrong-password".into(), ..s.clone() };
            assert!(wrong.test(false).await.is_err(), "{kind} took a wrong password");
            let private = Storage { public_only: true, ..s.clone() };
            assert!(private.test(false).await.unwrap_err().to_string().contains("private"), "{kind}");
            if kind == "sftp" {
                let other = Storage { host_key: Some("SHA256:x".into()), ..s.clone() };
                assert!(other.test(false).await.unwrap_err().to_string().contains("another host key"));
            }
            if kind == "ftps" {
                let pem = rcgen::generate_simple_self_signed(["x".to_owned()]).unwrap().cert.pem();
                let e = Storage { host_key: Some(pem), ..s.clone() }.test(false).await.unwrap_err().to_string();
                assert!(e.contains("another certificate"), "{e}");
            }
        }
        fs::remove_dir_all(&dir).await.unwrap();
    }
}
