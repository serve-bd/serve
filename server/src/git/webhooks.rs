//! Webhooks Serve adds to repositories by itself. A GitHub App needs none: it gets the events of its repositories.

use std::sync::LazyLock;

use anyhow::{anyhow, bail};
use regex::Regex;
use reqwest::Method;
use serde_json::{Value, json};
use url::Url;

use super::{
    Login, Rejected, Target, ask,
    providers::{api, data_center_path, token_header},
    webhook_base, with_token,
};
use crate::{App, common::net::component, instance::now_iso, notify::email};

fn label(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "github" => "GitHub",
        "gitlab" => "GitLab",
        "gitea" => "Gitea",
        "bitbucket" => "Bitbucket",
        "bitbucket-dc" => "Bitbucket Data Center",
        _ => return None,
    })
}

/// owner/repository (at GitLab: group/subgroup/repository) of a clone address. The folder a server people run
/// themselves may be in is left out.
pub fn path_of(repository: &str, base: Option<&str>) -> anyhow::Result<String> {
    static SSH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w.+-]+@[^:/]+:").expect("the pattern is valid"));
    static PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^~?[A-Za-z0-9_.-]+(/~?[A-Za-z0-9_.-]+)+$").expect("the pattern is valid"));
    let whole = repository.trim();
    let in_base = base.and_then(|b| whole.strip_prefix(b.trim_end_matches('/'))?.strip_prefix('/'));
    let rest = match (in_base, SSH.find(whole)) {
        (Some(rest), _) => rest.to_owned(),
        (None, Some(host)) => whole[host.end()..].to_owned(),
        _ => Url::parse(whole).map_or_else(|_| whole.to_owned(), |u| u.path().trim_start_matches('/').to_owned()),
    };
    let rest = rest.trim_end_matches('/').trim_end_matches(".git");
    if !PATH.is_match(rest) || rest.split('/').any(|p| p.chars().all(|c| c == '.')) {
        bail!("Could not read the repository path from {repository}.");
    }
    Ok(rest.to_owned())
}

/// Where the webhooks of a repository are.
fn hooks(provider: &str, base: Option<&str>, path: &str) -> String {
    let api = api(provider, base);
    match provider {
        "gitlab" => format!("{api}/projects/{}/hooks", component(path)),
        "bitbucket" => format!("{api}/repositories/{path}/hooks"),
        "bitbucket-dc" => format!("{api}/{}/webhooks", data_center_path(path)),
        _ => format!("{api}/repos/{path}/hooks"),
    }
}

/// What makes a webhook for pushes and pull requests.
fn wanted(provider: &str, url: &str, secret: &str, name: &str) -> Value {
    match provider {
        "gitlab" => json!({ "url": url, "token": secret, "push_events": true, "merge_requests_events": true, "enable_ssl_verification": url.starts_with("https://") }),
        "gitea" => json!({ "type": "gitea", "active": true, "events": ["push", "pull_request"], "config": { "url": url, "content_type": "json", "secret": secret } }),
        "bitbucket" => json!({
            "description": name, "url": url, "active": true, "secret": secret,
            "events": ["repo:push", "pullrequest:created", "pullrequest:updated", "pullrequest:fulfilled", "pullrequest:rejected"],
        }),
        "bitbucket-dc" => json!({
            "name": name, "url": url, "active": true, "configuration": { "secret": secret },
            "events": ["repo:refs_changed", "pr:opened", "pr:from_ref_updated", "pr:merged", "pr:declined", "pr:deleted"],
        }),
        _ => json!({ "name": "web", "active": true, "events": ["push", "pull_request"], "config": { "url": url, "content_type": "json", "secret": secret, "insecure_ssl": "0" } }),
    }
}

async fn send(app: &App, login: &Login, method: Method, url: &str, body: Option<Value>) -> anyhow::Result<Value> {
    let (method, body) = (&method, body.as_ref());
    with_token(app, login, |token| {
        Box::pin(async move {
            let (name, value) = token_header(&login.provider, &token, login.is_oauth());
            let lines = [("accept", "application/json"), ("content-type", "application/json"), ("user-agent", "serve"), (name, value.as_str())];
            let answer = ask(app, Target::of(login), method.clone(), url, &lines, body.map(Value::to_string)).await?;
            let said: Value = serde_json::from_str(&answer.text).unwrap_or_default();
            let detail = ["message", "error_description", "error"].iter().find_map(|k| said[k].as_str().or(said["error"][k].as_str()));
            match answer.status {
                401 => Err(Rejected("the token was rejected.".into()).into()),
                // Deleted by hand.
                404 if *method == Method::DELETE => Ok(Value::Null),
                code @ (403 | 404) => bail!("The token cannot manage webhooks on this repository (HTTP {code}). {}", detail.unwrap_or("Give it webhook or admin access.")),
                _ if answer.is_ok() => Ok(said),
                code => bail!("HTTP {code}{}", detail.map(|d| format!(": {d}")).unwrap_or_default()),
            }
        })
    })
    .await
}

async fn login_of(app: &App, source: &Value) -> sqlx::Result<Option<Login>> {
    match source["credentialId"].as_str().filter(|i| !i.is_empty()) {
        Some(id) => Ok(Login::find(app, id).await?.filter(|l| label(&l.provider).is_some())),
        None => Ok(None),
    }
}

async fn save(app: &App, service_id: &str, webhook: &Value) -> sqlx::Result<()> {
    sqlx::query("update service set source = source || jsonb_build_object('webhook', $2::jsonb) where id = $1 and source->>'type' = 'git'")
        .bind(service_id)
        .bind(webhook)
        .execute(&app.db)
        .await?;
    Ok(())
}

/// Removes the webhook a source knows of from its repository. Returns why it could not.
pub async fn remove(app: &App, source: &Value) -> Option<String> {
    let hook = &source["webhook"]["id"];
    let id = hook.as_str().map(str::to_owned).or_else(|| hook.as_i64().map(|n| n.to_string())).filter(|_| source["type"] == "git")?;
    let done = async {
        let Some(login) = login_of(app, source).await? else { return Ok(()) };
        let path = path_of(source["repository"].as_str().unwrap_or_default(), login.own_server())?;
        send(app, &login, Method::DELETE, &format!("{}/{}", hooks(&login.provider, login.own_server(), &path), component(&id)), None).await.map(drop)
    };
    done.await.err().map(|e: anyhow::Error| format!("{e:#}"))
}

/// Adds the webhook of a service to its repository, in the place of an older one. What came of it is kept with
/// the service. None: its login cannot do that (an SSH key, a public repository).
pub async fn register(app: &App, service_id: &str) -> sqlx::Result<Option<Value>> {
    let row: Option<(Value, String)> = sqlx::query_as("select source, webhook_secret from service where id = $1 and parent_service_id is null and source->>'type' = 'git'")
        .bind(service_id)
        .fetch_optional(&app.db)
        .await?;
    let Some((source, secret)) = row else { return Ok(None) };
    let Some(login) = login_of(app, &source).await? else {
        if !source["webhook"].is_null() {
            save(app, service_id, &Value::Null).await?;
        }
        return Ok(None);
    };
    let provider = login.provider.as_str();
    let mut hook = json!({ "provider": provider, "id": null, "url": null, "createdAt": now_iso(), "error": null });
    let made: anyhow::Result<()> = async {
        let base = match webhook_base(app, label(provider).unwrap_or_default()).await? {
            Ok(base) => base,
            Err(why) => {
                // One that is there goes on working.
                if !source["webhook"]["id"].is_null() {
                    hook = source["webhook"].clone();
                }
                bail!(why);
            }
        };
        let url = format!("{base}/api/webhooks/git/{service_id}");
        hook["url"] = json!(url);
        remove(app, &source).await;
        let path = path_of(source["repository"].as_str().unwrap_or_default(), login.own_server())?;
        let body = wanted(provider, &url, &secret, &email::brand(app).await);
        let answer = send(app, &login, Method::POST, &hooks(provider, login.own_server(), &path), Some(body)).await?;
        let id = &answer[if provider == "bitbucket" { "uuid" } else { "id" }];
        let id = id.as_str().map(str::to_owned).or_else(|| id.as_i64().map(|n| n.to_string()));
        hook["id"] = json!(id.ok_or_else(|| anyhow!("The provider did not return a webhook id."))?);
        Ok(())
    }
    .await;
    if let Err(e) = made {
        hook["error"] = json!(format!("{e:#}"));
    }
    save(app, service_id, &hook).await?;
    Ok(Some(hook))
}

/// After a service got another source: the old repository loses its webhook and the new one gets it.
pub async fn follow(app: &App, before: &Value, service_id: &str) -> sqlx::Result<()> {
    let now: Option<Option<Value>> = sqlx::query_scalar("select source from service where id = $1").bind(service_id).fetch_optional(&app.db).await?;
    let now = now.flatten().unwrap_or_default();
    let (was_git, is_git) = (before["type"] == "git", now["type"] == "git");
    if was_git && is_git && before["repository"] == now["repository"] && before["credentialId"] == now["credentialId"] {
        // Saving the source again must not lose it.
        if !before["webhook"].is_null() && now["webhook"].is_null() {
            save(app, service_id, &before["webhook"]).await?;
        }
        return Ok(());
    }
    if was_git && let Some(why) = remove(app, before).await {
        tracing::warn!("The old webhook of {service_id}: {why}");
    }
    if is_git {
        register(app, service_id).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let p = |r: &str, b: Option<&str>| path_of(r, b).unwrap_or_else(|_| "?".into());
        assert_eq!(p("https://github.com/a/b.git", None), "a/b");
        assert_eq!(p("git@gitlab.com:g/s/r.git", None), "g/s/r");
        assert_eq!(p("https://host/git/a/b", Some("https://host/git/")), "a/b");
        assert_eq!(p("ssh://git@host:22/a/b.git/", None), "a/b");
        for bad in ["https://github.com/a", "https://github.com/a/../b/..", "a/b c", ""] {
            assert_eq!(p(bad, None), "?", "{bad}");
        }
        assert_eq!(hooks("gitlab", None, "a/b"), "https://gitlab.com/api/v4/projects/a%2Fb/hooks");
        assert_eq!(hooks("bitbucket-dc", Some("https://b.test"), "scm/p/r"), "https://b.test/rest/api/1.0/projects/p/repos/r/webhooks");
    }
}
