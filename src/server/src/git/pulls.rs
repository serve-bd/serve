//! Pull requests: the open ones of a repository, and the comment that says where a preview is.

use anyhow::{anyhow, bail};
use chrono::DateTime;
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    Login, Target, ask, github,
    providers::{api, data_center_path, token_header},
    status::provider_of,
    token,
    webhooks::path_of,
    with_token,
};
use crate::{App, common::net::component, dashboard::Service};

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pull {
    pub number: i32,
    pub branch: String,
    /// Where its branch is; empty for the app's own repository.
    pub repository: String,
    pub title: Option<String>,
    pub sha: Option<String>,
    pub author: Option<String>,
    /// owner/name of the repository it is for.
    pub full_name: Option<String>,
    /// Apps from an image: the one the preview runs.
    pub image: Option<String>,
    /// From someone else's copy of the repository. Listed, never deployed.
    pub fork: bool,
    pub url: Option<String>,
    pub updated_at: Option<String>,
}

async fn get(app: &App, target: Target<'_>, url: &str, header: Option<(&str, String)>) -> anyhow::Result<Value> {
    let mut lines = vec![("accept", "application/json")];
    if let Some((name, value)) = &header {
        lines.push((name, value));
    }
    let answer = ask(app, target, Method::GET, url, &lines, None).await?;
    match answer.status {
        401 => Err(super::Rejected("The git connection cannot read this repository's pull requests. Check its access.".into()).into()),
        403 => bail!("The git connection cannot read this repository's pull requests. Check its access."),
        404 => bail!("The repository was not found. Check its address and the git connection's access."),
        _ if answer.is_ok() => answer.json(),
        code => bail!("The git provider answered HTTP {code}."),
    }
}

/// The open pull requests of an app's repository, the newest first.
pub async fn open(app: &App, s: &Service) -> anyhow::Result<Vec<Pull>> {
    let source = s.source();
    if source["type"] != "git" {
        return Ok(Vec::new());
    }
    let repository = source["repository"].as_str().unwrap_or_default();
    let login = match source["credentialId"].as_str().filter(|c| !c.is_empty()) {
        Some(id) => Login::find(app, id).await?,
        None => None,
    };
    let base = login.as_ref().and_then(Login::own_server);
    let kind = match &login {
        Some(l) if l.provider == "ssh" => bail!("A deploy key cannot list pull requests. Connect the repository with a token or an app."),
        Some(l) => provider_of(&l.provider).unwrap_or_default(),
        // A public repository of these can be read without a login.
        None => match reqwest::Url::parse(repository).ok().and_then(|u| u.host_str().map(str::to_lowercase)).as_deref() {
            Some("github.com") => "github",
            Some("gitlab.com") => "gitlab",
            _ => bail!("Connect this repository with a git connection to list its pull requests."),
        },
    };
    let path = path_of(repository, base)?;
    let at = api(kind, base);
    let url = match kind {
        "github" => format!("{at}/repos/{path}/pulls?state=open&per_page=100"),
        "gitea" => format!("{at}/repos/{path}/pulls?state=open&limit=50"),
        "gitlab" => format!("{at}/projects/{}/merge_requests?state=opened&per_page=100&order_by=updated_at", component(&path)),
        "bitbucket-dc" => format!("{at}/{}/pull-requests?state=OPEN&order=NEWEST&limit=100", data_center_path(&path)),
        _ => format!("{at}/repositories/{path}/pullrequests?state=OPEN&pagelen=50"),
    };
    let answer = match &login {
        None => get(app, Target { own_server: false, organization_id: &s.organization_id }, &url, None).await?,
        Some(l) if l.provider == "github-app" => get(app, Target::of(l), &url, Some(("authorization", format!("Bearer {}", github::token(app, l).await?)))).await?,
        Some(l) => with_token(app, l, |t| Box::pin(get(app, Target::of(l), &url, Some(token_header(&l.provider, &t, l.is_oauth()))))).await?,
    };
    let list = answer.as_array().or_else(|| answer["values"].as_array()).cloned().unwrap_or_default();
    Ok(list.iter().map(|p| read(kind, p, &path, repository)).collect())
}

fn read(kind: &str, p: &Value, path: &str, repository: &str) -> Pull {
    let text = |v: &Value| v.as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    let number = |v: &Value| v.as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or_default();
    let title = text(&p["title"]);
    match kind {
        "github" | "gitea" => {
            let (from, to) = (&p["head"]["repo"], &p["base"]["repo"]["full_name"]);
            Pull {
                number: number(&p["number"]),
                branch: text(&p["head"]["ref"]).unwrap_or_default(),
                repository: text(&from["clone_url"]).unwrap_or_default(),
                sha: text(&p["head"]["sha"]),
                author: text(&p["user"]["login"]),
                full_name: Some(text(to).unwrap_or_else(|| path.to_owned())),
                // One whose repository was deleted is from elsewhere too.
                fork: text(&from["full_name"]).is_none() || from["full_name"] != *to,
                url: text(&p["html_url"]),
                updated_at: text(&p["updated_at"]),
                title,
                ..Pull::default()
            }
        }
        "gitlab" => Pull {
            number: number(&p["iid"]),
            branch: text(&p["source_branch"]).unwrap_or_default(),
            repository: repository.into(),
            sha: text(&p["sha"]),
            author: text(&p["author"]["username"]),
            fork: p["source_project_id"] != p["target_project_id"],
            url: text(&p["web_url"]),
            updated_at: text(&p["updated_at"]),
            title,
            ..Pull::default()
        },
        "bitbucket-dc" => {
            let place = |r: &Value| (r["repository"]["project"]["key"].clone(), r["repository"]["slug"].clone());
            Pull {
                number: number(&p["id"]),
                branch: text(&p["fromRef"]["displayId"]).unwrap_or_default(),
                repository: repository.into(),
                sha: text(&p["fromRef"]["latestCommit"]),
                author: text(&p["author"]["user"]["name"]),
                fork: place(&p["fromRef"]) != place(&p["toRef"]),
                url: text(&p["links"]["self"][0]["href"]),
                updated_at: p["updatedDate"].as_i64().and_then(DateTime::from_timestamp_millis).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
                title,
                ..Pull::default()
            }
        }
        _ => {
            let (from, to) = (text(&p["source"]["repository"]["full_name"]), text(&p["destination"]["repository"]["full_name"]));
            Pull {
                number: number(&p["id"]),
                branch: text(&p["source"]["branch"]["name"]).unwrap_or_default(),
                repository: from.as_ref().map_or_else(|| repository.to_owned(), |f| format!("https://bitbucket.org/{f}.git")),
                author: text(&p["author"]["nickname"]).or_else(|| text(&p["author"]["display_name"])),
                fork: from.is_some() && to.is_some() && from != to,
                full_name: Some(to.unwrap_or_else(|| path.to_owned())),
                url: text(&p["links"]["html"]["href"]),
                updated_at: text(&p["updated_on"]),
                title,
                ..Pull::default()
            }
        }
    }
}

/* The comment */

/// The hidden mark of a preview's comment. Only this instance can make it: anyone may comment on a pull request,
/// and a mark that is always the same, copied into theirs, would have Serve change it.
fn mark(app: &App, repository: &str, number: i32, bitbucket: bool) -> String {
    let tag = &app.cipher.keyed(&format!("preview-comment:{repository}#{number}"))[..24];
    if bitbucket { format!("[//]: # (serve-preview {tag})") } else { format!("<!-- serve-preview {tag} -->") }
}

/// A comment that is there: its id, text and version.
fn comments(kind: &str, answer: &Value) -> Vec<(i64, String, i64)> {
    let list = answer.as_array().or_else(|| answer["values"].as_array()).cloned().unwrap_or_default();
    let one = |c: &Value, text: &Value| (c["id"].as_i64().unwrap_or_default(), text.as_str().unwrap_or_default().to_owned(), c["version"].as_i64().unwrap_or_default());
    match kind {
        "gitlab" => list.iter().filter(|c| c["system"] != true).map(|c| one(c, &c["body"])).collect(),
        "bitbucket" => list.iter().filter(|c| c["deleted"] != true).map(|c| one(c, &c["content"]["raw"])).collect(),
        "bitbucket-dc" => list.iter().filter(|a| a["action"] == "COMMENTED").map(|a| &a["comment"]).filter(|c| c.is_object()).map(|c| one(c, &c["text"])).collect(),
        _ => list.iter().map(|c| one(c, &c["body"])).collect(),
    }
}

/// Writes a preview's comment: the one Serve made before is changed; `create`: it is made when there is none.
pub async fn comment(app: &App, login: &Login, repository: &str, number: i32, body: &str, create: bool) -> anyhow::Result<()> {
    let Some(kind) = provider_of(&login.provider) else { return Ok(()) };
    let base = login.own_server();
    let repo = path_of(repository, base)?;
    let at = api(kind, base);
    let mark = mark(app, &format!("{kind}:{}:{repo}", login.base_url.as_deref().unwrap_or_default()), number, kind.starts_with("bitbucket"));
    let text = format!("{mark}\n{body}");
    // Where they are listed, made and changed, and what is sent.
    let (list, make, one, method, payload) = match kind {
        "gitlab" => {
            let notes = format!("{at}/projects/{}/merge_requests/{number}/notes", component(&repo));
            (format!("{notes}?per_page=100&order_by=created_at&sort=asc"), notes.clone(), notes, Method::PUT, json!({ "body": text }))
        }
        "bitbucket" => {
            let all = format!("{at}/repositories/{repo}/pullrequests/{number}/comments");
            (format!("{all}?pagelen=100"), all.clone(), all, Method::PUT, json!({ "content": { "raw": text } }))
        }
        "bitbucket-dc" => {
            let pull = format!("{at}/{}/pull-requests/{number}", data_center_path(&repo));
            (format!("{pull}/activities?limit=500"), format!("{pull}/comments"), format!("{pull}/comments"), Method::PUT, json!({ "text": text }))
        }
        _ => {
            let all = format!("{at}/repos/{repo}/issues/{number}/comments");
            let list = if kind == "github" { format!("{all}?per_page=100") } else { all.clone() };
            (list, all, format!("{at}/repos/{repo}/issues/comments"), Method::PATCH, json!({ "body": text }))
        }
    };
    let (secret, header) = if login.provider == "github-app" {
        let t = github::token(app, login).await?;
        (t.clone(), ("authorization", format!("Bearer {t}")))
    } else {
        let t = token(app, login, false).await?;
        (t.clone(), token_header(&login.provider, &t, login.is_oauth()))
    };
    let accept = if kind == "github" { "application/vnd.github+json" } else { "application/json" };
    let call = async |method: Method, url: String, body: Option<&Value>| {
        let lines = [("accept", accept), ("content-type", "application/json"), (header.0, header.1.as_str())];
        let answer = ask(app, Target::of(login), method, &url, &lines, body.map(Value::to_string)).await.map_err(|e| anyhow!(format!("{e:#}").replace(&secret, "***")))?;
        if answer.is_ok() { Ok(answer) } else { bail!("The git provider answered HTTP {} about the comment", answer.status) }
    };
    let there = comments(kind, &call(Method::GET, list, None).await?.json()?);
    match there.iter().find(|(_, text, _)| text.contains(&mark)) {
        Some((id, _, version)) => {
            let mut payload = payload;
            if kind == "bitbucket-dc" {
                payload["version"] = json!(version);
            }
            call(method, format!("{one}/{id}"), Some(&payload)).await.map(drop)
        }
        None if create => call(Method::POST, make, Some(&payload)).await.map(drop),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_providers_say() {
        let gh = json!({ "number": 7, "title": "T", "head": { "ref": "b", "sha": "s", "repo": null }, "base": { "ref": "main", "repo": { "full_name": "o/r" } } });
        let p = read("github", &gh, "o/r", "x");
        assert!(p.fork && p.number == 7 && p.full_name.as_deref() == Some("o/r") && p.repository.is_empty());
        let same = json!({ "number": 7, "head": { "ref": "b", "sha": "s", "repo": { "full_name": "o/r", "clone_url": "u" } }, "base": { "repo": { "full_name": "o/r" } } });
        assert!(!read("gitea", &same, "o/r", "x").fork);
        let dc = json!({ "id": 3, "updatedDate": 1_700_000_000_000i64, "fromRef": { "displayId": "f", "repository": { "slug": "a", "project": { "key": "K" } } }, "toRef": { "repository": { "slug": "b", "project": { "key": "K" } } } });
        let p = read("bitbucket-dc", &dc, "K/b", "x");
        assert!(p.fork && p.updated_at.as_deref() == Some("2023-11-14T22:13:20.000Z"));
        let activity = json!({ "values": [{ "action": "OPENED" }, { "action": "COMMENTED", "comment": { "id": 4, "text": "x", "version": 2 } }] });
        assert_eq!(comments("bitbucket-dc", &activity), [(4, "x".to_owned(), 2)]);
    }
}
