use std::env;

use anyhow::Context;

pub struct Config {
    pub host: String,
    pub port: u16,
    pub database_url: String,
    pub pool_size: u32,
    pub encryption_key: String,
    /// Signs the session cookies.
    pub auth_secret: String,
    /// Folder of the built dashboard (web/dist). Unset: there are no pages, only the API.
    pub web_dir: Option<String>,
}

/// A variable that is set and not empty.
fn var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

fn required(name: &str) -> anyhow::Result<String> {
    var(name).with_context(|| format!("Missing required environment variable {name}"))
}

fn number<T: std::str::FromStr>(name: &str, default: T) -> anyhow::Result<T> {
    match var(name) {
        Some(v) => v.parse().ok().with_context(|| format!("{name} is not a valid number: {v}")),
        None => Ok(default),
    }
}

/// What secrets in the database are sealed with.
pub fn encryption_key() -> anyhow::Result<String> {
    var("SERVE_ENCRYPTION_KEY").map_or_else(|| required("BETTER_AUTH_SECRET"), Ok)
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            host: var("SERVE_BIND").unwrap_or_else(|| "0.0.0.0".into()),
            // In development Vite has 3000, and asks here.
            port: number("PORT", if cfg!(debug_assertions) { 3001 } else { 3000 })?,
            database_url: required("DATABASE_URL")?,
            pool_size: number("DATABASE_POOL_SIZE", 10)?,
            auth_secret: required("BETTER_AUTH_SECRET")?,
            encryption_key: encryption_key()?,
            web_dir: var("SERVE_WEB_DIR"),
        })
    }
}
