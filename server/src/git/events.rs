//! What a git server tells of pushes and pull requests, and what follows.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::Sha256;
use tokio::sync::OnceCell;

use super::pulls::Pull;
use crate::{
    Shared,
    common::crypto::{same, sha256_hex},
    dashboard::Service,
    deploy::queue::{self as deploys, New},
    services::previews::{self, Say},
};

fn header<'a>(h: &'a HeaderMap, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|n| h.get(*n)?.to_str().ok())
}

fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|t| !t.is_empty()).map(str::to_owned)
}

/* Who sent it */

pub fn signature(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any length of key is fine");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

/// Whether a delivery is real: GitHub, Gitea, Forgejo, Gogs and Bitbucket sign it, GitLab sends the secret, and others have
/// it in the address.
pub fn is_signed(h: &HeaderMap, raw: &[u8], secret: &str, query: Option<&str>) -> bool {
    let own = signature(secret, raw);
    let marked = format!("sha256={own}");
    let is = |name: &[&str], wanted: &str| header(h, name).is_some_and(|v| same(v, wanted));
    !secret.is_empty()
        && (is(&["x-hub-signature-256"], &marked)
            || is(&["x-gitea-signature", "x-gogs-signature"], &own)
            || is(&["x-gitlab-token"], secret)
            // GitHub sends an old kind under this name too: only Bitbucket is checked with it.
            || (h.contains_key("x-event-key") && is(&["x-hub-signature"], &marked))
            || query.is_some_and(|q| same(q, secret)))
}

pub type Delivered = (u16, Value);

/// Handles a delivery once. A copy within the hour gets the first one's answer: a proxy that sent it twice, "Redeliver", or
/// a request that someone recorded and sends again. It is known by its signed body, as the id in a header is not signed.
/// One that failed is forgotten.
pub async fn once(endpoint: &str, raw: &[u8], handle: impl Future<Output = Delivered>) -> Delivered {
    type Seen = Arc<OnceCell<Delivered>>;
    const MOST: usize = 5000;
    const HOUR: Duration = Duration::from_secs(3600);
    static ALL: LazyLock<Mutex<HashMap<String, (Instant, Seen)>>> = LazyLock::new(Mutex::default);
    let id = sha256_hex(&format!("{endpoint}\0{}", crate::common::crypto::sha256_hex_of(raw)));
    let (cell, first) = {
        let mut all = ALL.lock().expect("nothing panics while it is held");
        if all.len() >= MOST {
            all.retain(|_, (at, _)| at.elapsed() < HOUR);
            while all.len() >= MOST {
                let Some(oldest) = all.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone()) else { break };
                all.remove(&oldest);
            }
        }
        match all.get(&id).filter(|(at, _)| at.elapsed() < HOUR) {
            Some((_, cell)) => (cell.clone(), false),
            None => {
                let cell = Seen::default();
                all.insert(id.clone(), (Instant::now(), cell.clone()));
                (cell, true)
            }
        }
    };
    let (status, mut body) = cell.get_or_init(async || handle.await).await.clone();
    if status >= 500 {
        ALL.lock().expect("nothing panics while it is held").remove(&id);
    }
    if !first {
        body["duplicate"] = true.into();
    }
    (status, body)
}

/* Reading it */

/// A marker that says "do not deploy this", as CI services read them.
pub fn skip_marker(text: Option<&str>) -> Option<String> {
    static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[(?:skip ci|ci skip|no ci|skip cd|cd skip|skip deploy|deploy skip)\]").expect("the pattern is valid"));
    MARKER.find(text?).map(|m| m.as_str().to_owned())
}

#[derive(Debug, Default, PartialEq)]
pub struct Push {
    pub branch: Option<String>,
    pub sha: Option<String>,
    pub message: Option<String>,
    pub author: Option<String>,
    /// The files that it changed. None: the git server does not say.
    pub files: Option<Vec<String>>,
    pub skip: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Said {
    Ping,
    Push(Push),
    Nothing,
}

fn changed(body: &Value) -> Option<Vec<String>> {
    let commits = body["commits"].as_array().filter(|c| !c.is_empty())?;
    let lists: Vec<&Vec<Value>> = commits.iter().flat_map(|c| ["added", "modified", "removed"].map(|k| c[k].as_array())).flatten().collect();
    // GitHub lists 20 commits at most: then some files are missing, and it deploys.
    if lists.is_empty() || commits.len() >= 20 {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for f in lists.into_iter().flatten().filter_map(Value::as_str) {
        if !out.iter().any(|o| o == f) {
            out.push(f.to_owned());
        }
    }
    Some(out)
}

pub fn push(h: &HeaderMap, body: &Value) -> Said {
    let (github, gitlab, bitbucket) = (header(h, &["x-github-event", "x-gitea-event", "x-gogs-event"]), header(h, &["x-gitlab-event"]), header(h, &["x-event-key"]));
    let trimmed = |v: &Value| v.as_str().map(|t| t.trim().to_owned());
    if github == Some("ping") || bitbucket == Some("diagnostics:ping") {
        return Said::Ping;
    }
    if github.is_some_and(|e| e != "push") || gitlab.is_some_and(|e| e != "Push Hook") {
        return Said::Nothing;
    }
    if let Some(event) = bitbucket {
        return match event {
            "repo:refs_changed" => {
                // Data Center: one delivery for each branch. Older versions have no toCommit.
                let (change, commit) = (&body["changes"][0], &body["toCommit"]);
                Said::Push(Push {
                    branch: text(&change["ref"]["displayId"]).filter(|_| change["ref"]["type"] == "BRANCH"),
                    sha: text(&change["toHash"]),
                    message: trimmed(&commit["message"]),
                    author: text(&commit["author"]["name"]),
                    files: None,
                    skip: skip_marker(commit["message"].as_str()),
                })
            }
            "repo:push" => {
                let (new, target) = (&body["push"]["changes"][0]["new"], &body["push"]["changes"][0]["new"]["target"]);
                Said::Push(Push {
                    branch: text(&new["name"]),
                    sha: text(&target["hash"]),
                    message: trimmed(&target["message"]),
                    author: text(&target["author"]["raw"]),
                    files: None,
                    skip: skip_marker(target["message"].as_str()),
                })
            }
            _ => Said::Nothing,
        };
    }
    let branch = body["ref"].as_str().and_then(|r| r.strip_prefix("refs/heads/")).map(str::to_owned);
    if gitlab.is_some() {
        let last = body["commits"].as_array().and_then(|c| c.last()).cloned().unwrap_or_default();
        return Said::Push(Push {
            branch,
            sha: text(&body["checkout_sha"]).or_else(|| text(&last["id"])),
            message: trimmed(&last["message"]),
            author: text(&last["author"]["name"]).or_else(|| text(&body["user_name"])),
            files: changed(body),
            skip: skip_marker(last["message"].as_str()),
        });
    }
    let head = &body["head_commit"];
    Said::Push(Push {
        branch,
        sha: text(&head["id"]).or_else(|| text(&body["after"])),
        message: head["message"].as_str().and_then(|m| m.split('\n').next()).map(str::to_owned),
        author: text(&head["author"]["name"]),
        files: changed(body),
        // The whole message: the marker can be further down.
        skip: skip_marker(head["message"].as_str()),
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Turn {
    Deploy,
    Close,
    /// From someone else's copy of the repository.
    Fork,
}

fn turn(action: &str, close: &[&str], deploy: &[&str], is_fork: bool) -> Option<Turn> {
    match () {
        () if close.contains(&action) => Some(Turn::Close),
        () if is_fork => Some(Turn::Fork),
        () if deploy.contains(&action) => Some(Turn::Deploy),
        () => None,
    }
}

/// None: it tells of no pull request, or of nothing that matters.
pub fn pull_request(h: &HeaderMap, body: &Value) -> Option<(Turn, Pull)> {
    let number = |v: &Value| v.as_i64().and_then(|n| i32::try_from(n).ok());
    let differ = |a: &Value, b: &Value| text(a).zip(text(b)).is_some_and(|(a, b)| a != b);
    if header(h, &["x-github-event", "x-gitea-event"]) == Some("pull_request") {
        let p = &body["pull_request"];
        let pull = Pull {
            number: number(&p["number"]).or_else(|| number(&body["number"]))?,
            branch: text(&p["head"]["ref"])?,
            repository: text(&p["head"]["repo"]["clone_url"]).unwrap_or_default(),
            title: text(&p["title"]),
            sha: text(&p["head"]["sha"]),
            author: text(&p["user"]["login"]),
            full_name: text(&body["repository"]["full_name"]),
            ..Pull::default()
        };
        let is_fork = differ(&p["head"]["repo"]["full_name"], &p["base"]["repo"]["full_name"]);
        let action = body["action"].as_str().unwrap_or_default();
        return Some((turn(action, &["closed"], &["opened", "reopened", "synchronize", "synchronized", "ready_for_review"], is_fork)?, pull));
    }
    let event = header(h, &["x-event-key"]).unwrap_or_default();
    if event.starts_with("pullrequest:") {
        let p = &body["pullrequest"];
        let (from, to) = (&p["source"]["repository"]["full_name"], &p["destination"]["repository"]["full_name"]);
        let pull = Pull {
            number: number(&p["id"])?,
            branch: text(&p["source"]["branch"]["name"])?,
            repository: text(from).map(|n| format!("https://bitbucket.org/{n}.git")).unwrap_or_default(),
            title: text(&p["title"]),
            sha: text(&p["source"]["commit"]["hash"]),
            author: text(&p["author"]["nickname"]).or_else(|| text(&p["author"]["display_name"])),
            full_name: text(to),
            ..Pull::default()
        };
        return Some((turn(event, &["pullrequest:fulfilled", "pullrequest:rejected"], &["pullrequest:created", "pullrequest:updated"], differ(from, to))?, pull));
    }
    // Bitbucket Data Center has names of its own for everything.
    if event.starts_with("pr:") {
        let p = &body["pullRequest"];
        let of = |r: &Value| format!("{}/{}", r["repository"]["project"]["key"], r["repository"]["slug"]);
        let pull = Pull {
            number: number(&p["id"])?,
            branch: text(&p["fromRef"]["displayId"])?,
            title: text(&p["title"]),
            sha: text(&p["fromRef"]["latestCommit"]),
            author: text(&p["author"]["user"]["name"]),
            ..Pull::default()
        };
        return Some((turn(event, &["pr:merged", "pr:declined", "pr:deleted"], &["pr:opened", "pr:from_ref_updated"], of(&p["fromRef"]) != of(&p["toRef"]))?, pull));
    }
    if header(h, &["x-gitlab-event"]) == Some("Merge Request Hook") {
        let m = &body["object_attributes"];
        let pull = Pull {
            number: number(&m["iid"])?,
            branch: text(&m["source_branch"])?,
            repository: text(&m["source"]["git_http_url"]).unwrap_or_default(),
            title: text(&m["title"]),
            sha: text(&m["last_commit"]["id"]),
            ..Pull::default()
        };
        let is_fork = m["source_project_id"].as_i64().zip(m["target_project_id"].as_i64()).is_some_and(|(a, b)| a != b);
        return Some((turn(m["action"].as_str().unwrap_or_default(), &["close", "merge"], &["open", "reopen", "update"], is_fork)?, pull));
    }
    None
}

/* What follows */

fn skipped(why: impl Into<String>) -> Value {
    json!({ "skipped": why.into() })
}

pub async fn apply_pull_request(app: &Shared, s: &Service, turn: Turn, p: &Pull) -> anyhow::Result<Value> {
    // Also when previews were turned off: one that was made before would stay for good.
    if turn == Turn::Close && s.r#type == "app" && s.parent_service_id.is_none() {
        return Ok(json!({ "removed": previews::remove(app, s, p.number).await? }));
    }
    let on: bool = sqlx::query_scalar("select previews_enabled from service where id = $1").bind(&s.id).fetch_one(&app.db).await?;
    if !on || s.r#type != "app" || s.parent_service_id.is_some() {
        return Ok(skipped("Preview deployments are off"));
    }
    if turn == Turn::Fork {
        return Ok(skipped("Pull requests from forks are not deployed"));
    }
    if let Some(marker) = skip_marker(p.title.as_deref()) {
        return Ok(skipped(format!("The pull request title has {marker}")));
    }
    let made = match previews::deploy(app, s, p).await {
        // A limit that is reached skips the preview, with its reason.
        Err(e) if e.is::<crate::actions::Said>() => return Ok(skipped(e.to_string())),
        made => made?,
    };
    let Some(made) = made else { return Ok(json!({})) };
    // The name of its own, over one that was made up.
    let url: Option<String> =
        sqlx::query_scalar("select case when https then 'https://' else 'http://' end || hostname from domain where service_id = $1 order by generated, created_at limit 1")
            .bind(&made.id)
            .fetch_optional(&app.db)
            .await?;
    previews::comment_later(app, s, p.number, p.sha.clone(), p.full_name.clone(), Say::Ready { url, dns_problem: made.dns_problem });
    let mut out = Map::from_iter([("previewServiceId".to_owned(), json!(made.id))]);
    if let Some(id) = made.deployment_id {
        out.insert("deploymentId".into(), id.into());
    }
    Ok(out.into())
}

/// A pattern of paths: "**" goes through folders, "*" and "?" stay in one. A folder means all in it.
fn pattern(glob: &str) -> Option<Regex> {
    let g = glob.trim();
    let g = g.strip_prefix("./").or_else(|| g.strip_prefix('/')).unwrap_or(g);
    let g = if g.ends_with('/') { format!("{g}**") } else { g.to_owned() };
    let (mut out, mut rest) = (String::from("^"), g.as_str());
    while let Some(c) = rest.chars().next() {
        let (part, used) = match c {
            '*' if rest.starts_with("**/") => ("(?:.*/)?".to_owned(), 3),
            '*' if rest.starts_with("**") => (".*".to_owned(), 2),
            '*' => ("[^/]*".to_owned(), 1),
            '?' => ("[^/]".to_owned(), 1),
            c => (regex::escape(&c.to_string()), c.len_utf8()),
        };
        out += &part;
        rest = &rest[used..];
    }
    let is_folder = !g.contains(['*', '?']) && !g.rsplit('/').next().unwrap_or_default().contains('.');
    out += if is_folder { "(?:/.*)?$" } else { "$" };
    Regex::new(&out).ok()
}

/// Whether a push deploys by what it changed. Without patterns, or without a list, it does. "!" in front leaves out.
pub fn is_watched(files: Option<&[String]>, patterns: &[&str]) -> bool {
    let all: Vec<&str> = patterns.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect();
    let Some(files) = files.filter(|_| !all.is_empty()) else { return true };
    let (out, within): (Vec<&str>, Vec<&str>) = all.into_iter().partition(|p| p.starts_with('!'));
    let out: Vec<Regex> = out.iter().filter_map(|p| pattern(&p[1..])).collect();
    let (none, within) = (within.is_empty(), within.into_iter().filter_map(pattern).collect::<Vec<_>>());
    files.iter().map(|f| f.trim_start_matches('/')).any(|f| !out.iter().any(|r| r.is_match(f)) && (none || within.iter().any(|r| r.is_match(f))))
}

pub async fn apply_push(app: &Shared, s: &Service, p: Push) -> anyhow::Result<Value> {
    if !s.auto_deploy {
        return Ok(skipped("Auto deploy is off"));
    }
    let source = s.source();
    if source["type"] != "git" {
        return Ok(skipped("Service does not deploy from git"));
    }
    let Some(branch) = p.branch.clone() else { return Ok(skipped("Not a branch push (a tag or a deleted branch)")) };
    if p.sha.as_ref().is_none_or(|s| s.bytes().all(|b| b == b'0')) {
        return Ok(skipped(format!("Branch {branch} was deleted")));
    }
    let wanted = source["branch"].as_str().unwrap_or_default();
    if branch != wanted {
        return Ok(skipped(format!("Push to {branch}, service tracks {wanted}")));
    }
    // A change of its serve.json always deploys: that file may be what changes the paths.
    let build = s.build.clone().unwrap_or_default();
    let root = build["rootDir"].as_str().unwrap_or("/").trim_matches('/');
    let own = s.config_file.as_ref().and_then(|c| c["path"].as_str()).unwrap_or("serve.json");
    let beside = format!("{root}/serve.json");
    let configs = [own, "serve.json", beside.trim_start_matches('/')];
    let is_config = p.files.iter().flatten().any(|f| configs.contains(&f.trim_start_matches('/')));
    let patterns: Vec<&str> = build["watchPaths"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !is_config && !is_watched(p.files.as_deref(), &patterns) {
        return Ok(skipped("No changed file matches the watch paths"));
    }
    let new = New { commit_sha: p.sha, commit_message: p.message, branch: Some(branch), ..New::default() };
    if let Some(marker) = p.skip {
        // It is in the list, so that nobody wonders. The commit gets no mark: git servers have none for "skipped".
        let why = format!("The commit message has {marker}");
        let id = deploys::record_skipped(&app.db, &s.id, "webhook", &why, &new, false).await?;
        return Ok(json!({ "skipped": why, "deploymentId": id }));
    }
    let id = deploys::queue(app, &s.id, "webhook", new).await?;
    if let Some(author) = p.author {
        // Only for the list: the deploy is on its way.
        let _ = sqlx::query("update deployment set commit_author = $2 where id = $1").bind(&id).bind(author).execute(&app.db).await;
    }
    Ok(json!({ "deploymentId": id }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(all: &[(&'static str, &str)]) -> HeaderMap {
        all.iter().map(|(k, v)| (axum::http::HeaderName::from_static(k), v.parse().unwrap())).collect()
    }

    #[test]
    fn signatures() {
        let own = signature("s", b"body");
        let marked = format!("sha256={own}");
        for (name, value) in [("x-hub-signature-256", marked.as_str()), ("x-gitea-signature", &own), ("x-gogs-signature", &own), ("x-gitlab-token", "s")] {
            assert!(is_signed(&headers(&[(name, value)]), b"body", "s", None), "{name}");
            assert!(!is_signed(&headers(&[(name, value)]), b"other", "t", None), "{name}");
        }
        assert!(is_signed(&headers(&[("x-event-key", "repo:push"), ("x-hub-signature", &marked)]), b"body", "s", None));
        assert!(!is_signed(&headers(&[("x-hub-signature", &marked)]), b"body", "s", None) && is_signed(&headers(&[]), b"", "s", Some("s")));
        assert!(!is_signed(&headers(&[("x-gitlab-token", "")]), b"", "", Some("")));
    }

    #[test]
    fn pushes() {
        let github = headers(&[("x-github-event", "push")]);
        let body = json!({ "ref": "refs/heads/main", "after": "b", "head_commit": { "id": "abc", "message": "Fix\n\n[Skip CI]", "author": { "name": "A" } }, "commits": [{ "added": ["a"], "modified": ["b", "a"] }] });
        let wanted = Push {
            branch: Some("main".into()),
            sha: Some("abc".into()),
            message: Some("Fix".into()),
            author: Some("A".into()),
            files: Some(vec!["a".into(), "b".into()]),
            skip: Some("[Skip CI]".into()),
        };
        assert_eq!(push(&github, &body), Said::Push(wanted));
        assert_eq!((push(&headers(&[("x-github-event", "ping")]), &body), push(&headers(&[("x-gitlab-event", "Tag Push Hook")]), &body)), (Said::Ping, Said::Nothing));
        let lab = json!({ "ref": "refs/heads/x", "checkout_sha": "c", "user_name": "U", "commits": [{ "id": "1", "message": "one" }, { "id": "2", "message": "two\n" }] });
        let Said::Push(p) = push(&headers(&[("x-gitlab-event", "Push Hook")]), &lab) else { panic!() };
        assert_eq!((p.sha.as_deref(), p.message.as_deref(), p.author.as_deref(), p.files), (Some("c"), Some("two"), Some("U"), None));
        let cloud = json!({ "push": { "changes": [{ "new": { "name": "main", "target": { "hash": "h", "message": "m\n", "author": { "raw": "R" } } } }] } });
        let Said::Push(p) = push(&headers(&[("x-event-key", "repo:push")]), &cloud) else { panic!() };
        assert_eq!((p.branch.as_deref(), p.sha.as_deref(), p.message.as_deref()), (Some("main"), Some("h"), Some("m")));
        let center = json!({ "changes": [{ "ref": { "displayId": "v1", "type": "TAG" }, "toHash": "h" }] });
        let Said::Push(p) = push(&headers(&[("x-event-key", "repo:refs_changed")]), &center) else { panic!() };
        assert_eq!((p.branch, p.sha.as_deref()), (None, Some("h")));
    }

    #[test]
    fn pull_requests() {
        let github = headers(&[("x-github-event", "pull_request")]);
        let body = |action: &str, from: &str| json!({ "action": action, "pull_request": { "number": 3, "title": "T", "head": { "ref": "f", "sha": "s", "repo": { "clone_url": "https://x/a.git", "full_name": from } }, "base": { "repo": { "full_name": "o/r" } } }, "repository": { "full_name": "o/r" } });
        let (turn, p) = pull_request(&github, &body("synchronize", "o/r")).unwrap();
        assert_eq!((turn, p.number, p.branch.as_str(), p.repository.as_str(), p.full_name.as_deref()), (Turn::Deploy, 3, "f", "https://x/a.git", Some("o/r")));
        assert_eq!(pull_request(&github, &body("opened", "evil/r")).unwrap().0, Turn::Fork);
        assert_eq!(pull_request(&github, &body("closed", "evil/r")).unwrap().0, Turn::Close);
        assert!(pull_request(&github, &body("labeled", "o/r")).is_none());
        let lab = |action: &str, from: i64| json!({ "object_attributes": { "iid": 4, "action": action, "source_branch": "b", "title": "t", "source_project_id": from, "target_project_id": 1 } });
        let h = headers(&[("x-gitlab-event", "Merge Request Hook")]);
        assert_eq!(
            (pull_request(&h, &lab("open", 1)).unwrap().0, pull_request(&h, &lab("merge", 2)).unwrap().0, pull_request(&h, &lab("update", 2)).unwrap().0),
            (Turn::Deploy, Turn::Close, Turn::Fork)
        );
    }

    #[test]
    fn watched_paths() {
        let files = |f: &str| vec![f.to_owned()];
        for (glob, yes, no) in [
            ("src", "src/a/b.ts", "lib/src/a"),
            ("src/", "src/a", "srcs/a"),
            ("apps/*/a.ts", "apps/x/a.ts", "apps/x/y/a.ts"),
            ("**/*.md", "a/b.md", "a/b.ts"),
            ("./a?.js", "ab.js", "abc.js"),
            ("package.json", "package.json", "package.json/x"),
            ("**", "x/y", ""),
        ] {
            assert!(is_watched(Some(&files(yes)), &[glob]), "{glob} {yes}");
            assert!(no.is_empty() || !is_watched(Some(&files(no)), &[glob]), "{glob} {no}");
        }
        assert!(!is_watched(Some(&files("docs/a.md")), &["!docs"]) && is_watched(Some(&files("src/a")), &["!docs"]) && is_watched(None, &["x"]) && is_watched(Some(&[]), &[" "]));
    }

    #[tokio::test]
    async fn copies_are_known() {
        let run = |n: u16| async move { (n, json!({ "n": n })) };
        assert_eq!(once("a", b"1", run(200)).await, (200, json!({ "n": 200 })));
        assert_eq!(once("a", b"1", run(201)).await, (200, json!({ "n": 200, "duplicate": true })));
        assert_eq!(once("b", b"1", run(500)).await.0, 500);
        assert_eq!(once("b", b"1", run(202)).await, (202, json!({ "n": 202 })));
    }
}
