//! SSH connections that are kept open and shared. Every Docker request, command and terminal is a channel, so only
//! the first pays for the handshake. A server allows about ten channels per connection, so each one gets a few
//! connections, opened as they are needed.

use std::{
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail};
use russh::{
    Channel, ChannelMsg, ChannelStream, Disconnect,
    client::{self, AuthResult, Handle, Msg},
    keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, decode_secret_key},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf, copy},
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, oneshot},
    time::{sleep, timeout},
};

use super::process::{Exit, Process};

const IDLE: Duration = Duration::from_secs(300);
/// Below the ten sshd allows unless it is told otherwise.
const CHANNELS: usize = 8;
const CONNECTIONS: usize = 4;

#[derive(Clone, PartialEq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// The key file's text.
    pub private_key: String,
    /// The server's own key, "<type> <base64>", kept from the first connection.
    pub host_key: Option<String>,
}

struct Checks {
    known: Option<String>,
    shown: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Checks {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let mut key = key.public_key().to_owned();
        key.set_comment("");
        let key = key.to_openssh().map_err(|_| russh::Error::UnknownKey)?.trim().to_owned();
        let same = self.known.as_ref().is_none_or(|k| *k == key);
        *self.shown.lock().expect("nothing panics while it is held") = Some(key);
        Ok(same)
    }
}

struct Connection {
    handle: Handle<Checks>,
    free: Arc<Semaphore>,
    used: Mutex<Instant>,
}

impl Connection {
    fn is_open(&self) -> bool {
        !self.handle.is_closed()
    }
}

/// The connections to one server.
pub struct Pool {
    target: Target,
    open: AsyncMutex<Vec<Arc<Connection>>>,
}

/// Said when the server shows another key than the first time.
pub const KEY_CHANGED: &str = "The server's SSH host key changed since it was added. If the server was reinstalled, reset the host key in the server settings.";

/// Opens a connection and says which key the server showed.
async fn open(target: &Target) -> anyhow::Result<(Handle<Checks>, String)> {
    let place = format!("{}@{}:{}", target.username, target.host, target.port);
    let key: PrivateKey = decode_secret_key(&target.private_key, None).map_err(|e| anyhow!("The SSH key cannot be read: {e}"))?;
    let mut config = client::Config::default();
    config.keepalive_interval = Some(Duration::from_secs(15));
    config.keepalive_max = 4;
    config.nodelay = true;
    let shown = Arc::new(Mutex::new(None));
    let checks = Checks { known: target.host_key.clone(), shown: shown.clone() };
    let connected = timeout(Duration::from_secs(15), client::connect(Arc::new(config), (target.host.as_str(), target.port), checks)).await;
    let mut handle = match connected {
        Err(_) => bail!("Timed out connecting to {place}. Check the address and firewall."),
        Ok(Err(russh::Error::UnknownKey)) => bail!(KEY_CHANGED),
        Ok(Err(russh::Error::IO(e))) => match e.kind() {
            std::io::ErrorKind::ConnectionRefused => bail!("Connection refused by {}:{}. Is SSH running and the port open?", target.host, target.port),
            std::io::ErrorKind::TimedOut => bail!("Timed out connecting to {place}. Check the address and firewall."),
            _ if e.to_string().contains("lookup") => bail!("Could not resolve {}.", target.host),
            _ => bail!("SSH error for {place}: {e}"),
        },
        Ok(Err(e)) => bail!("SSH error for {place}: {e}"),
        Ok(Ok(handle)) => handle,
    };
    let quantum = key.algorithm().as_str().contains("mldsa");
    // The strongest RSA signature the server knows; other kinds of key have one of their own.
    let hash = handle.best_supported_rsa_hash().await.ok().flatten().unwrap_or(Some(HashAlg::Sha512));
    let login = timeout(Duration::from_secs(15), handle.authenticate_publickey(&target.username, PrivateKeyWithHashAlg::new(Arc::new(key), hash))).await;
    match login {
        Err(_) => bail!("Timed out connecting to {place}. Check the address and firewall."),
        Ok(Ok(AuthResult::Success)) => {}
        Ok(Ok(AuthResult::Failure { .. })) => {
            let more = if quantum { " This is a quantum-safe key: the server also needs OpenSSH 10.6 or newer." } else { "" };
            bail!("SSH rejected the key for {place}. Add the public key to ~/.ssh/authorized_keys of {}.{more}", target.username)
        }
        Ok(Err(e)) => bail!("SSH error for {place}: {e}"),
    }
    let shown = shown.lock().expect("nothing panics while it is held").clone().unwrap_or_default();
    Ok((handle, shown))
}

/// A channel that gives its place on the connection back when it is dropped.
struct Slot {
    channel: Channel<Msg>,
    place: OwnedSemaphorePermit,
}

impl Pool {
    pub fn new(target: Target) -> Arc<Self> {
        let pool = Arc::new(Self { target, open: AsyncMutex::default() });
        tokio::spawn(close_idle(Arc::downgrade(&pool)));
        pool
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    /// Opens a connection to see whether it works, and says which key the server showed.
    pub async fn check(target: &Target) -> anyhow::Result<String> {
        let (handle, key) = open(target).await?;
        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
        Ok(key)
    }

    /// A connection with room for one more channel.
    async fn connection(&self) -> anyhow::Result<(Arc<Connection>, OwnedSemaphorePermit)> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            {
                let mut all = self.open.lock().await;
                all.retain(|c| c.is_open());
                for c in all.iter() {
                    if let Ok(place) = c.free.clone().try_acquire_owned() {
                        *c.used.lock().expect("nothing panics while it is held") = Instant::now();
                        return Ok((c.clone(), place));
                    }
                }
                if all.len() < CONNECTIONS {
                    // Held while it opens: ten requests at once share the first connection.
                    let (handle, _) = open(&self.target).await?;
                    all.push(Arc::new(Connection { handle, free: Arc::new(Semaphore::new(CHANNELS)), used: Mutex::new(Instant::now()) }));
                    continue;
                }
            }
            if Instant::now() > deadline {
                bail!("Too many open sessions to this server. Close some terminals or log views and try again.");
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn channel(&self) -> anyhow::Result<Slot> {
        // A server that allows fewer channels refuses some for a moment.
        for attempt in 0.. {
            let (connection, place) = self.connection().await?;
            match connection.handle.channel_open_session().await {
                Ok(channel) => return Ok(Slot { channel, place }),
                Err(russh::Error::ChannelOpenFailure(_)) if attempt < 40 => {
                    drop(place);
                    sleep(Duration::from_millis(250)).await;
                }
                // The connection broke since it was last used: the next one is new.
                Err(russh::Error::SendError | russh::Error::Disconnect | russh::Error::HUP) if attempt < 3 => {}
                Err(e) => bail!("SSH error for {}: {e}", self.target.host),
            }
        }
        unreachable!("the loop returns")
    }

    /// A stream that ends at the program's own input and output, like the Docker API behind `dial-stdio`.
    pub async fn stream(&self, command: &str) -> anyhow::Result<Stream> {
        let Slot { channel, place } = self.channel().await?;
        channel.exec(false, command).await?;
        Ok(Stream { inner: channel.into_stream(), _place: place })
    }

    /// Runs a command, or a login shell, with its three streams apart.
    pub async fn spawn(&self, command: Option<&str>, terminal: Option<(u16, u16)>) -> anyhow::Result<Process> {
        let Slot { channel, place } = self.channel().await?;
        if let Some((columns, rows)) = terminal {
            channel.request_pty(false, "xterm-256color", columns.into(), rows.into(), 0, 0, &[]).await?;
        }
        match command {
            Some(command) => channel.exec(false, command).await?,
            None => channel.request_shell(false).await?,
        }
        let (mut from, to) = channel.split();
        let (stdin, mut typed) = tokio::io::duplex(64 * 1024);
        let (mut out, stdout) = tokio::io::duplex(256 * 1024);
        let (mut err, stderr) = tokio::io::duplex(64 * 1024);
        let (done, exit) = oneshot::channel();
        let (resize, mut sizes) = tokio::sync::mpsc::channel::<(u16, u16)>(4);
        let writer = to.make_writer();
        let input = tokio::spawn(async move {
            let mut writer = writer;
            let copied = async {
                copy(&mut typed, &mut writer).await?;
                writer.shutdown().await
            };
            // The program may end before it read everything.
            let _ = copied.await;
        });
        tokio::spawn(async move {
            let _place = place;
            let mut code = None;
            loop {
                tokio::select! {
                    size = sizes.recv(), if !sizes.is_closed() => {
                        if let Some((columns, rows)) = size {
                            let _ = to.window_change(columns.into(), rows.into(), 0, 0).await;
                        }
                    }
                    message = from.wait() => match message {
                        Some(ChannelMsg::Data { data }) => {
                            // Nobody reads any more: the program is told to stop.
                            if out.write_all(&data).await.is_err() {
                                break;
                            }
                        }
                        Some(ChannelMsg::ExtendedData { data, .. }) => {
                            let _ = err.write_all(&data).await;
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => code = Some(i32::try_from(exit_status).unwrap_or(1)),
                        Some(ChannelMsg::ExitSignal { .. }) => code = Some(128),
                        Some(ChannelMsg::Close) | None => break,
                        Some(_) => {}
                    }
                }
            }
            input.abort();
            let _ = to.close().await;
            let _ = done.send(code.unwrap_or(1));
        });
        Ok(Process { stdin: Some(Box::new(stdin)), stdout: Box::new(stdout), stderr: Box::new(stderr), exit: Exit::Remote(exit), resize: Some(resize) })
    }

    pub async fn close(&self) {
        for c in self.open.lock().await.drain(..) {
            let _ = c.handle.disconnect(Disconnect::ByApplication, "", "").await;
        }
    }
}

/// Closes connections nobody used for a while, as long as the pool lives.
async fn close_idle(pool: Weak<Pool>) {
    loop {
        sleep(Duration::from_secs(60)).await;
        let Some(pool) = pool.upgrade() else { return };
        let mut idle = Vec::new();
        pool.open.lock().await.retain(|c| {
            let unused = c.free.available_permits() == CHANNELS && c.used.lock().expect("nothing panics while it is held").elapsed() > IDLE;
            if unused {
                idle.push(c.clone());
            }
            !unused && c.is_open()
        });
        for c in idle {
            let _ = c.handle.disconnect(Disconnect::ByApplication, "", "").await;
        }
    }
}

pub struct Stream {
    inner: ChannelStream<Msg>,
    _place: OwnedSemaphorePermit,
}

impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
