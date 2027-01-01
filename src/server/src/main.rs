//! Serve: the server of the dashboard, the API and sign-in, and the worker (see README.md).

// Some answers are one large json!().
#![recursion_limit = "512"]

mod access;
mod actions;
mod adopt;
mod ai;
mod api;
mod backups;
mod cloudflare;
mod common;
mod compose;
mod config;
mod dashboard;
mod databases;
mod deploy;
mod docker;
mod domains;
mod files;
mod gateway;
mod git;
mod images;
mod instance;
mod machine;
mod mesh;
mod migrate;
mod monitoring;
mod notify;
mod proxy;
mod routes;
mod servers;
mod services;
mod sign_in;
mod stacks;
mod status;
mod tailscale;
mod variables;
mod worker;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::Context;
use axum::serve::ListenerExt;
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

/// musl's own allocator is slow with many threads.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub struct App {
    pub db: PgPool,
    pub cipher: common::crypto::Cipher,
    pub auth_secret: String,
    pub limits: common::rate_limit::RateLimiter,
    pub templates: Arc<services::catalog::Catalog>,
    pub docker: LocalDocker,
    pub machines: machine::Machines,
    pub visitors: access::visitor::Visitors,
    pub attempts: common::attempts::Attempts,
}

pub type Shared = Arc<App>;

/// Docker on this machine. It may start after Serve: asked for only when something needs it.
#[derive(Default)]
pub struct LocalDocker(std::sync::OnceLock<bollard::Docker>);

#[cfg(test)]
impl App {
    /// For tests against a database.
    pub fn for_tests(database_url: &str) -> Self {
        Self {
            db: PgPoolOptions::new().max_connections(5).connect_lazy(database_url).expect("DATABASE_URL is valid"),
            cipher: common::crypto::Cipher::new("test"),
            auth_secret: "test".into(),
            limits: Default::default(),
            templates: Default::default(),
            docker: LocalDocker::default(),
            machines: Default::default(),
            visitors: Default::default(),
            attempts: Default::default(),
        }
    }
}

impl LocalDocker {
    pub fn get(&self) -> anyhow::Result<&bollard::Docker> {
        if let Some(docker) = self.0.get() {
            return Ok(docker);
        }
        let socket = std::env::var("DOCKER_SOCKET").unwrap_or_else(|_| "/var/run/docker.sock".into());
        let docker = bollard::Docker::connect_with_unix(&socket, 60, bollard::API_DEFAULT_VERSION).with_context(|| format!("Docker does not answer at {socket}"))?;
        Ok(self.0.get_or_init(|| docker))
    }
}

const USAGE: &str = "serve-server <web | worker | all | migrate | open-backup <file> <to>>";

fn main() -> anyhow::Result<()> {
    // `cargo run` alone is enough for development. An install gets its settings from Docker.
    if cfg!(debug_assertions) {
        let _ = dotenvy::dotenv();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let role = args.first().cloned().or_else(|| std::env::var("SERVE_ROLE").ok()).unwrap_or_else(|| if cfg!(debug_assertions) { "all" } else { "web" }.into());
    if role == "open-backup" {
        let [_, from, to] = &args[..] else { anyhow::bail!(USAGE) };
        let secret = config::encryption_key()?;
        return instance::backups::open(from.as_ref(), to.as_ref(), &secret);
    }
    anyhow::ensure!(matches!(role.as_str(), "web" | "worker" | "all" | "migrate"), USAGE);
    // Actions call other actions, a whole stack's in one: that is deeper than the usual 2 MB in a debug build. Only
    // what is used of it takes memory.
    tokio::runtime::Builder::new_multi_thread().enable_all().thread_stack_size(8 << 20).build()?.block_on(start(&role))
}

/// Docker asks with SIGTERM, a terminal with SIGINT.
async fn asked_to_stop() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else { return std::future::pending().await };
    tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
}

async fn start(role: &str) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    let config = config::Config::from_env()?;
    // Lazy: it starts while the database is still coming up.
    let db = PgPoolOptions::new()
        .max_connections(config.pool_size)
        .idle_timeout(Duration::from_secs(30))
        .acquire_timeout(Duration::from_secs(10))
        .connect_lazy(&config.database_url)
        .context("DATABASE_URL is not valid")?;
    let app = Arc::new(App {
        db,
        cipher: common::crypto::Cipher::new(&config.encryption_key),
        auth_secret: config.auth_secret.clone(),
        limits: common::rate_limit::RateLimiter::default(),
        templates: Arc::default(),
        docker: LocalDocker::default(),
        machines: machine::Machines::default(),
        visitors: access::visitor::Visitors::default(),
        attempts: common::attempts::Attempts::default(),
    });
    let stop = CancellationToken::new();
    tokio::spawn({
        let stop = stop.clone();
        async move {
            asked_to_stop().await;
            stop.cancel();
        }
    });
    match role {
        "migrate" => migrate::run(&app.db).await,
        "worker" => worker::run(app, stop).await,
        // One program for both, to work on Serve.
        "all" => {
            migrate::run(&app.db).await?;
            tokio::try_join!(serve(app.clone(), &config, stop.clone()), worker::run(app, stop)).map(drop)
        }
        _ => {
            migrate::run(&app.db).await?;
            serve(app, &config, stop).await
        }
    }
}

async fn serve(app: Shared, config: &config::Config, stop: CancellationToken) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind((config.host.as_str(), config.port))
        .await
        .with_context(|| format!("Cannot listen on {}:{}", config.host, config.port))?
        // Pages stream in small parts: without this each waits for the one before to be confirmed.
        .tap_io(|stream| {
            let _ = stream.set_nodelay(true);
        });
    tracing::info!("Listening on {}:{}", config.host, config.port);
    let service = gateway::router(app, config)?.into_make_service_with_connect_info::<SocketAddr>();
    let served = axum::serve(listener, service).with_graceful_shutdown(stop.clone().cancelled_owned());
    tokio::select! {
        () = async { let _ = served.await; } => {}
        // Live streams do not end by themselves, and Docker kills the container after 10 seconds.
        () = async { stop.cancelled().await; tokio::time::sleep(Duration::from_secs(5)).await } => {}
    }
    Ok(())
}
