//! The listener for servers that connect out; only the worker runs it.
//!
//! It knows just enough SSH for `ssh -R`: a server signs in with the key it registered and may ask for one port. There
//! is no shell and no way into Serve's network. Each one gets a port here that leads to its SSH.

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use bollard::{
    models::{ContainerCreateBody, HostConfig, PortBinding},
    query_parameters::CreateContainerOptionsBuilder,
};
use russh::{
    Disconnect, MethodKind, MethodSet, SshId,
    keys::{PublicKey, decode_secret_key},
    server::{self, Auth, Handle, Session},
};
use serde_json::{Value, json};
use sqlx::FromRow;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};

use super::{join, setup};
use crate::{
    App, Shared,
    common::settings,
    docker::{self, label},
    instance::now_iso,
    machine::in_compose,
};

const GATEWAY: &str = "serve-tunnel-gateway";
const GATEWAY_IMAGE: &str = "alpine/socat:1.8.1.3";

/// Connections in all, those of one address, and how long one may take to sign in.
const TOTAL: usize = 256;
const OF_ONE: usize = 16;
const SIGN_IN: Duration = Duration::from_secs(15);

fn bind() -> String {
    std::env::var("SERVE_RELAY_BIND").unwrap_or_else(|_| if in_compose() { "0.0.0.0" } else { "127.0.0.1" }.into())
}

/// A server that is connected.
struct Live {
    handle: Handle,
    client_key: String,
    /// Which connection it is: a newer one takes the place of an older one.
    number: u64,
    /// The port that leads to it.
    relay: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct State {
    listener: Option<JoinHandle<()>>,
    live: HashMap<String, Live>,
    /// The keys that may sign in, and when they were read: many tries do not reach the database each time.
    known: Option<(Instant, Vec<(String, String)>)>,
    /// When a server that waits for it was last asked to be set up.
    asked: HashMap<String, Instant>,
    last: u64,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().expect("nothing panics while it is held")
}

/// Changes some of a server's tunnel; what else there is stays.
async fn note(app: &App, id: &str, patch: Value) {
    if let Err(e) = sqlx::query("update server set tunnel = tunnel || $2 where id = $1 and tunnel is not null").bind(id).bind(patch).execute(&app.db).await {
        tracing::warn!("The tunnel of {id}: {e}");
    }
}

async fn load_keys(app: &App) -> sqlx::Result<Vec<(String, String)>> {
    let keys: Vec<(String, String)> = sqlx::query_as("select id, tunnel->>'clientKey' from server where tunnel->>'clientKey' is not null").fetch_all(&app.db).await?;
    state().known = Some((Instant::now(), keys.clone()));
    Ok(keys)
}

/// The server whose key this is. An unknown one is looked up again, every two seconds at most.
async fn server_of(app: &App, key: &str) -> Option<String> {
    let of = |keys: &[(String, String)]| keys.iter().find(|(_, k)| k == key).map(|(id, _)| id.clone());
    {
        let s = state();
        if let Some((at, keys)) = &s.known {
            if let Some(id) = of(keys) {
                return Some(id);
            }
            if at.elapsed() < Duration::from_secs(2) {
                return None;
            }
        }
    }
    of(&load_keys(app).await.ok()?)
}

/// Ends a server's connection. `number`: only when it is still that one.
async fn close(app: &App, id: &str, number: Option<u64>) {
    let live = {
        let mut s = state();
        if s.live.get(id).is_none_or(|l| number.is_some_and(|n| n != l.number)) {
            return;
        }
        s.live.remove(id)
    };
    if let Some(live) = live {
        end(live).await;
        note(app, id, json!({ "connectedAt": null, "remote": null })).await;
    }
}

async fn end(live: Live) {
    if let Some(relay) = live.relay {
        relay.abort();
    }
    // One whose connection is dead does not take the message any more.
    let _ = tokio::time::timeout(Duration::from_secs(2), live.handle.disconnect(Disconnect::ByApplication, String::new(), String::new())).await;
}

/* One connection */

struct Peer {
    app: Shared,
    from: IpAddr,
    signed_in: Option<(String, String)>,
    /// Said to the deadline: it is in.
    done: Arc<tokio::sync::Notify>,
    /// Which one it is, once it runs.
    number: Option<(String, u64)>,
}

fn plain(key: &PublicKey) -> Option<String> {
    let mut key = key.clone();
    key.set_comment("");
    Some(key.to_openssh().ok()?.trim().to_owned())
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_publickey_offered(&mut self, _: &str, offer: server::PublicKeyOffer<'_>) -> Result<Auth, Self::Error> {
        let known = match plain(offer.public_key) {
            Some(key) => server_of(&self.app, &key).await.is_some(),
            None => false,
        };
        Ok(if known { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_publickey(&mut self, _: &str, key: server::VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        let Some(key) = plain(key.public_key) else { return Ok(Auth::reject()) };
        let Some(id) = server_of(&self.app, &key).await else { return Ok(Auth::reject()) };
        // What was read before may be seconds old: a server that was removed or joined again is not let in.
        let now: Option<Option<String>> = sqlx::query_scalar("select tunnel->>'clientKey' from server where id = $1").bind(&id).fetch_optional(&self.app.db).await.ok().flatten();
        if now.flatten().as_deref() != Some(&key) {
            state().known = None;
            return Ok(Auth::reject());
        }
        self.signed_in = Some((id, key));
        Ok(Auth::Accept)
    }

    async fn auth_succeeded(&mut self, session: &mut Session) -> Result<(), Self::Error> {
        let Some((id, client_key)) = self.signed_in.clone() else { return Err(russh::Error::NotAuthenticated) };
        let before = {
            let mut s = state();
            s.last += 1;
            let number = s.last;
            self.number = Some((id.clone(), number));
            s.live.insert(id, Live { handle: session.handle(), client_key, number, relay: None })
        };
        self.done.notify_one();
        // After its network changed, the server is connected anew while the old connection still looks alive.
        if let Some(before) = before {
            tokio::spawn(end(before));
        }
        Ok(())
    }

    async fn tcpip_forward(&mut self, address: &str, port: &mut u32, session: &mut Session) -> Result<bool, Self::Error> {
        let Some((id, number)) = self.number.clone() else { return Ok(false) };
        let row: Option<(Option<i64>, String, Option<String>)> =
            sqlx::query_as("select (tunnel->>'relayPort')::bigint, status, host_key from server where id = $1").bind(&id).fetch_optional(&self.app.db).await.ok().flatten();
        let Some((Some(relay), status, host_key)) = row else { return Ok(false) };
        let Ok(relay) = u16::try_from(relay) else { return Ok(false) };
        {
            let mut s = state();
            let Some(live) = s.live.get_mut(&id).filter(|l| l.number == number && l.relay.is_none()) else { return Ok(false) };
            live.relay = Some(tokio::spawn(serve_relay(self.app.clone(), id.clone(), number, session.handle(), relay, (address.to_owned(), *port))));
        }
        if *port == 0 {
            *port = 22;
        }
        // Behind the gateway all come from one address, which says nothing.
        let remote = (!in_compose()).then(|| self.from.to_string());
        note(&self.app, &id, json!({ "connectedAt": now_iso(), "remote": remote })).await;
        let app = self.app.clone();
        tokio::spawn(async move {
            // A new one is set up, which keeps the key that it shows. A known one is looked at now, not in a minute.
            let done = if status == "pending" || host_key.is_none() {
                setup::queue(&app, &id, false).await.map_err(anyhow::Error::from)
            } else {
                tokio::time::sleep(Duration::from_millis(300)).await;
                setup::probe(&app, &id).await.map(drop)
            };
            if let Err(e) = done {
                tracing::warn!("The tunnel of {id}: {e:#}");
            }
        });
        Ok(true)
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        if let Some((id, number)) = self.number.take() {
            let app = self.app.clone();
            tokio::spawn(async move { close(&app, &id, Some(number)).await });
        }
    }
}

/* The port that leads to a server */

/// Who may use one: this process, and the dashboard's container. Others on Serve's network could reach it; the server
/// would still want Serve's key, but they need not get so far.
async fn may_use(app: &App, from: IpAddr) -> bool {
    static PEERS: LazyLock<AsyncMutex<Option<(Instant, HashSet<IpAddr>)>>> = LazyLock::new(AsyncMutex::default);
    let from = from.to_canonical();
    if from.is_loopback() {
        return true;
    }
    if !in_compose() {
        return false;
    }
    let mut kept = PEERS.lock().await;
    if kept.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(30)) {
        let mut all = HashSet::new();
        if let Ok(docker) = app.docker.get() {
            let web = std::env::var("SERVE_WEB_CONTAINER").unwrap_or_else(|_| "serve".into());
            // By the container's name, which there is once; another one could answer to a name of the network.
            for name in [web, std::env::var("HOSTNAME").unwrap_or_else(|_| "serve-worker".into())] {
                let info = docker.inspect_container(&name, None).await.ok();
                let networks = info.and_then(|i| i.network_settings?.networks).unwrap_or_default();
                all.extend(networks.into_values().filter_map(|n| n.ip_address?.parse::<IpAddr>().ok()));
            }
        }
        *kept = Some((Instant::now(), all));
    }
    kept.as_ref().is_some_and(|(_, all)| all.contains(&from))
}

async fn serve_relay(app: Shared, id: String, number: u64, handle: Handle, port: u16, to: (String, u32)) {
    let mut tries = 0;
    let listener = loop {
        // The one of the connection before may still be closing.
        match TcpListener::bind((bind().as_str(), port)).await {
            Ok(l) => break l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && tries < 20 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(e) => {
                tracing::error!("The port {port} of a server that connects out: {e}");
                let app = app.clone();
                // Not here: this task is one of the things it ends.
                tokio::spawn(async move { close(&app, &id, Some(number)).await });
                return;
            }
        }
    };
    loop {
        let Ok((mut stream, from)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let (app, handle, to) = (app.clone(), handle.clone(), to.clone());
        tokio::spawn(async move {
            if !may_use(&app, from.ip()).await {
                return;
            }
            let _ = stream.set_nodelay(true);
            if let Ok(channel) = handle.channel_open_forwarded_tcpip(to.0, to.1, from.ip().to_string(), from.port().into()).await {
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut channel.into_stream()).await;
            }
        });
    }
}

/* The listener */

/// A place among the connections. Giving it back is dropping it.
struct Place {
    _place: OwnedSemaphorePermit,
    from: IpAddr,
    all: Arc<Mutex<HashMap<IpAddr, usize>>>,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut all = self.all.lock().expect("nothing panics while it is held");
        if let Some(n) = all.get_mut(&self.from) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.from);
            }
        }
    }
}

async fn listen(app: &Shared) -> anyhow::Result<JoinHandle<()>> {
    let (key, _) = join::host_key(app).await?;
    let mut config = server::Config::default();
    config.server_id = SshId::Standard("SSH-2.0-Serve-tunnel".into());
    config.methods = MethodSet::from(&[MethodKind::PublicKey][..]);
    config.keys = vec![decode_secret_key(&key, None)?];
    config.auth_rejection_time = Duration::from_millis(200);
    config.inactivity_timeout = None;
    config.keepalive_interval = Some(Duration::from_secs(15));
    config.keepalive_max = 4;
    let config = Arc::new(config);
    let listener = TcpListener::bind(("0.0.0.0", join::port())).await?;
    let app = app.clone();
    let places = Arc::new(Semaphore::new(TOTAL));
    let of_each: Arc<Mutex<HashMap<IpAddr, usize>>> = Arc::default();
    Ok(tokio::spawn(async move {
        loop {
            let Ok((stream, from)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let Ok(place) = places.clone().try_acquire_owned() else { continue };
            {
                let mut all = of_each.lock().expect("nothing panics while it is held");
                let n = all.entry(from.ip()).or_default();
                // Behind the gateway all share one address.
                if *n >= if in_compose() { TOTAL } else { OF_ONE } {
                    continue;
                }
                *n += 1;
            }
            let place = Place { _place: place, from: from.ip(), all: of_each.clone() };
            tokio::spawn(one(app.clone(), config.clone(), stream, from, place));
        }
    }))
}

async fn one(app: Shared, config: Arc<server::Config>, stream: TcpStream, from: SocketAddr, _place: Place) {
    let _ = stream.set_nodelay(true);
    let done = Arc::new(tokio::sync::Notify::new());
    let peer = Peer { app, from: from.ip().to_canonical(), signed_in: None, done: done.clone(), number: None };
    let session = async {
        let (_, session) = server::start_stream(config, stream, peer).await?;
        session.await
    };
    tokio::pin!(session);
    // One that says nothing is not waited for. Dropping it closes it.
    tokio::select! {
        _ = &mut session => return,
        () = done.notified() => {}
        () = tokio::time::sleep(SIGN_IN) => return,
    }
    let _ = session.await;
}

async fn report(app: &App, listening: bool, error: Option<&str>) {
    let now = json!({ "port": join::port(), "listening": listening, "error": error, "at": now_iso() });
    if let Err(e) = settings::save(&app.db, "tunnelListener", Some(&now)).await {
        tracing::warn!("The state of the tunnel listener: {e}");
    }
}

/// With the containers of install.sh, a small one has the port of the machine.
async fn ensure_gateway(app: &App, on: bool) -> anyhow::Result<()> {
    if !in_compose() {
        return Ok(());
    }
    let d = app.docker.get()?;
    let info = docker::found(d.inspect_container(GATEWAY, None).await)?;
    if !on {
        if info.is_some() {
            docker::remove_now(d, GATEWAY).await?;
        }
        return Ok(());
    }
    let port = join::port();
    let name = format!("{port}/tcp");
    if let Some(i) = &info {
        let runs = i.state.as_ref().and_then(|s| s.running) == Some(true);
        let bound = i.host_config.as_ref().and_then(|h| h.port_bindings.as_ref()?.get(&name)?.as_ref()?.first()?.host_port.clone()) == Some(port.to_string());
        if runs && bound && i.config.as_ref().and_then(|c| c.image.as_deref()) == Some(GATEWAY_IMAGE) {
            return Ok(());
        }
        docker::remove_now(d, GATEWAY).await?;
    }
    docker::need_image(d, GATEWAY_IMAGE).await?;
    let body = ContainerCreateBody {
        image: Some(GATEWAY_IMAGE.into()),
        cmd: Some(vec![format!("tcp-listen:{port},fork,reuseaddr"), format!("tcp-connect:serve-worker:{port}")]),
        labels: Some(HashMap::from([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), "tunnel-gateway".to_owned())])),
        exposed_ports: Some(vec![name.clone()]),
        host_config: Some(HostConfig {
            network_mode: Some(std::env::var("SERVE_NETWORK").unwrap_or_else(|_| "serve".into())),
            port_bindings: Some(HashMap::from([(name, Some(vec![PortBinding { host_ip: None, host_port: Some(port.to_string()) }]))])),
            restart_policy: Some(docker::keep_running()),
            log_config: Some(docker::log_config("1m", "1")),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    d.create_container(Some(CreateContainerOptionsBuilder::default().name(GATEWAY).build()), body).await?;
    d.start_container(GATEWAY, None).await?;
    Ok(())
}

/// The worker's round: it listens while a server connects out, ends the connections of those that are gone or have a new
/// key, and stops when there are none.
pub async fn sync(app: &Shared) -> anyhow::Result<()> {
    static ONE: LazyLock<AsyncMutex<()>> = LazyLock::new(AsyncMutex::default);
    let _one = ONE.lock().await;
    #[derive(FromRow)]
    struct Server {
        id: String,
        status: String,
        client_key: Option<String>,
        is_marked: bool,
    }
    let servers: Vec<Server> =
        sqlx::query_as("select id, status, tunnel->>'clientKey' as client_key, tunnel->>'connectedAt' is not null as is_marked from server where tunnel is not null")
            .fetch_all(&app.db)
            .await?;
    if servers.is_empty() {
        stop(app).await;
        return ensure_gateway(app, false).await;
    }
    let listens = state().listener.as_ref().is_some_and(|l| !l.is_finished());
    if !listens {
        match listen(app).await {
            Ok(task) => state().listener = Some(task),
            Err(e) => {
                report(app, false, Some(&format!("{e:#}"))).await;
                return Ok(());
            }
        }
    }
    let saved = settings::get(&app.db, "tunnelListener").await.ok().flatten().unwrap_or_default();
    match ensure_gateway(app, true).await {
        Ok(()) if listens && saved["listening"] == true && saved["error"].is_null() => {}
        Ok(()) => report(app, true, None).await,
        Err(e) => report(app, true, Some(&format!("Could not publish port {}: {e:#}", join::port()))).await,
    }
    load_keys(app).await?;
    let live: Vec<(String, String, bool)> = state().live.iter().map(|(id, l)| (id.clone(), l.client_key.clone(), l.relay.is_some())).collect();
    for (id, key, _) in &live {
        if !servers.iter().any(|s| s.id == *id && s.client_key.as_ref() == Some(key)) {
            close(app, id, None).await;
        }
    }
    for s in &servers {
        let connected = live.iter().find(|(id, ..)| *id == s.id);
        // The worker started again: what was marked before is not connected.
        if s.is_marked && connected.is_none() {
            note(app, &s.id, json!({ "connectedAt": null, "remote": null })).await;
        }
        // It joined again over a connection that stayed: nothing else has it set up.
        if s.status == "pending" && connected.is_some_and(|(.., relay)| *relay) {
            let due = state().asked.get(&s.id).is_none_or(|t| t.elapsed() > Duration::from_secs(60));
            if due {
                state().asked.insert(s.id.clone(), Instant::now());
                setup::queue(app, &s.id, false).await?;
            }
        }
    }
    Ok(())
}

/// The worker ends, or nobody connects out any more.
pub async fn stop(app: &App) {
    let task = state().listener.take();
    if let Some(task) = task {
        task.abort();
    }
    let all: Vec<String> = state().live.keys().cloned().collect();
    for id in all {
        close(app, &id, None).await;
    }
}
