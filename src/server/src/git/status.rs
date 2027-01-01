//! What a deployment says at the git provider: a check next to its commit, and at GitHub a deployment of its own. A
//! provider that is slow or says no never holds up a deploy: these are jobs.

use anyhow::bail;
use chrono::Utc;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    Login, Target, ask, github, is_public,
    providers::{api, data_center_path, token_header},
    token,
    webhooks::path_of,
};
use crate::{
    App,
    common::{net::component, settings},
    dashboard::{Service, prefer_https},
    worker::queue::{Job, enqueue},
};

/// A refusal is not asked again at each deploy: not for this long.
const PAUSE_MS: i64 = 30 * 60_000;

/// The provider that takes statuses for a login. None: an SSH key has no API.
pub fn provider_of(provider: &str) -> Option<&'static str> {
    match provider {
        "github" | "github-app" => Some("github"),
        "gitlab" => Some("gitlab"),
        "gitea" => Some("gitea"),
        "bitbucket" => Some("bitbucket"),
        "bitbucket-dc" => Some("bitbucket-dc"),
        _ => None,
    }
}

/// The first line that says something, cut to fit.
fn short(text: &str, most: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    if line.chars().count() <= most {
        return line.to_owned();
    }
    format!("{}…", line.chars().take(most - 1).collect::<String>().trim_end())
}

/// A deployment's state, and a few words about it. GitHub takes 140 characters.
fn said(status: &str, error: Option<&str>) -> (&'static str, String) {
    let error = error.filter(|e| !e.is_empty());
    match status {
        "waiting" => ("pending", "Waiting for approval".into()),
        "queued" => ("pending", "Waiting to build".into()),
        "building" => ("running", "Building".into()),
        "deploying" => ("running", "Deploying".into()),
        "success" => ("success", "Deployed".into()),
        "failed" => ("failure", error.map_or_else(|| "Failed".into(), |e| short(&format!("Failed: {}", e.strip_prefix("Error: ").unwrap_or(e)), 140))),
        "superseded" => ("cancelled", "Skipped, a newer commit deployed".into()),
        _ => (
            "cancelled",
            match error {
                Some(e) if e.starts_with("Rejected by ") => "Rejected".into(),
                Some(e) => short(&format!("Not deployed: {e}"), 140),
                None => "Cancelled".into(),
            },
        ),
    }
}

/// The provider's word for a state.
fn word(provider: &str, state: &str) -> &'static str {
    match (provider, state) {
        ("gitlab", "pending") => "pending",
        ("gitlab", "running") => "running",
        ("gitlab", "failure") => "failed",
        ("gitlab", "cancelled") => "canceled",
        ("bitbucket" | "bitbucket-dc", "pending" | "running") => "INPROGRESS",
        ("bitbucket" | "bitbucket-dc", "success") => "SUCCESSFUL",
        ("bitbucket" | "bitbucket-dc", "failure") => "FAILED",
        ("bitbucket", _) => "STOPPED",
        ("bitbucket-dc", _) => "CANCELLED",
        (_, "pending" | "running") => "pending",
        (_, "success") => "success",
        (_, "failure") => "failure",
        _ => "error",
    }
}

fn is_commit(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

struct Place<'a> {
    api: String,
    repo: String,
    sha: String,
    context: &'a str,
    key: &'a str,
    page: Option<&'a str>,
}

/// The address and body that set a status.
fn request(provider: &str, p: &Place<'_>, state: &str, description: &str) -> (String, Value) {
    let Place { api, repo, sha, context, key, page } = p;
    let state = word(provider, state);
    match provider {
        "gitlab" => {
            let mut body = json!({ "state": state, "name": context, "description": description });
            if let Some(page) = page {
                body["target_url"] = json!(page);
            }
            (format!("{api}/projects/{}/statuses/{sha}", component(repo)), body)
        }
        "bitbucket" => {
            let url = page.map_or_else(|| format!("https://bitbucket.org/{repo}/commits/{sha}"), str::to_owned);
            (format!("{api}/repositories/{repo}/commit/{sha}/statuses/build"), json!({ "key": key, "state": state, "name": context, "description": description, "url": url }))
        }
        "bitbucket-dc" => {
            let path = data_center_path(repo);
            let url = page.map_or_else(|| format!("{}/{path}/commits/{sha}", api.split("/rest/api/").next().unwrap_or_default()), str::to_owned);
            (format!("{api}/{path}/commits/{sha}/builds"), json!({ "key": key, "state": state, "name": context, "description": description, "url": url }))
        }
        _ => {
            let mut body = json!({ "state": state, "context": context, "description": description });
            if let Some(page) = page {
                body["target_url"] = json!(page);
            }
            (format!("{api}/repos/{repo}/statuses/{sha}"), body)
        }
    }
}

fn hint(provider: &str) -> &'static str {
    match provider {
        "github-app" => "GitHub refused the status: the app needs the Commit statuses permission. Accept the new permission in GitHub.",
        "github" => "GitHub refused the status: the token needs the repo:status scope (Commit statuses: read and write for a fine-grained token).",
        "gitlab" => "GitLab refused the status: the token needs the api scope and at least the Developer role.",
        "gitea" => "Gitea refused the status: the token needs the write:repository scope.",
        "bitbucket" => "Bitbucket refused the status: the token needs write access to the repository.",
        "bitbucket-dc" => "Bitbucket refused the status: the token needs read access to the repository, on Bitbucket 7.4 or newer.",
        _ => "The provider refused the status.",
    }
}

fn deployment_hint(provider: &str) -> &'static str {
    if provider == "github-app" {
        "GitHub refused the deployment: the app needs the Deployments permission (read and write). Add it in the app's settings on GitHub, then accept it."
    } else {
        "GitHub refused the deployment: the token needs the repo_deployment scope (Deployments: read and write for a fine-grained token)."
    }
}

enum Answer {
    /// With what it said.
    Sent(String),
    /// The login may not do it.
    Refused,
    /// `again`: it may work a little later.
    Failed { again: bool, why: String },
}

fn read(provider: &str, status: u16, text: String) -> Answer {
    // GitLab does not take the same state twice.
    if (200..300).contains(&status) || (provider == "gitlab" && status == 400 && text.to_lowercase().contains("cannot transition status")) {
        return Answer::Sent(text);
    }
    if matches!(status, 401 | 403 | 404) {
        return Answer::Refused;
    }
    let said: Value = serde_json::from_str(&text).unwrap_or_default();
    let m = [&said["message"], &said["error"], &said["errors"][0]].into_iter().find(|v| !v.is_null()).cloned().unwrap_or_default();
    let detail = m.as_str().or_else(|| m["message"].as_str()).unwrap_or_default();
    let name = match provider_of(provider) {
        Some("github") => "GitHub",
        Some("gitlab") => "GitLab",
        Some("gitea") => "Gitea",
        Some(_) => "Bitbucket",
        None => "The provider",
    };
    let detail = if detail.is_empty() { String::new() } else { format!(": {}", short(detail, 200)) };
    Answer::Failed { again: status == 429 || status >= 500, why: format!("{name} answered HTTP {status}{detail}") }
}

/// Sends with the login's token, and once more with a new one when it was refused.
async fn send(app: &App, l: &Login, url: &str, body: &Value) -> Answer {
    let is_app = l.provider == "github-app";
    let once = async |fresh: bool| {
        let t = if is_app {
            if fresh {
                github::forget_token(&l.id).await;
            }
            github::token(app, l).await?
        } else {
            token(app, l, fresh).await?
        };
        let (name, value) = if is_app { ("authorization", format!("Bearer {t}")) } else { token_header(&l.provider, &t, l.is_oauth()) };
        let accept = if provider_of(&l.provider) == Some("github") { "application/vnd.github+json" } else { "application/json" };
        let lines = [("accept", accept), ("content-type", "application/json"), (name, value.as_str())];
        anyhow::Ok(tokio::time::timeout(std::time::Duration::from_secs(15), ask(app, Target::of(l), Method::POST, url, &lines, Some(body.to_string()))).await)
    };
    let mut done = once(false).await;
    if let Ok(Ok(Ok(a))) = &done
        && ((a.status == 401 && (is_app || l.is_oauth())) || (a.status == 403 && is_app))
    {
        done = once(true).await;
    }
    match done {
        // Without a token there is nothing to try again.
        Err(e) => Answer::Failed { again: false, why: format!("{e:#}") },
        Ok(Err(_)) => Answer::Failed { again: true, why: "No answer from the provider: it took too long".into() },
        Ok(Ok(Err(e))) => Answer::Failed { again: true, why: format!("No answer from the provider: {e:#}") },
        Ok(Ok(Ok(a))) => read(&l.provider, a.status, a.text),
    }
}

/* Refusals, kept for each login */

fn pause_key(login: &str, deployments: bool) -> String {
    format!("commitStatusBlock:{login}{}", if deployments { ":deployments" } else { "" })
}

/// New rights, or a new token: what was refused is tried again.
pub async fn forget_refusals(app: &App, login: &str) -> sqlx::Result<()> {
    sqlx::query("delete from setting where key = any($1)").bind([pause_key(login, false), pause_key(login, true)]).execute(&app.db).await.map(drop)
}

/// The refusal a login got lately, for the settings page.
pub async fn refusal(app: &App, login: &str, deployments: bool) -> anyhow::Result<Option<String>> {
    let saved = settings::get(&app.db, &pause_key(login, deployments)).await?;
    Ok(saved.filter(|b| b["until"].as_i64().is_some_and(|u| u > Utc::now().timestamp_millis())).and_then(|b| b["message"].as_str().map(str::to_owned)))
}

async fn pause(app: &App, login: &str, deployments: bool, message: &str) -> sqlx::Result<()> {
    let value = json!({ "message": message, "until": Utc::now().timestamp_millis() + PAUSE_MS });
    settings::save(&app.db, &pause_key(login, deployments), Some(&value)).await
}

/* Reports */

#[derive(FromRow)]
struct Row {
    id: String,
    service_id: String,
    status: String,
    error: Option<String>,
    commit_sha: Option<String>,
    rollback_of: Option<String>,
    uploaded: bool,
    github_deployment_id: Option<String>,
    project_id: String,
    /// The app a preview belongs to, else the service.
    name: String,
    is_preview: bool,
    environment: Option<String>,
    source: Value,
    owner_source: Value,
}

async fn load(app: &App, id: &str) -> sqlx::Result<Option<(Row, Login)>> {
    let row: Option<Row> = sqlx::query_as(
        "select d.id, d.service_id, d.status, d.error, d.commit_sha, d.rollback_of, d.upload is not null as uploaded, d.github_deployment_id, s.project_id,
           coalesce(p.name, s.name) as name, p.id is not null as is_preview, e.name as environment, coalesce(s.source, 'null') as source, coalesce(p.source, s.source, 'null') as owner_source
         from deployment d join service s on s.id = d.service_id left join service p on p.id = s.parent_service_id left join environment e on e.id = s.environment_id where d.id = $1",
    )
    .bind(id)
    .fetch_optional(&app.db)
    .await?;
    let Some(row) = row.filter(|r| r.source["type"] == "git" && r.source["repository"].as_str().is_some_and(|r| !r.is_empty())) else { return Ok(None) };
    let login = match row.source["credentialId"].as_str().filter(|c| !c.is_empty()) {
        Some(id) => Login::find(app, id).await?,
        None => None,
    };
    Ok(login.map(|l| (row, l)))
}

/// One line in the deployment's log, once, when a status could not be sent.
async fn note(app: &App, id: &str, why: &str) -> sqlx::Result<()> {
    const MARK: &str = "Commit status not sent: ";
    sqlx::query("update deployment set logs = logs || $2 where id = $1 and position($3 in logs) = 0")
        .bind(id)
        .bind(format!("{MARK}{why}\n"))
        .bind(MARK)
        .execute(&app.db)
        .await
        .map(drop)
}

async fn page_of(app: &App, r: &Row) -> anyhow::Result<Option<String>> {
    let base = settings::public_base_url(&app.db).await?;
    if !is_public(&base) {
        return Ok(None);
    }
    let base = prefer_https(base).await;
    Ok(Some(format!("{}/projects/{}/services/{}/deployments/{}", base.trim_end_matches('/'), r.project_id, r.service_id, r.id)))
}

/// Sends a deployment's state to its provider: the job "commit.status". `expected`: the state it was queued for.
/// When the deployment moved on, the job of the newer state sends that one. `last`: it is not tried again.
pub async fn report(app: &App, id: &str, expected: Option<&str>, last: bool) -> anyhow::Result<()> {
    let Some((r, l)) = load(app, id).await? else { return Ok(()) };
    let Some(sha) = r.commit_sha.as_deref().filter(|s| is_commit(s)).map(str::to_lowercase) else { return Ok(()) };
    if expected.is_some_and(|e| e != r.status) || r.uploaded {
        return Ok(());
    }
    let status = Box::pin(report_status(app, &r, &l, &sha, last)).await;
    // One that fails does not stop the other.
    let deployment = Box::pin(report_deployment(app, &r, &l, &sha, last)).await;
    status.and(deployment)
}

async fn report_status(app: &App, r: &Row, l: &Login, sha: &str, last: bool) -> anyhow::Result<()> {
    let Some(provider) = provider_of(&l.provider) else { return Ok(()) };
    if r.owner_source["commitStatuses"] == false || r.rollback_of.is_some() {
        return Ok(());
    }
    if let Some(why) = refusal(app, &l.id, false).await? {
        return Ok(note(app, &r.id, &why).await?);
    }
    let base = l.own_server();
    let repo = match path_of(r.source["repository"].as_str().unwrap_or_default(), base) {
        Ok(repo) => repo,
        Err(e) => return Ok(note(app, &r.id, &format!("{e:#}")).await?),
    };
    let page = page_of(app, r).await?;
    // Services, environments and previews of one repository each have a check of their own.
    let place = r.environment.as_deref().filter(|e| !e.is_empty() && *e != "production").map(|e| format!(" ({e})")).unwrap_or_default();
    let context = format!("{} / {}{}", crate::notify::email::brand(app).await, r.name, if r.is_preview { " (preview)" } else { &place });
    let key: String = format!("serve-{}", r.service_id).chars().take(40).collect();
    let (state, description) = said(&r.status, r.error.as_deref());
    let (url, body) = request(provider, &Place { api: api(provider, base), repo, sha: sha.into(), context: &context, key: &key, page: page.as_deref() }, state, &description);
    match send(app, l, &url, &body).await {
        Answer::Sent(_) => {}
        Answer::Refused => {
            let why = hint(&l.provider);
            pause(app, &l.id, false, why).await?;
            note(app, &r.id, why).await?;
        }
        Answer::Failed { again: true, why } if !last => bail!(why),
        Answer::Failed { why, .. } => note(app, &r.id, &why).await?,
    }
    Ok(())
}

/// The state of a deployment at GitHub.
fn github_state(status: &str) -> &'static str {
    match status {
        "waiting" => "pending",
        "queued" => "queued",
        "building" | "deploying" => "in_progress",
        "success" => "success",
        "failed" => "failure",
        _ => "inactive",
    }
}

/// Asks GitHub; None when it said no, which is kept.
async fn tell_github(app: &App, l: &Login, url: &str, body: &Value, last: bool) -> anyhow::Result<Option<String>> {
    match send(app, l, url, body).await {
        Answer::Sent(text) => return Ok(Some(text)),
        Answer::Refused => pause(app, &l.id, true, deployment_hint(&l.provider)).await?,
        Answer::Failed { again: true, why } if !last => bail!(why),
        Answer::Failed { why, .. } => tracing::error!("[github-deployments] {why}"),
    }
    Ok(None)
}

async fn report_deployment(app: &App, r: &Row, l: &Login, sha: &str, last: bool) -> anyhow::Result<()> {
    if r.owner_source["githubDeployments"] != true || provider_of(&l.provider) != Some("github") || refusal(app, &l.id, true).await?.is_some() {
        return Ok(());
    }
    let state = github_state(&r.status);
    // Nothing to take back.
    if r.github_deployment_id.is_none() && state == "inactive" {
        return Ok(());
    }
    let base = l.own_server();
    let at = format!("{}/repos/{}/deployments", api("github", base), path_of(r.source["repository"].as_str().unwrap_or_default(), base)?);
    let id = match &r.github_deployment_id {
        Some(id) => id.clone(),
        None => {
            let environment = r.environment.as_deref().unwrap_or("production");
            let body = json!({
                "ref": sha, "environment": format!("{} / {}", r.name, if r.is_preview { "preview" } else { environment }),
                "description": format!("Deployed by {}", crate::notify::email::brand(app).await), "auto_merge": false, "required_contexts": [],
                "transient_environment": r.is_preview, "production_environment": !r.is_preview && environment == "production",
            });
            let Some(text) = tell_github(app, l, &at, &body, last).await? else { return Ok(()) };
            let Some(id) = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["id"].as_i64()) else { return Ok(()) };
            sqlx::query("update deployment set github_deployment_id = $2 where id = $1").bind(&r.id).bind(id.to_string()).execute(&app.db).await?;
            id.to_string()
        }
    };
    let mut body = json!({ "state": state, "auto_inactive": false, "description": said(&r.status, r.error.as_deref()).1 });
    if let Some(page) = page_of(app, r).await? {
        body["log_url"] = json!(page);
    }
    if state == "success" {
        let site: Option<(String, bool)> =
            sqlx::query_as("select hostname, https from domain where service_id = $1 and coalesce(redirect_to, '') = '' and hostname not like '*%' order by created_at limit 1")
                .bind(&r.service_id)
                .fetch_optional(&app.db)
                .await?;
        if let Some((name, https)) = site {
            body["environment_url"] = json!(format!("http{}://{name}", if https { "s" } else { "" }));
        }
    }
    if tell_github(app, l, &format!("{at}/{id}/statuses"), &body, last).await?.is_none() || state != "success" {
        return Ok(());
    }
    // The one before is over.
    let before: Option<String> = sqlx::query_scalar(
        "select github_deployment_id from deployment where service_id = $1 and status = 'success' and github_deployment_id is not null and id <> $2 order by created_at desc limit 1",
    )
    .bind(&r.service_id)
    .bind(&r.id)
    .fetch_optional(&app.db)
    .await?;
    if let Some(before) = before {
        tell_github(app, l, &format!("{at}/{before}/statuses"), &json!({ "state": "inactive", "auto_inactive": false }), last).await?;
    }
    Ok(())
}

/// Before services are removed: what they had live at GitHub is not any more. A job says so.
pub async fn retire_live(app: &App, services: &[Service]) -> sqlx::Result<()> {
    let ids: Vec<&str> = services.iter().map(|s| s.id.as_str()).collect();
    let live: Vec<(String, String)> = sqlx::query_as(
        "select distinct on (service_id) service_id, github_deployment_id from deployment where service_id = any($1) and status = 'success' and github_deployment_id is not null
         order by service_id, created_at desc",
    )
    .bind(ids)
    .fetch_all(&app.db)
    .await?;
    for (service, id) in live {
        let Some(source) =
            services.iter().find(|s| s.id == service).map(Service::source).filter(|s| s["type"] == "git" && s["credentialId"].as_str().is_some_and(|c| !c.is_empty()))
        else {
            continue;
        };
        let payload = json!({ "credentialId": source["credentialId"], "repository": source["repository"], "id": id });
        enqueue(&app.db, Job { kind: "github.inactive", payload, key: Some(&format!("commit-status:{service}")), attempts: 3, ..Job::default() }).await?;
    }
    Ok(())
}

/// The job "github.inactive".
pub async fn mark_inactive(app: &App, payload: &Value, last: bool) -> anyhow::Result<()> {
    let text = |key: &str| payload[key].as_str().unwrap_or_default();
    let Some(l) = Login::find(app, text("credentialId")).await? else { return Ok(()) };
    if refusal(app, &l.id, true).await?.is_some() {
        return Ok(());
    }
    let base = l.own_server();
    let url = format!("{}/repos/{}/deployments/{}/statuses", api("github", base), path_of(text("repository"), base)?, text("id"));
    match send(app, &l, &url, &json!({ "state": "inactive", "auto_inactive": false })).await {
        Answer::Failed { again: true, why } if !last => bail!(why),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_and_requests() {
        assert_eq!(said("failed", Some("Error: \n x")), ("failure", "Failed:".into()));
        assert_eq!(said("failed", Some("Error: no\nmore")), ("failure", "Failed: no".into()));
        assert_eq!(said("cancelled", Some("Rejected by Ann")).1, "Rejected");
        assert_eq!(short(&"x".repeat(200), 140).chars().count(), 140);
        let p = |api: &str| Place { api: api.into(), repo: "K/r".into(), sha: "s".into(), context: "Serve / web", key: "k", page: None };
        let (url, body) = request("bitbucket-dc", &p("https://b.x/rest/api/1.0"), "cancelled", "d");
        assert_eq!(url, "https://b.x/rest/api/1.0/projects/K/repos/r/commits/s/builds");
        assert_eq!(body, json!({ "key": "k", "state": "CANCELLED", "name": "Serve / web", "description": "d", "url": "https://b.x/projects/K/repos/r/commits/s" }));
        assert_eq!(request("gitlab", &p("a"), "failure", "d"), ("a/projects/K%2Fr/statuses/s".into(), json!({ "state": "failed", "name": "Serve / web", "description": "d" })));
        assert!(matches!(read("gitlab", 400, r#"{"message":"Cannot transition status via :run"}"#.into()), Answer::Sent(_)));
        assert!(matches!(read("github", 502, String::new()), Answer::Failed { again: true, .. }));
        assert!(matches!(read("github", 422, r#"{"message":"no commit"}"#.into()), Answer::Failed { again: false, why } if why == "GitHub answered HTTP 422: no commit"));
        assert!(is_commit(&"a".repeat(40)) && !is_commit("abc"));
    }
}
