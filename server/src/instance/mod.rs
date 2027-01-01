//! About this instance: its version, its folder and its way out to the internet.

pub mod backups;
pub mod updates;

use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use chrono::{SecondsFormat, Utc};
use semver::Version;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::settings;

/// The release this image was built as, else the version in package.json.
pub fn version() -> String {
    static OWN: LazyLock<String> = LazyLock::new(|| {
        let package: serde_json::Value = serde_json::from_str(include_str!("../../../package.json")).expect("package.json is JSON");
        package["version"].as_str().unwrap_or("0.0.0").to_owned()
    });
    let built = std::env::var("SERVE_BUILD_VERSION").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| OWN.clone());
    built.strip_prefix(['v', 'V']).map(str::to_owned).unwrap_or(built)
}

/// The GitHub repository releases and templates come from.
pub fn update_repository() -> String {
    std::env::var("SERVE_UPDATE_REPO").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "serve-bd/serve".into())
}

/// Where Serve keeps all of its state on this server.
pub fn data_dir() -> PathBuf {
    std::env::var_os("SERVE_DATA_DIR").map_or_else(|| "/data/serve".into(), PathBuf::from)
}

/// For requests to other services: one client, so connections are used again.
pub fn http() -> &'static reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);
    &CLIENT
}

/// The same, but a redirect is an answer of its own.
pub fn http_direct() -> &'static reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().expect("the TLS library starts"));
    &CLIENT
}

/// Whether version `a` comes after `b`. One that cannot be read is not newer.
pub fn is_newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| Version::parse(v.trim_start_matches(['v', 'V'])).ok();
    matches!((parse(a), parse(b)), (Some(a), Some(b)) if a.cmp_precedence(&b) == Ordering::Greater)
}

/// Installed with install.sh: a Compose project the updater can recreate. Else it is updated by hand.
pub fn is_compose_install() -> bool {
    let socket = std::env::var("DOCKER_SOCKET").unwrap_or_else(|_| "/var/run/docker.sock".into());
    std::env::var_os("SERVE_ROLE").is_some_and(|r| !r.is_empty()) && data_dir().join("docker-compose.yml").exists() && Path::new(&socket).exists()
}

/// Asks GitHub for the newest release and remembers the answer.
pub async fn check_for_updates(db: &PgPool) -> crate::error::Result<Value> {
    let beta = settings::get(db, "updateChannel").await?.is_some_and(|c| c == "beta");
    let mut check = json!({ "checkedAt": now_iso(), "latest": null, "url": null, "notes": null, "publishedAt": null, "error": null });
    match newest_release(beta).await {
        Ok(Some(r)) => {
            let text = |key: &str| r[key].as_str().filter(|v| !v.is_empty());
            check["latest"] = json!(text("tag_name").map(|t| t.strip_prefix(['v', 'V']).unwrap_or(t)));
            check["url"] = json!(text("html_url"));
            check["notes"] = json!(text("body").map(|b| b.chars().take(8000).collect::<String>()));
            check["publishedAt"] = json!(text("published_at"));
        }
        Ok(None) => {}
        Err(e) => check["error"] = json!(format!("{e:#}")),
    }
    settings::save(db, "updateCheck", Some(&check)).await?;
    Ok(check)
}

async fn newest_release(beta: bool) -> anyhow::Result<Option<Value>> {
    let url = format!("https://api.github.com/repos/{}/releases{}", update_repository(), if beta { "?per_page=50" } else { "/latest" });
    let mut ask = http().get(url).header("accept", "application/vnd.github+json").header("user-agent", format!("serve/{}", version())).timeout(Duration::from_secs(10));
    if let Some(token) = std::env::var("SERVE_UPDATE_TOKEN").ok().filter(|t| !t.is_empty()) {
        ask = ask.bearer_auth(token);
    }
    let answer = ask.send().await?;
    match answer.status().as_u16() {
        404 => return Ok(None),
        code if code >= 400 => anyhow::bail!("GitHub answered {code}"),
        _ => {}
    }
    Ok(match answer.json().await? {
        Value::Array(list) => newest_of(list),
        one => Some(one),
    })
}

/// The newest release of Serve itself, betas included. The CLI's releases (cli-v…) share the list.
fn newest_of(list: Vec<Value>) -> Option<Value> {
    let tag = |r: &Value| r["tag_name"].as_str().unwrap_or_default().to_owned();
    let own = |r: &Value| r["draft"] != true && tag(r).trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit());
    list.into_iter().filter(own).reduce(|a, b| if is_newer(&tag(&b), &tag(&a)) { b } else { a })
}

/// Now, as JavaScript writes it.
pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_versions() {
        assert!(is_newer("v1.10.0", "1.9.9") && is_newer("1.0.0", "1.0.0-beta.2"));
        assert!(!is_newer("1.0.0", "1.0.0") && !is_newer("latest", "1.0.0"));
        let list = json!([{ "tag_name": "cli-v9.0.0" }, { "tag_name": "v1.2.0" }, { "tag_name": "v1.3.0-beta.1" }, { "tag_name": "v2.0.0", "draft": true }]);
        assert_eq!(newest_of(list.as_array().unwrap().clone()).unwrap()["tag_name"], "v1.3.0-beta.1");
    }
}
