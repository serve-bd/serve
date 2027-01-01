//! Container registries. Saved logins, and the images and tags the picker shows.
//! GitHub and Docker Hub have lists of their own; others are asked through the Registry API, where many
//! keep the list of images to themselves.

use std::{collections::HashMap, sync::LazyLock, time::Duration};

use anyhow::{anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use bollard::auth::DockerCredentials;
use regex::Regex;
use reqwest::{
    Method, StatusCode, Url,
    header::{HeaderMap, HeaderValue, LINK, WWW_AUTHENTICATE},
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use crate::{
    App,
    api::org::by_name,
    common::net::{self, component},
    instance,
};

#[derive(Debug, Clone, FromRow)]
pub struct Registry {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub host: String,
    pub username: String,
    pub password: String,
    pub namespace: Option<String>,
}

impl Registry {
    pub async fn find(db: &PgPool, organization_id: &str, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as("select id, kind, name, host, username, password, namespace from container_registry where id = $1 and organization_id = $2")
            .bind(id)
            .bind(organization_id)
            .fetch_optional(db)
            .await
    }

    pub fn login(&self, app: &App) -> anyhow::Result<Login> {
        let password = app.cipher.decrypt(&self.password).ok_or_else(|| anyhow!("The registry's password was saved with another encryption key. Enter it again."))?;
        Ok(Login { username: self.username.clone(), password })
    }

    /// What Docker gets with each push or pull; nothing is kept on the servers.
    pub fn credentials(&self, app: &App) -> anyhow::Result<DockerCredentials> {
        let login = self.login(app)?;
        Ok(DockerCredentials { username: Some(login.username), password: Some(login.password), serveraddress: Some(login_address(&self.host)), ..DockerCredentials::default() })
    }
}

#[derive(Clone)]
pub struct Login {
    pub username: String,
    pub password: String,
}

impl Login {
    fn basic(&self) -> String {
        format!("Basic {}", STANDARD.encode(format!("{}:{}", self.username, self.password)))
    }
}

/// Whether two names mean the same registry: Docker Hub has three.
pub fn is_same_host(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || (is_hub(a) && is_hub(b))
}

fn is_hub(host: &str) -> bool {
    matches!(host.to_lowercase().as_str(), "docker.io" | "index.docker.io" | "registry-1.docker.io")
}

/// The address Docker looks a login up by. Docker Hub has one from long ago.
pub fn login_address(host: &str) -> String {
    if matches!(host, "docker.io" | "index.docker.io" | "registry-1.docker.io") { "https://index.docker.io/v1/".into() } else { host.into() }
}

/// "name[:port]", without scheme or path.
pub fn host(input: &str) -> Option<String> {
    static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]([a-z0-9.-]*[a-z0-9])?(:\d{1,5})?$").expect("the pattern is valid"));
    let host = input.trim().to_lowercase();
    let host = host.split_once("://").map_or(host.as_str(), |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or_default();
    HOST.is_match(host).then(|| host.to_owned())
}

/// A repository's path, in lower case.
pub fn repository(input: &str) -> Option<String> {
    static PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*$").expect("the pattern is valid"));
    let path = input.trim().trim_matches('/').to_lowercase();
    PATH.is_match(&path).then_some(path)
}

/// An image's registry and its path there: "nginx" is docker.io and library/nginx.
pub fn split(image: &str) -> (String, String) {
    let image = image.trim();
    let image = image.strip_prefix("https://").or_else(|| image.strip_prefix("http://")).unwrap_or(image);
    let image = image.split('@').next().unwrap_or_default();
    let image = image.rsplit_once(':').filter(|(_, tag)| !tag.contains('/')).map_or(image, |(name, _)| name);
    match image.split_once('/') {
        Some((first, rest)) if first.contains(['.', ':']) || first == "localhost" => {
            let host = first.to_lowercase();
            if !is_hub(&host) {
                (host, rest.into())
            } else if rest.contains('/') {
                ("docker.io".into(), rest.into())
            } else {
                ("docker.io".into(), format!("library/{rest}"))
            }
        }
        Some(_) => ("docker.io".into(), image.into()),
        None => ("docker.io".into(), format!("library/{image}")),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Image {
    pub name: String,
    pub r#ref: String,
    pub updated_at: Option<String>,
    pub private: Option<bool>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Tag {
    pub name: String,
    pub updated_at: Option<String>,
}

const MOST: usize = 4_000_000;
const PAGES: usize = 5;

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> anyhow::Result<Value> {
        Ok(serde_json::from_slice(&self.body)?)
    }

    fn ok(self, what: &str) -> anyhow::Result<Value> {
        match self.status.as_u16() {
            200..=299 => self.json(),
            code @ (401 | 403) => Err(anyhow!("{what}: the registry refused the login (HTTP {code}). Check the token's permissions.")),
            code => Err(anyhow!("{what}: HTTP {code}.")),
        }
    }
}

/// `private`: also an address on our own network; else only one on the internet, without redirects.
async fn ask(method: Method, url: &str, list: &[(&'static str, String)], body: Option<String>, private: bool) -> anyhow::Result<Answer> {
    const WAIT: Duration = Duration::from_secs(10);
    let mut headers = HeaderMap::new();
    headers.insert("accept", HeaderValue::from_static("application/json"));
    headers.insert("user-agent", HeaderValue::from_static("serve"));
    for (name, value) in list {
        let mut value = HeaderValue::from_str(value).map_err(|_| anyhow!("The login has characters HTTP does not allow."))?;
        value.set_sensitive(*name == "authorization");
        headers.insert(*name, value);
    }
    if !private {
        return net::ask(method, url, headers, body, WAIT, MOST).await.map(|(status, headers, body)| Answer { status, headers, body });
    }
    let ask = instance::http().request(method, url).headers(headers).timeout(WAIT);
    let res = if let Some(body) = body { ask.body(body) } else { ask }.send().await.map_err(|e| anyhow!(net::reason(&e)))?;
    Ok(Answer { status: res.status(), headers: res.headers().clone(), body: net::read(res, MOST).await? })
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

/* GitHub */

async fn github(path: &str, token: &str) -> anyhow::Result<Answer> {
    let headers = [("accept", "application/vnd.github+json".to_owned()), ("authorization", format!("Bearer {token}")), ("x-github-api-version", "2022-11-28".into())];
    ask(Method::GET, &format!("https://api.github.com{path}"), &headers, None, true).await
}

/// All pages of a list. None when this owner is not there.
async fn github_list(path: &str, token: &str) -> anyhow::Result<Option<Vec<Value>>> {
    let mut all = Vec::new();
    for page in 1..=PAGES {
        let sign = if path.contains('?') { '&' } else { '?' };
        let answer = github(&format!("{path}{sign}per_page=100&page={page}"), token).await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok((page > 1).then_some(all));
        }
        let items = answer.ok("GitHub")?.as_array().cloned().unwrap_or_default();
        let full = items.len() == 100;
        all.extend(items);
        if !full {
            break;
        }
    }
    Ok(Some(all))
}

/// Where an owner's packages are: the token's own account, else an organization, else another user.
async fn github_places(owner: &str, login: &Login) -> Vec<String> {
    // The registry takes any name with a token, so the saved one does not say whose token it is.
    let account = github("/user", &login.password).await.ok().filter(|a| a.status.is_success()).and_then(|a| text(&a.json().ok()?["login"]));
    if owner.eq_ignore_ascii_case(account.as_deref().unwrap_or(&login.username)) {
        vec!["/user".into()]
    } else {
        vec![format!("/orgs/{}", component(owner)), format!("/users/{}", component(owner))]
    }
}

async fn github_images(row: &Registry, login: &Login) -> anyhow::Result<Vec<Image>> {
    let mut out: HashMap<String, Image> = HashMap::new();
    let mut owners = vec![row.username.to_lowercase()];
    owners.extend(row.namespace.as_ref().map(|n| n.to_lowercase()).filter(|n| !n.is_empty() && *n != owners[0]));
    for owner in owners {
        for place in github_places(&owner, login).await {
            let Some(list) = github_list(&format!("{place}/packages?package_type=container"), &login.password).await? else { continue };
            for p in list {
                let name = format!("{}/{}", p["owner"]["login"].as_str().unwrap_or(&owner).to_lowercase(), p["name"].as_str().unwrap_or_default());
                let image =
                    Image { r#ref: format!("ghcr.io/{name}"), updated_at: text(&p["updated_at"]), private: p["visibility"].as_str().map(|v| v != "public"), name: name.clone() };
                out.insert(name, image);
            }
            break;
        }
    }
    Ok(out.into_values().collect())
}

async fn github_tags(repository: &str, login: &Login) -> anyhow::Result<Option<Vec<Tag>>> {
    let Some((owner, name)) = repository.split_once('/') else { return Ok(None) };
    for place in github_places(owner, login).await {
        let Some(versions) = github_list(&format!("{place}/packages/container/{}/versions", component(name)), &login.password).await? else { continue };
        let tags = versions.iter().flat_map(|v| {
            let at = text(&v["updated_at"]).or_else(|| text(&v["created_at"]));
            let names = v["metadata"]["container"]["tags"].as_array().cloned().unwrap_or_default();
            names.into_iter().filter_map(move |t| Some(Tag { name: text(&t)?, updated_at: at.clone() }))
        });
        return Ok(Some(tags.collect()));
    }
    Ok(None)
}

/* Docker Hub */

async fn hub_pages(path: &str, login: Option<&Login>) -> anyhow::Result<Vec<Value>> {
    const HUB: &str = "https://hub.docker.com";
    let mut headers = Vec::new();
    if let Some(l) = login {
        let body = json!({ "username": l.username, "password": l.password }).to_string();
        let answer = ask(Method::POST, &format!("{HUB}/v2/users/login"), &[("content-type", "application/json".into())], Some(body), true).await?.ok("Docker Hub")?;
        headers.extend(answer["token"].as_str().map(|t| ("authorization", format!("Bearer {t}"))));
    }
    let mut all = Vec::new();
    let mut next = Some(format!("{HUB}{path}"));
    for _ in 0..PAGES {
        let Some(url) = next else { break };
        let body = ask(Method::GET, &url, &headers, None, true).await?.ok("Docker Hub")?;
        all.extend(body["results"].as_array().cloned().unwrap_or_default());
        next = text(&body["next"]).filter(|n| n.starts_with("https://hub.docker.com/"));
    }
    Ok(all)
}

async fn hub_images(row: &Registry, login: &Login) -> anyhow::Result<Vec<Image>> {
    let owner = row.namespace.as_deref().filter(|n| !n.is_empty()).unwrap_or(&row.username).to_lowercase();
    let list = hub_pages(&format!("/v2/namespaces/{}/repositories?page_size=100&ordering=last_updated", component(&owner)), Some(login)).await?;
    let image = |r: &Value| {
        let name = format!("{}/{}", r["namespace"].as_str().unwrap_or(&owner), r["name"].as_str().unwrap_or_default());
        Image { r#ref: name.clone(), name, updated_at: text(&r["last_updated"]), private: r["is_private"].as_bool() }
    };
    Ok(list.iter().map(image).collect())
}

async fn hub_tags(repository: &str, login: Option<&Login>) -> anyhow::Result<Vec<Tag>> {
    let (owner, name) = repository.split_once('/').unwrap_or(("library", repository));
    let list = hub_pages(&format!("/v2/namespaces/{}/repositories/{}/tags?page_size=100&ordering=last_updated", component(owner), component(name)), login).await?;
    Ok(list.iter().filter_map(|t| Some(Tag { name: text(&t["name"])?, updated_at: text(&t["tag_last_pushed"]).or_else(|| text(&t["last_updated"])) })).collect())
}

/* The Registry API */

/// A request and, after a 401, the same with what it asks for: a token from the address it names, or the login itself.
async fn registry(host: &str, path: &str, login: Option<&Login>, scope: &str, private: bool) -> anyhow::Result<Answer> {
    static PARTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(\w+)="([^"]*)""#).expect("the pattern is valid"));
    let name = host.split(':').next().unwrap_or(host);
    if !private && net::host_is_private(name).await {
        bail!("That registry is on a private network.");
    }
    let url = format!("https://{}{path}", if host == "docker.io" { "registry-1.docker.io" } else { host });
    let with = |value: Option<String>| {
        let url = &url;
        async move { ask(Method::GET, url, &value.map(|v| ("authorization", v)).into_iter().collect::<Vec<_>>(), None, private).await }
    };
    let first = with(None).await?;
    if first.status != StatusCode::UNAUTHORIZED {
        return Ok(first);
    }
    let challenge = first.headers.get(WWW_AUTHENTICATE).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    if challenge.to_lowercase().starts_with("basic") {
        return if let Some(login) = login { with(Some(login.basic())).await } else { Ok(first) };
    }
    let parts: HashMap<&str, &str> = PARTS.captures_iter(&challenge).filter_map(|c| Some((c.get(1)?.as_str(), c.get(2)?.as_str()))).collect();
    let Some(realm) = parts.get("realm").filter(|r| !r.is_empty()) else { return Ok(first) };
    let mut realm = Url::parse(realm)?;
    if realm.scheme() != "https" || (!private && net::host_is_private(realm.host_str().unwrap_or_default()).await) {
        bail!("The registry sent its login to an address Serve does not use.");
    }
    realm.query_pairs_mut().append_pair("service", parts.get("service").copied().unwrap_or_default()).append_pair("scope", parts.get("scope").copied().unwrap_or(scope));
    let answer = ask(Method::GET, realm.as_str(), &login.map(|l| ("authorization", l.basic())).into_iter().collect::<Vec<_>>(), None, private).await?;
    if !answer.status.is_success() {
        return Ok(answer);
    }
    let body = answer.json()?;
    match text(&body["token"]).or_else(|| text(&body["access_token"])) {
        Some(token) => with(Some(format!("Bearer {token}"))).await,
        None => Ok(first),
    }
}

/// The next page of a list, from its Link header.
fn next_page(headers: &HeaderMap) -> Option<String> {
    let link = headers.get(LINK)?.to_str().ok()?;
    let (address, rest) = link.strip_prefix('<')?.split_once('>')?;
    if !rest.contains("rel=\"next\"") {
        return None;
    }
    let url = Url::parse("https://registry").ok()?.join(address).ok()?;
    Some(format!("{}{}", url.path(), url.query().map(|q| format!("?{q}")).unwrap_or_default()))
}

/// Names from all pages of a list. None when the registry does not share it.
async fn names(host: &str, path: String, key: &str, login: Option<&Login>, scope: &str, private: bool) -> anyhow::Result<Option<Vec<String>>> {
    let mut all = Vec::new();
    let mut next = Some(path);
    for page in 0..PAGES {
        let Some(path) = next else { break };
        let answer = registry(host, &path, login, scope, private).await?;
        next = next_page(&answer.headers);
        if key == "repositories" && matches!(answer.status.as_u16(), 401 | 403 | 404 | 405) {
            return Ok((page > 0).then_some(all));
        }
        if answer.status == StatusCode::NOT_FOUND {
            bail!("The registry does not know this image. Check the name.");
        }
        let body = answer.ok("The registry")?;
        all.extend(body[key].as_array().into_iter().flatten().filter_map(text));
    }
    Ok(Some(all))
}

/* What the picker shows */

/// "9" before "10", as people count.
fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |s: &str| {
        let mut out: Vec<(String, u128)> = Vec::new();
        let mut rest = s;
        while !rest.is_empty() {
            let word = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
            let after = &rest[word..];
            let digits = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
            out.push((rest[..word].to_owned(), after[..digits].parse().unwrap_or(0)));
            rest = &after[digits..];
        }
        out
    };
    let (a, b) = (parts(a), parts(b));
    for ((x, m), (y, n)) in a.iter().zip(&b) {
        let order = by_name(x, y).then(m.cmp(n));
        if order.is_ne() {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

/// Newest first when their dates are known; else latest, then versions from high to low.
fn sorted_tags(tags: Vec<Tag>) -> Vec<Tag> {
    const MOST: usize = 300;
    let mut seen: indexmap::IndexMap<String, Tag> = indexmap::IndexMap::new();
    for t in tags {
        if seen.get(&t.name).is_none_or(|had| t.updated_at > had.updated_at) {
            seen.insert(t.name.clone(), t);
        }
    }
    let mut tags: Vec<Tag> = seen.into_values().collect();
    tags.sort_by(|a, b| match (&a.updated_at, &b.updated_at) {
        (Some(x), Some(y)) if x != y => y.cmp(x),
        _ => (b.name == "latest").cmp(&(a.name == "latest")).then_with(|| natural(&b.name, &a.name)),
    });
    tags.truncate(MOST);
    tags
}

/// The images of a saved registry, and whether it shares its list at all.
pub async fn images(app: &App, row: &Registry, private: bool) -> anyhow::Result<Value> {
    const MOST: usize = 500;
    let login = row.login(app)?;
    let mut images = if row.kind == "ghcr" || row.host == "ghcr.io" {
        github_images(row, &login).await?
    } else if row.kind == "dockerhub" || is_hub(&row.host) {
        hub_images(row, &login).await?
    } else {
        match names(&row.host, "/v2/_catalog?n=500".into(), "repositories", Some(&login), "registry:catalog:*", private).await? {
            Some(names) => names.into_iter().map(|name| Image { r#ref: format!("{}/{name}", row.host), name, updated_at: None, private: None }).collect(),
            None => return Ok(json!({ "images": [], "listable": false, "note": "This registry does not share its list of images. Type the image name." })),
        }
    };
    images.sort_by(|a, b| match (&a.updated_at, &b.updated_at) {
        (Some(x), Some(y)) if x != y => y.cmp(x),
        _ => by_name(&a.name, &b.name),
    });
    images.truncate(MOST);
    Ok(json!({ "images": images, "listable": true, "note": null }))
}

/// The tags of an image, newest first. `saved`: the registry whose login may be used.
pub async fn tags(app: &App, saved: Option<&Registry>, image: &str, private: bool) -> anyhow::Result<Vec<Tag>> {
    let (host, repository) = split(image);
    let same = |r: &&Registry| r.host.eq_ignore_ascii_case(&host) || (is_hub(&r.host) && is_hub(&host));
    let login = saved.filter(same).map(|r| r.login(app)).transpose()?;
    if host == "docker.io" {
        return Ok(sorted_tags(hub_tags(&repository, login.as_ref()).await?));
    }
    if let Some(login) = login.as_ref().filter(|_| host == "ghcr.io")
        && let Ok(Some(tags)) = github_tags(&repository, login).await
        && !tags.is_empty()
    {
        return Ok(sorted_tags(tags));
    }
    let names = names(&host, format!("/v2/{repository}/tags/list?n=1000"), "tags", login.as_ref(), &format!("repository:{repository}:pull"), private).await?;
    Ok(sorted_tags(names.unwrap_or_default().into_iter().map(|name| Tag { name, updated_at: None }).collect()))
}

/// Fills a tag's pattern in and makes it one Docker takes.
pub fn render_tag(pattern: Option<&str>, commit: &str, deployment: &str, branch: &str, service: &str, day: &str) -> String {
    let short = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\w+)\}").expect("the pattern is valid"));
    let tag = NAME.replace_all(pattern.map(str::trim).filter(|p| !p.is_empty()).unwrap_or("{short}-{deployment}"), |c: &regex::Captures| match &c[1] {
        "commit" => commit.to_owned(),
        "short" => short(commit, 7),
        "deployment" => short(deployment, 8),
        "branch" => branch.to_owned(),
        "service" => service.to_owned(),
        "date" => day.to_owned(),
        _ => String::new(),
    });
    let mut out = String::new();
    for c in tag.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '_' | '.') { c } else { '-' };
        if c != '-' || !out.ends_with('-') {
            out.push(c);
        }
    }
    let out = out.trim_start_matches(['.', '-']).trim_end_matches(['.', '-']);
    if out.is_empty() { short(deployment, 8) } else { short(out, 128) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_images() {
        for (image, h, r) in [
            ("nginx", "docker.io", "library/nginx"),
            ("nginx:1.2@sha256:00", "docker.io", "library/nginx"),
            ("a/b:1", "docker.io", "a/b"),
            ("index.docker.io/nginx", "docker.io", "library/nginx"),
            ("GHCR.io/a/b/c:x", "ghcr.io", "a/b/c"),
            ("localhost:5000/a", "localhost:5000", "a"),
        ] {
            assert_eq!(split(image), (h.to_owned(), r.to_owned()), "{image}");
        }
        assert_eq!(host("https://Registry.Test:5000/v2/").as_deref(), Some("registry.test:5000"));
        assert!(host("a b").is_none() && host("").is_none() && repository("Team/App/").as_deref() == Some("team/app") && repository("a//b").is_none());
    }

    #[test]
    fn tags_in_order() {
        let t = |name: &str, at: Option<&str>| Tag { name: name.into(), updated_at: at.map(str::to_owned) };
        let names = |tags: Vec<Tag>| sorted_tags(tags).into_iter().map(|t| t.name).collect::<Vec<_>>();
        assert_eq!(names(vec![t("1.9", None), t("1.10", None), t("latest", None), t("1.10-alpine", None), t("1.9", None)]), ["latest", "1.10-alpine", "1.10", "1.9"]);
        assert_eq!(names(vec![t("a", Some("2026-01-01")), t("latest", Some("2025-01-01")), t("b", Some("2026-02-01"))]), ["b", "a", "latest"]);
    }

    #[test]
    fn tags_from_a_pattern() {
        let render = |p: Option<&str>| render_tag(p, "0123456789", "abcdefghij", "feat/x y", "web", "20270101");
        assert_eq!(render(None), "0123456-abcdefgh");
        assert_eq!(render(Some("{branch}-{date}-{nope}")), "feat-x-y-20270101");
        assert_eq!(render(Some("...")), "abcdefgh");
    }

    #[test]
    fn pages() {
        let link = |v: &str| next_page(&HeaderMap::from_iter([(LINK, HeaderValue::from_str(v).unwrap())]));
        assert_eq!(link("</v2/_catalog?last=a&n=5>; rel=\"next\"").as_deref(), Some("/v2/_catalog?last=a&n=5"));
        assert_eq!(link("<https://evil.test/v2/x>; rel=\"next\"").as_deref(), Some("/v2/x"));
        assert_eq!(link("</v2/x>; rel=\"prev\""), None);
    }
}
