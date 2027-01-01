//! Open shells: in containers, and on servers. A shell lives in this process. Its output goes to whoever listens, as
//! server-sent events, and what is typed comes in small requests, so it needs no WebSocket on the way. The end of the
//! output is kept for a browser that connects again.

use std::{
    collections::{HashMap, VecDeque},
    pin::Pin,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{anyhow, bail};
use axum::{
    body::Bytes,
    response::{Response, sse::Event},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bollard::{
    Docker,
    exec::{CreateExecOptions, ResizeExecOptions, StartExecOptions, StartExecResults},
    models::{ContainerCreateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum},
    query_parameters::{CreateContainerOptionsBuilder, ListContainersOptionsBuilder},
};
use chrono::Utc;
use futures_util::{Stream, StreamExt, stream};
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Mutex as AsyncMutex, mpsc, watch},
};

use crate::{
    App,
    common::sse,
    docker::{self, exec, label},
    machine::{LOCAL, Machine, Writer},
};

const BUFFER: usize = 256 * 1024;
/// One that nobody listens to closes after this.
const IDLE: Duration = Duration::from_secs(60);
const AFTER_END: Duration = Duration::from_secs(5);
const OF_ONE_PERSON: usize = 8;
const HELPER: &str = "alpine:3.22.6";

/// A client of a database signs in without asking.
const CLIENTS: &str = r#"if [ -n "$POSTGRES_USER" ]; then export PGUSER="$POSTGRES_USER" PGDATABASE="${POSTGRES_DB:-$POSTGRES_USER}"; fi; if [ -n "$POSTGRES_PASSWORD" ]; then export PGPASSWORD="$POSTGRES_PASSWORD"; fi; if [ -n "$MYSQL_ROOT_PASSWORD" ]; then export MYSQL_PWD="$MYSQL_ROOT_PASSWORD"; fi; if [ -n "$MARIADB_ROOT_PASSWORD" ]; then export MYSQL_PWD="$MARIADB_ROOT_PASSWORD"; fi"#;
const BEST_SHELL: &str = "if command -v bash >/dev/null 2>&1; then exec bash -l; else exec sh -l; fi";
const COLORS: &str = "export TERM=xterm-256color COLORTERM=truecolor";

/* Sessions */

#[derive(Clone)]
enum Told {
    Data(u64, Bytes),
    Exit(Option<i64>),
}

#[derive(Default)]
struct Kept {
    parts: VecDeque<(u64, Bytes)>,
    size: usize,
    last: u64,
    /// It ended, with this code.
    exit: Option<Option<i64>>,
    listeners: Vec<mpsc::UnboundedSender<Told>>,
}

pub struct Session {
    pub id: String,
    user_id: String,
    /// Whose it is: "service:<id>" or "host:<server>".
    pub scope: String,
    number: u64,
    input: mpsc::UnboundedSender<Bytes>,
    size: mpsc::UnboundedSender<(u16, u16)>,
    kept: Mutex<Kept>,
    listening: watch::Sender<usize>,
    /// Ends the work when it is dropped.
    stop: watch::Sender<bool>,
}

static ALL: LazyLock<Mutex<HashMap<String, Arc<Session>>>> = LazyLock::new(Mutex::default);
static LAST: AtomicU64 = AtomicU64::new(0);

impl Session {
    fn tell(&self, t: Told) {
        let mut kept = self.kept.lock().expect("nothing panics while it is held");
        kept.listeners.retain(|l| l.send(t.clone()).is_ok());
    }

    fn add(&self, data: Bytes) {
        let mut kept = self.kept.lock().expect("nothing panics while it is held");
        kept.last += 1;
        kept.size += data.len();
        let n = kept.last;
        kept.parts.push_back((n, data.clone()));
        while kept.size > BUFFER && kept.parts.len() > 1 {
            kept.size -= kept.parts.pop_front().map_or(0, |(_, d)| d.len());
        }
        kept.listeners.retain(|l| l.send(Told::Data(n, data.clone())).is_ok());
    }

    fn end(&self, code: Option<i64>) {
        self.kept.lock().expect("nothing panics while it is held").exit.get_or_insert(code);
        self.tell(Told::Exit(code));
        // The time until it goes is a shorter one now.
        self.listening.send_modify(|_| {});
    }

    fn has_ended(&self) -> bool {
        self.kept.lock().expect("nothing panics while it is held").exit.is_some()
    }

    pub fn write(&self, data: &str) {
        let _ = self.input.send(Bytes::copy_from_slice(data.as_bytes()));
    }

    pub fn resize(&self, columns: f64, rows: f64) {
        let _ = self.size.send(size(columns, rows));
    }

    /// Its output after the part `since`, and then what comes.
    pub fn events(self: &Arc<Self>, since: u64) -> Response {
        let (send, receive) = mpsc::unbounded_channel();
        {
            let mut kept = self.kept.lock().expect("nothing panics while it is held");
            for (n, data) in kept.parts.iter().filter(|(n, _)| *n > since) {
                let _ = send.send(Told::Data(*n, data.clone()));
            }
            if let Some(code) = kept.exit {
                let _ = send.send(Told::Exit(code));
            }
            kept.listeners.push(send);
        }
        self.listening.send_modify(|n| *n += 1);
        let all = stream::unfold((receive, Listening(self.clone()), false), async |(mut r, l, over)| {
            if over {
                return None;
            }
            let (e, over) = match r.recv().await? {
                Told::Data(n, data) => (Event::default().id(n.to_string()).data(STANDARD.encode(data)), false),
                Told::Exit(code) => (Event::default().event("exit").data(json!({ "code": code }).to_string()), true),
            };
            Some((e, (r, l, over)))
        });
        sse::events(all, sse::quiet_ping())
    }
}

/// Someone who listens, until it is dropped.
struct Listening(Arc<Session>);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.listening.send_modify(|n| *n -= 1);
    }
}

pub fn size(columns: f64, rows: f64) -> (u16, u16) {
    (columns.clamp(10.0, 500.0) as u16, rows.clamp(4.0, 200.0) as u16)
}

/// A session of this person in this place.
pub fn find(id: &str, user_id: &str, scope: &str) -> Option<Arc<Session>> {
    ALL.lock().expect("nothing panics while it is held").get(id).filter(|s| s.user_id == user_id && s.scope == scope).cloned()
}

pub fn close(id: &str) {
    let Some(s) = ALL.lock().expect("nothing panics while it is held").remove(id) else { return };
    // It asks the shell to end; what does not listen to that is cut off.
    if !s.has_ended() {
        s.write("\u{3}\u{4}exit\n");
    }
    s.stop.send_replace(true);
    s.tell(Told::Exit(None));
    s.kept.lock().expect("nothing panics while it is held").listeners.clear();
}

fn count(scope: &str) -> usize {
    ALL.lock().expect("nothing panics while it is held").values().filter(|s| s.scope == scope).count()
}

type Output = Pin<Box<dyn Stream<Item = Bytes> + Send>>;
type Later<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// What a session runs on.
struct Backend {
    output: Output,
    input: Writer,
    resize: Box<dyn Fn(u16, u16) -> Later<()> + Send + Sync>,
    /// Its code, once the output ended.
    code: Box<dyn FnOnce() -> Later<Option<i64>> + Send>,
    /// Afterwards.
    clean: Option<Later<()>>,
}

fn open(user_id: &str, scope: String, first: (u16, u16), b: Backend) -> Arc<Session> {
    let (input, mut typed) = mpsc::unbounded_channel::<Bytes>();
    let (size, mut sizes) = mpsc::unbounded_channel();
    let (stop, mut stopped) = watch::channel(false);
    let _ = size.send(first);
    let s = Arc::new(Session {
        id: hex::encode(rand::random::<[u8; 16]>()),
        user_id: user_id.into(),
        scope,
        number: LAST.fetch_add(1, Ordering::Relaxed),
        input,
        size,
        kept: Mutex::default(),
        listening: watch::channel(0).0,
        stop,
    });
    {
        let mut all = ALL.lock().expect("nothing panics while it is held");
        all.insert(s.id.clone(), s.clone());
    }
    let Backend { mut output, mut input, resize, code, clean } = b;
    let work = s.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                part = output.next() => match part {
                    Some(data) => work.add(data),
                    None => break,
                },
                Some(data) = typed.recv() => {
                    if input.write_all(&data).await.is_err() || input.flush().await.is_err() {
                        break;
                    }
                }
                Some((columns, rows)) = sizes.recv() => resize(columns, rows).await,
                // Without the value: it cannot wait for anything.
                () = async { let _ = stopped.wait_for(|s| *s).await; } => {
                    // What was typed last, the wish to end, goes out first.
                    while let Ok(data) = typed.try_recv() {
                        let _ = input.write_all(&data).await;
                    }
                    let _ = input.flush().await;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    break;
                }
            }
        }
        let was_stopped = *stopped.borrow();
        let code = if was_stopped { None } else { code().await };
        drop((output, input));
        work.end(code);
        if let Some(clean) = clean {
            clean.await;
        }
    });
    let idle = s.clone();
    tokio::spawn(async move {
        let mut listening = idle.listening.subscribe();
        loop {
            if listening.wait_for(|n| *n == 0).await.is_err() {
                return;
            }
            let wait = if idle.has_ended() { AFTER_END } else { IDLE };
            tokio::select! {
                () = tokio::time::sleep(wait) => return close(&idle.id),
                _ = listening.changed() => {}
            }
        }
    });
    s
}

/// The oldest of someone who has many make room for a new one.
fn make_room(user_id: &str) {
    let mut own: Vec<(u64, String)> = ALL.lock().expect("nothing panics while it is held").values().filter(|s| s.user_id == user_id).map(|s| (s.number, s.id.clone())).collect();
    own.sort_unstable();
    let more = (own.len() + 1).saturating_sub(OF_ONE_PERSON);
    own.into_iter().take(more).for_each(|(_, id)| close(&id));
}

/* In a container */

async fn in_container(docker: &Docker, container: &str, command: Vec<String>, clean: Option<Later<()>>) -> anyhow::Result<Backend> {
    let options = CreateExecOptions {
        cmd: Some(command),
        attach_stdin: Some(true),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        tty: Some(true),
        env: Some(["TERM=xterm-256color", "COLORTERM=truecolor", "LANG=C.UTF-8"].map(str::to_owned).into()),
        ..CreateExecOptions::default()
    };
    let id = docker.create_exec(container, options).await.map_err(|e| anyhow!(docker::reason(&e)))?.id;
    let started = docker.start_exec(&id, Some(StartExecOptions { tty: true, ..StartExecOptions::default() })).await.map_err(|e| anyhow!(docker::reason(&e)))?;
    let StartExecResults::Attached { output, input } = started else { bail!("The shell did not start.") };
    let (d, e) = (docker.clone(), id.clone());
    let resize = move |width, height| {
        let (d, e) = (d.clone(), e.clone());
        Box::pin(async move {
            let _ = d.resize_exec(&e, ResizeExecOptions { width, height }).await;
        }) as Later<()>
    };
    let d = docker.clone();
    let code = move || Box::pin(async move { exec::code(&d, &id, Duration::from_secs(2)).await.ok().flatten() }) as Later<Option<i64>>;
    let output = output.filter_map(async |p| p.ok().map(bollard::container::LogOutput::into_bytes));
    Ok(Backend { output: Box::pin(output), input: Box::new(input), resize: Box::new(resize), code: Box::new(code), clean })
}

/// A shell in a container, or one command. An image without a shell gets a helper beside it that sees what it sees.
pub async fn of_container(m: &Machine, user_id: &str, scope: String, container: &str, command: Option<&str>, size: (u16, u16)) -> anyhow::Result<Arc<Session>> {
    let d = &m.docker;
    make_room(user_id);
    if let Some(command) = command {
        return Ok(open(user_id, scope, size, in_container(d, container, shell(&format!("{CLIENTS}; {command}")), None).await?));
    }
    let has_shell = docker::exec(d, container, &["sh", "-c", "exit 0"], &[]).await.is_ok_and(|(code, _)| code == 0);
    if has_shell {
        return Ok(open(user_id, scope, size, in_container(d, container, shell(&format!("{CLIENTS}; cd ~ 2>/dev/null || true; {BEST_SHELL}")), None).await?));
    }
    let helper = start_helper(d, container).await?;
    let text = format!(
        r"{COLORS}; printf '\033[33mThis image has no shell.\033[0m You are in a helper container that shares its processes, network and volumes.\r\n'; printf 'Its files are under /proc/1/root (you start there). Tools: apk add <package>. Closing this tab removes the helper.\r\n\r\n'; cd /proc/1/root 2>/dev/null || cd /; exec sh -l"
    );
    let gone = |d: Docker, id: String| {
        Box::pin(async move {
            HELPERS.lock().expect("nothing panics while it is held").retain(|h| *h != id);
            let _ = docker::remove_now(&d, &id).await;
        }) as Later<()>
    };
    match in_container(d, &helper, shell(&text), Some(gone(d.clone(), helper.clone()))).await {
        Ok(b) => Ok(open(user_id, scope, size, b)),
        Err(e) => {
            gone(d.clone(), helper).await;
            Err(e)
        }
    }
}

fn shell(script: &str) -> Vec<String> {
    ["sh", "-c", script].map(str::to_owned).into()
}

/// The helpers of shells that are open here.
static HELPERS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Mutex::default);

async fn start_helper(d: &Docker, container: &str) -> anyhow::Result<String> {
    let target = d.inspect_container(container, None).await?;
    let id = target.id.unwrap_or_default();
    if target.state.and_then(|s| s.running) != Some(true) {
        bail!("The container is not running.");
    }
    docker::need_image(d, HELPER).await?;
    // Those that an end of Serve left behind: a day old, and of nobody here.
    let filters = HashMap::from([("label", vec![format!("{}=debug-shell", label::KIND)])]);
    let old = d.list_containers(Some(ListContainersOptionsBuilder::default().all(true).filters(&filters).build())).await.unwrap_or_default();
    for c in old {
        let own = HELPERS.lock().expect("nothing panics while it is held").contains(&c.id.clone().unwrap_or_default());
        if !own && Utc::now().timestamp() - c.created.unwrap_or(i64::MAX / 2) > 86_400 {
            let _ = docker::remove_now(d, c.id.as_deref().unwrap_or_default()).await;
        }
    }
    let with = format!("container:{id}");
    let body = ContainerCreateBody {
        image: Some(HELPER.into()),
        cmd: Some(["sleep", "infinity"].map(str::to_owned).into()),
        labels: Some(HashMap::from([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), "debug-shell".to_owned())])),
        host_config: Some(HostConfig {
            pid_mode: Some(with.clone()),
            network_mode: Some(with),
            volumes_from: Some(vec![id.clone()]),
            // To look into another process's files when that runs as another user.
            cap_add: Some(vec!["SYS_PTRACE".into()]),
            auto_remove: Some(true),
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None }),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    let name = format!("serve-debug-{}-{}", &id[..12.min(id.len())], hex::encode(rand::random::<[u8; 3]>()));
    let helper = d.create_container(Some(CreateContainerOptionsBuilder::default().name(&name).build()), body).await?.id;
    if let Err(e) = d.start_container(&helper, None).await {
        let _ = docker::remove_now(d, &helper).await;
        bail!(docker::reason(&e));
    }
    HELPERS.lock().expect("nothing panics while it is held").push(helper.clone());
    Ok(helper)
}

/* On a server */

pub fn host_scope(server_id: &str) -> String {
    format!("host:{server_id}")
}

const ON_HOST: &str = "serve-host-shell";

/// A shell on a server, or one command: over SSH, and on this machine through a container that enters its namespaces.
pub async fn of_server(app: &App, user_id: &str, server_id: &str, command: Option<&str>, size: (u16, u16)) -> anyhow::Result<Arc<Session>> {
    let m = app.machine(server_id).await?;
    let scope = host_scope(server_id);
    make_room(user_id);
    if !m.is_local() {
        let mut p = m.terminal(command, size.0, size.1).await?;
        let input = p.stdin.take().ok_or_else(|| anyhow!("The shell has no input."))?;
        let resize = p.resize.clone();
        let (send, receive) = mpsc::channel::<Bytes>(64);
        let (done, code) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut buffer = vec![0; 32 * 1024];
            while let Ok(n @ 1..) = p.stdout.read(&mut buffer).await {
                if send.send(Bytes::copy_from_slice(&buffer[..n])).await.is_err() {
                    return;
                }
            }
            drop(send);
            let _ = done.send(i64::from(p.wait().await));
        });
        let b = Backend {
            output: Box::pin(sse::receiver(receive)),
            input,
            resize: Box::new(move |c, r| {
                let to = resize.clone();
                Box::pin(async move {
                    if let Some(to) = to {
                        let _ = to.send((c, r)).await;
                    }
                })
            }),
            code: Box::new(|| Box::pin(async { code.await.ok() })),
            clean: None,
        };
        return Ok(open(user_id, scope, size, b));
    }
    static READY: LazyLock<AsyncMutex<()>> = LazyLock::new(AsyncMutex::default);
    let d = m.docker.clone();
    {
        let _one = READY.lock().await;
        let info = docker::found(d.inspect_container(ON_HOST, None).await)?;
        if info.as_ref().and_then(|i| i.state.as_ref()?.running) != Some(true) {
            docker::remove_now(&d, ON_HOST).await?;
            docker::need_image(&d, HELPER).await?;
            let body = ContainerCreateBody {
                image: Some(HELPER.into()),
                cmd: Some(["sleep", "infinity"].map(str::to_owned).into()),
                labels: Some(HashMap::from([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), "host-shell".to_owned())])),
                host_config: Some(HostConfig {
                    privileged: Some(true),
                    pid_mode: Some("host".into()),
                    network_mode: Some("host".into()),
                    // The shell's terminal has to be one that the host knows.
                    binds: Some(vec!["/dev/pts:/dev/pts".into()]),
                    ..HostConfig::default()
                }),
                ..ContainerCreateBody::default()
            };
            d.create_container(Some(CreateContainerOptionsBuilder::default().name(ON_HOST).build()), body).await?;
            d.start_container(ON_HOST, None).await?;
        }
    }
    let script = command.map_or_else(|| format!("{COLORS}; cd ~ 2>/dev/null || cd /; {BEST_SHELL}"), |c| format!("{COLORS}; cd ~ 2>/dev/null || cd /; {c}"));
    let enter = ["nsenter", "-t", "1", "-m", "-u", "-i", "-n", "-p", "--", "sh", "-c", &script].map(str::to_owned).into();
    let clean = {
        let d = d.clone();
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if count(&host_scope(LOCAL)) == 0 {
                let _ = docker::remove_now(&d, ON_HOST).await;
            }
        }) as Later<()>
    };
    Ok(open(user_id, scope, size, in_container(&d, ON_HOST, enter, Some(clean)).await?))
}
