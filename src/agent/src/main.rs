//! serve-agent runs on every other server of a Serve dashboard. It looks at the machine (CPU, memory, disk, load) and at
//! the containers Serve manages, keeps what it saw in memory and sends it to the dashboard. While the dashboard cannot be
//! reached the samples wait, up to a day; the dashboard can also collect them over SSH with `serve-agent drain`.

mod docker;
mod drain;
mod machine;

use std::{cell::RefCell, rc::Rc, time::Duration};

use anyhow::{Context, bail};
use serde::Serialize;
use tokio::{
    sync::Notify,
    time::{MissedTickBehavior, interval},
};

use crate::{
    docker::{Container, Docker, Service},
    machine::{Host, Machine},
};

/// Set at build time; the same as Serve's.
const VERSION: &str = match option_env!("SERVE_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => "dev",
};

const CHECK_CONTAINERS: Duration = Duration::from_secs(5);
/// A day of samples at the usual interval.
pub const MOST_KEPT: usize = 2880;
const MOST_SENT: usize = 120;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Sample {
    seq: u64,
    /// Milliseconds since 1970.
    t: u64,
    host: Host,
    services: Vec<Service>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Batch {
    /// Names this run: the numbers start again with each.
    boot: String,
    version: &'static str,
    samples: Vec<Sample>,
    /// The containers as last checked, and when. None until the first check.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    containers: Vec<Container>,
    #[serde(skip_serializing_if = "Option::is_none")]
    containers_at: Option<u64>,
}

struct Config {
    urls: Vec<String>,
    token: String,
    host_data: String,
    interval: Duration,
    docker: String,
    socket: String,
}

/// "30s" or "2m".
fn duration(text: &str) -> Option<Duration> {
    let (number, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = number.parse().ok()?;
    match unit {
        "s" => Some(Duration::from_secs(n)),
        "m" => Some(Duration::from_secs(n * 60)),
        _ => None,
    }
}

impl Config {
    fn from_env() -> Self {
        let var = |name: &str, default: &str| std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.into());
        Self {
            urls: var("SERVE_URLS", "").split(',').map(|u| u.trim().trim_end_matches('/').to_owned()).filter(|u| !u.is_empty()).collect(),
            token: var("SERVE_AGENT_TOKEN", ""),
            host_data: var("SERVE_HOST_DATA", "/host-data"),
            interval: duration(&var("SERVE_INTERVAL", "30s")).filter(|d| d.as_secs() >= 5).unwrap_or(Duration::from_secs(30)),
            docker: var("DOCKER_SOCKET", "/var/run/docker.sock"),
            socket: var("SERVE_AGENT_SOCKET", "/tmp/serve-agent.sock"),
        }
    }
}

#[derive(Default)]
struct Kept {
    seq: u64,
    pending: std::collections::VecDeque<Sample>,
    containers: Vec<Container>,
    containers_at: Option<u64>,
    /// The containers changed, and the dashboard was not told.
    dirty: bool,
    /// The address that answered last.
    url: usize,
}

pub struct Agent {
    config: Config,
    boot: String,
    web: reqwest::Client,
    kept: RefCell<Kept>,
    /// A container started, stopped or restarted.
    changed: Notify,
}

/// What the dashboard said to a batch.
enum Said {
    /// It has all up to this number.
    Has(u64),
    /// Metrics are turned off for this server.
    Gone,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

impl Agent {
    fn new(config: Config) -> anyhow::Result<Self> {
        let mut boot = [0; 8];
        getrandom::fill(&mut boot).map_err(|e| anyhow::anyhow!("No random numbers: {e}"))?;
        Ok(Self {
            config,
            boot: boot.iter().map(|b| format!("{b:02x}")).collect(),
            web: reqwest::Client::builder().user_agent("serve-agent").timeout(Duration::from_secs(15)).build().context("The TLS library did not start")?,
            kept: RefCell::default(),
            changed: Notify::new(),
        })
    }

    fn add(&self, mut s: Sample) {
        let mut kept = self.kept.borrow_mut();
        kept.seq += 1;
        s.seq = kept.seq;
        kept.pending.push_back(s);
        if kept.pending.len() > MOST_KEPT {
            kept.pending.pop_front();
        }
    }

    /// Drops the samples that the dashboard keeps.
    fn ack(&self, seq: u64) {
        let pending = &mut self.kept.borrow_mut().pending;
        while pending.front().is_some_and(|s| s.seq <= seq) {
            pending.pop_front();
        }
    }

    fn batch(&self, most: usize) -> Batch {
        let kept = self.kept.borrow();
        Batch {
            boot: self.boot.clone(),
            version: VERSION,
            samples: kept.pending.iter().take(most).cloned().collect(),
            containers: kept.containers.clone(),
            containers_at: kept.containers_at,
        }
    }

    /// Keeps a check of the containers. True: they are not as they were.
    fn set_containers(&self, list: Vec<Container>, at: u64) -> bool {
        let mut kept = self.kept.borrow_mut();
        let is_first = kept.containers_at.replace(at).is_none();
        if kept.containers == list && !is_first {
            return false;
        }
        kept.containers = list;
        kept.dirty = true;
        true
    }

    /// Sends what waits, a part at a time.
    async fn push(&self) {
        if self.config.urls.is_empty() || self.config.token.is_empty() {
            return;
        }
        for _ in 0..25 {
            let batch = self.batch(MOST_SENT);
            let last = batch.samples.last().map(|s| s.seq);
            if last.is_none() && !self.kept.borrow().dirty {
                return;
            }
            // One that fails stays for the next round, or for the dashboard to collect over SSH.
            let Ok(said) = self.send(&batch).await else { return };
            {
                // They may have changed again while it was under way.
                let mut kept = self.kept.borrow_mut();
                if kept.containers_at == batch.containers_at {
                    kept.dirty = false;
                }
            }
            match said {
                Said::Has(seq) => {
                    self.ack(seq);
                    if last.is_none_or(|l| seq < l) {
                        return;
                    }
                }
                Said::Gone => return self.ack(last.unwrap_or(0)),
            }
        }
    }

    /// To the first address that answers, from the one that did last time.
    async fn send(&self, batch: &Batch) -> anyhow::Result<Said> {
        let (all, first) = (self.config.urls.len(), self.kept.borrow().url);
        let mut error = anyhow::anyhow!("There is no address");
        for i in (0..all).map(|i| (first + i) % all) {
            match self.send_to(&self.config.urls[i], batch).await {
                Ok(said) => {
                    self.kept.borrow_mut().url = i;
                    return Ok(said);
                }
                Err(e) => error = e,
            }
        }
        Err(error)
    }

    async fn send_to(&self, url: &str, batch: &Batch) -> anyhow::Result<Said> {
        #[derive(serde::Deserialize)]
        struct Answer {
            ack: u64,
        }
        let res = self.web.post(format!("{url}/api/agent/metrics")).bearer_auth(&self.config.token).json(batch).send().await?;
        match res.status().as_u16() {
            200 => Ok(Said::Has(res.json::<Answer>().await?.ack)),
            410 => Ok(Said::Gone),
            other => bail!("{url} answered {other}"),
        }
    }

    async fn sample(&self, docker: &Docker, machine: &mut Machine, last: &mut docker::Counters) -> Sample {
        let host = machine.look(&self.config.host_data).await;
        Sample { seq: 0, t: now(), host, services: docker.usage(last).await.unwrap_or_default() }
    }

    async fn run(&self, docker: &Docker) {
        let (mut machine, mut last) = (Machine::default(), docker::Counters::default());
        let mut clock = interval(self.config.interval);
        clock.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = clock.tick() => {
                    let s = self.sample(docker, &mut machine, &mut last).await;
                    self.add(s);
                }
                // The dashboard hears of it now, and not at the next sample.
                () = self.changed.notified() => {}
            }
            self.push().await;
        }
    }

    /// Looks at the containers every few seconds.
    async fn watch(&self, docker: &Docker) {
        let mut clock = interval(CHECK_CONTAINERS);
        clock.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            clock.tick().await;
            if let Ok(list) = docker.containers().await
                && self.set_containers(list, now())
            {
                self.changed.notify_one();
            }
        }
    }
}

// One thread: it waits most of the time.
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let config = Config::from_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("drain") => return drain::ask(&config.socket, &args[1..]).await,
        Some("version") => {
            println!("{VERSION}");
            return Ok(());
        }
        _ => {}
    }
    println!("serve-agent {VERSION}: sampling every {}s", config.interval.as_secs());
    let docker = Docker::new(&config.docker)?;
    let agent = Rc::new(Agent::new(config)?);
    use tokio::signal::unix::{SignalKind, signal};
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    tokio::select! {
        () = agent.run(&docker) => {}
        () = agent.watch(&docker) => {}
        () = drain::answer(agent.clone()) => {}
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst},
    };

    use axum::{Json, Router, http::HeaderMap, routing::post};
    use serde_json::{Value, json};

    use super::*;

    fn agent(urls: &[String], token: &str) -> Agent {
        let config = Config { urls: urls.to_vec(), token: token.into(), host_data: "/".into(), interval: Duration::from_secs(30), docker: String::new(), socket: String::new() };
        Agent::new(config).unwrap()
    }

    /// A dashboard that answers with what `say` gives for a batch.
    async fn dashboard(say: impl Fn(&HeaderMap, &Value) -> (u16, Value) + Clone + Send + Sync + 'static) -> String {
        let app = Router::new().route(
            "/api/agent/metrics",
            post(move |h: HeaderMap, Json(b): Json<Value>| async move {
                let (status, body) = say(&h, &b);
                (axum::http::StatusCode::from_u16(status).unwrap(), Json(body))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    fn container(state: &str) -> Container {
        Container { id: "a".into(), service: "s1".into(), state: state.into(), ..Container::default() }
    }

    #[test]
    fn keeps_the_newest_and_forgets_what_arrived() {
        let a = agent(&[], "");
        for _ in 0..MOST_KEPT + 10 {
            a.add(Sample::default());
        }
        let b = a.batch(MOST_KEPT + 100);
        assert_eq!((b.samples.len(), b.samples[0].seq), (MOST_KEPT, 11));
        a.ack(20);
        assert_eq!(a.batch(1).samples[0].seq, 21);
    }

    #[test]
    fn reads_the_interval() {
        assert_eq!(["30s", "2m", "5", "x", "1h"].map(duration), [Some(Duration::from_secs(30)), Some(Duration::from_secs(120)), None, None, None]);
    }

    #[tokio::test]
    async fn samples_wait_while_the_dashboard_is_down() {
        let (up, got) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicUsize::new(0)));
        let url = dashboard({
            let (up, got) = (up.clone(), got.clone());
            move |h, b| {
                if up.load(SeqCst) == 0 {
                    return (502, json!({}));
                }
                if h["authorization"] != "Bearer s1.tok" {
                    return (401, json!({}));
                }
                let samples = b["samples"].as_array().unwrap();
                got.fetch_add(samples.len(), SeqCst);
                (200, json!({ "ack": samples.last().unwrap()["seq"] }))
            }
        })
        .await;
        // The first address does not answer at all.
        let a = agent(&["http://127.0.0.1:1".into(), url], "s1.tok");
        for _ in 0..3 {
            a.add(Sample::default());
            a.push().await;
        }
        assert_eq!(a.batch(MOST_KEPT).samples.len(), 3);
        up.store(1, SeqCst);
        a.add(Sample::default());
        a.push().await;
        assert_eq!((got.load(SeqCst), a.batch(MOST_KEPT).samples.len()), (4, 0));
        assert_eq!(a.kept.borrow().url, 1);
    }

    #[tokio::test]
    async fn a_long_wait_goes_out_in_parts() {
        let calls = Arc::new(AtomicUsize::new(0));
        let url = dashboard({
            let calls = calls.clone();
            move |_, b| {
                calls.fetch_add(1, SeqCst);
                let samples = b["samples"].as_array().unwrap();
                assert!(samples.len() <= MOST_SENT);
                (200, json!({ "ack": samples.last().unwrap()["seq"] }))
            }
        })
        .await;
        let a = agent(&[url], "s.t");
        (0..MOST_SENT * 2 + 1).for_each(|_| a.add(Sample::default()));
        a.push().await;
        assert_eq!((calls.load(SeqCst), a.batch(1).samples.len()), (3, 0));
    }

    #[tokio::test]
    async fn samples_go_when_metrics_are_off() {
        let url = dashboard(|_, _| (410, json!({}))).await;
        let a = agent(&[url], "x.y");
        a.add(Sample::default());
        a.push().await;
        assert!(a.batch(10).samples.is_empty());
    }

    #[tokio::test]
    async fn a_change_of_containers_is_sent_at_once() {
        let (calls, size) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let url = dashboard({
            let (calls, size) = (calls.clone(), size.clone());
            move |_, b| {
                calls.fetch_add(1, SeqCst);
                size.store(b["containers"].as_array().map_or(0, Vec::len), SeqCst);
                (200, json!({ "ack": 0 }))
            }
        })
        .await;
        let a = agent(&[url], "s.t");
        assert!(a.set_containers(vec![container("running")], 1));
        a.push().await;
        assert_eq!((calls.load(SeqCst), size.load(SeqCst)), (1, 1));
        assert!(!a.set_containers(vec![container("running")], 2));
        a.push().await;
        assert_eq!(calls.load(SeqCst), 1);
        assert!(a.set_containers(vec![container("exited")], 3));
        a.push().await;
        assert_eq!(calls.load(SeqCst), 2);
    }
}
