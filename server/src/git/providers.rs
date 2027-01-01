//! What Serve asks the providers of git servers

use anyhow::{anyhow, bail};
use percent_encoding::percent_decode_str;
use reqwest::Method;
use serde::Serialize;
use serde_json::Value;

use super::{Answer, Login, Rejected, Target, ask};
use crate::{App, common::net::component};

/// The address of a provider's API; empty for one that needs a server and has none.
pub fn api(provider: &str, base: Option<&str>) -> String {
    let base = base.map(|b| b.trim().trim_end_matches('/')).filter(|b| !b.is_empty());
    match provider {
        "github" => base.map_or_else(|| "https://api.github.com".into(), |b| format!("{b}/api/v3")),
        "gitlab" => format!("{}/api/v4", base.unwrap_or("https://gitlab.com")),
        "gitea" => format!("{}/api/v1", base.unwrap_or("https://gitea.com")),
        "bitbucket" => "https://api.bitbucket.org/2.0".into(),
        "bitbucket-dc" => base.map(|b| format!("{b}/rest/api/1.0")).unwrap_or_default(),
        _ => String::new(),
    }
}

/// The path of a repository at Bitbucket Data Center. Its https addresses have /scm/ in front.
pub fn data_center_path(path: &str) -> String {
    let mut parts = path.rsplit('/');
    let (repository, project) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    format!("projects/{project}/repos/{repository}")
}

/// The header a token goes in. One from a sign-in is always a Bearer.
pub fn token_header(provider: &str, token: &str, is_oauth: bool) -> (&'static str, String) {
    match provider {
        "gitlab" if !is_oauth => ("private-token", token.to_owned()),
        "gitea" if !is_oauth => ("authorization", format!("token {token}")),
        _ => ("authorization", format!("Bearer {token}")),
    }
}

/// A token at a provider, saved or not.
pub struct Access<'a> {
    pub provider: &'a str,
    pub token: &'a str,
    pub base: Option<&'a str>,
    pub is_oauth: bool,
    pub organization_id: &'a str,
}

impl<'a> Access<'a> {
    pub fn of(login: &'a Login, token: &'a str) -> Self {
        Self { provider: &login.provider, token, base: login.own_server(), is_oauth: login.is_oauth(), organization_id: &login.organization_id }
    }

    async fn get(&self, app: &App, path: &str) -> anyhow::Result<Answer> {
        let base = api(self.provider, self.base);
        if base.is_empty() {
            bail!("Enter the address of your Bitbucket server.");
        }
        let (name, value) = token_header(self.provider, self.token, self.is_oauth);
        let target = Target { own_server: self.base.is_some_and(|b| !b.trim().is_empty()), organization_id: self.organization_id };
        ask(app, target, Method::GET, &format!("{base}{path}"), &[("accept", "application/json"), ("user-agent", "serve"), (name, &value)], None).await
    }

    async fn json(&self, app: &App, path: &str) -> anyhow::Result<Value> {
        let answer = self.get(app, path).await?;
        match answer.status {
            401 | 403 => Err(Rejected("The token was rejected. Check that it is valid and has repository access.".into()).into()),
            _ if answer.is_ok() => answer.json(),
            code => bail!("Provider returned HTTP {code}"),
        }
    }

    /// Whose token it is. Fails when it does not work.
    pub async fn owner(&self, app: &App) -> anyhow::Result<String> {
        let name = match self.provider {
            "github" | "gitea" => self.json(app, "/user").await?["login"].take(),
            "gitlab" => self.json(app, "/user").await?["username"].take(),
            "bitbucket" => {
                let mut user = self.json(app, "/user").await?;
                if user["username"].is_string() { user["username"].take() } else { user["display_name"].take() }
            }
            // It has no "who am I": any page of repositories shows that the token works.
            "bitbucket-dc" => {
                let answer = self.get(app, "/repos?limit=1").await?;
                if matches!(answer.status, 401 | 403) {
                    bail!("The token was rejected. Check that it is valid and has repository access.");
                }
                if !answer.is_ok() {
                    bail!("Bitbucket answered HTTP {}. Check the server URL.", answer.status);
                }
                if !answer.json::<Value>().is_ok_and(|p| p["values"].is_array()) {
                    bail!("That address did not answer like a Bitbucket server. Check the server URL.");
                }
                let user = answer.headers.get("x-ausername").and_then(|v| v.to_str().ok()).map(|v| percent_decode_str(v).decode_utf8_lossy().into_owned());
                Value::from(user.unwrap_or_else(|| "access token".into()))
            }
            _ => bail!("Unsupported provider"),
        };
        name.as_str().map(str::to_owned).ok_or_else(|| anyhow!("The provider did not say whose token it is."))
    }

    /// What a token visibly lacks to manage webhooks. Only GitHub and GitLab tell.
    pub async fn missing_scope(&self, app: &App) -> Option<&'static str> {
        match self.provider {
            "github" => {
                let answer = self.get(app, "/user").await.ok()?;
                let scopes = answer.headers.get("x-oauth-scopes")?.to_str().ok()?;
                (!scopes.contains("admin:repo_hook") && !scopes.contains("write:repo_hook")).then_some("Needs repo and admin:repo_hook so Serve can add the deploy webhook.")
            }
            "gitlab" => {
                let answer = self.get(app, "/personal_access_tokens/self").await.ok().filter(Answer::is_ok)?;
                let scopes = answer.json::<Value>().ok()?["scopes"].as_array()?.clone();
                (!scopes.iter().any(|s| s == "api")).then_some("Needs the api scope so Serve can add the deploy webhook.")
            }
            _ => None,
        }
    }

    /// The repositories a token reaches, the newest first. `group`: only of this one at GitLab.
    pub async fn repositories(&self, app: &App, group: Option<&str>) -> anyhow::Result<Vec<Repository>> {
        let list = |v: &Value, one: fn(&Value) -> Repository| v.as_array().into_iter().flatten().map(one).collect::<Vec<_>>();
        match self.provider {
            "github" => {
                let mut all = Vec::new();
                for page in 1..=5 {
                    let path = format!("/user/repos?per_page=100&sort=pushed&page={page}&affiliation=owner,collaborator,organization_member");
                    let part = list(&self.json(app, &path).await?, Repository::of_github);
                    let last = part.len() < 100;
                    all.extend(part);
                    if last {
                        break;
                    }
                }
                Ok(all)
            }
            "gitlab" => {
                let path = match group.filter(|g| !g.is_empty()) {
                    Some(g) => format!("/groups/{}/projects?include_subgroups=true&per_page=100&order_by=last_activity_at", component(g)),
                    None => "/projects?membership=true&per_page=100&order_by=last_activity_at".into(),
                };
                Ok(list(&self.json(app, &path).await?, |r| Repository {
                    full_name: text(&r["path_with_namespace"]),
                    clone_url: text(&r["http_url_to_repo"]),
                    default_branch: r["default_branch"].as_str().unwrap_or("main").into(),
                    private: r["visibility"] != "public",
                    updated_at: some(&r["last_activity_at"]),
                    description: r["description"].as_str().map(str::to_owned),
                }))
            }
            "gitea" => Ok(list(&self.json(app, "/user/repos?limit=100").await?, |r| Repository {
                updated_at: some(&r["updated_at"]),
                description: some(&r["description"]),
                ..Repository::of_github(r)
            })),
            "bitbucket" => Ok(list(&self.json(app, "/repositories?role=member&pagelen=100&sort=-updated_on").await?["values"], |r| {
                let https = r["links"]["clone"].as_array().into_iter().flatten().find(|c| c["name"] == "https").map(|c| text(&c["href"])).unwrap_or_default();
                // Its addresses name the person.
                let clone_url = match https.split_once("//").and_then(|(scheme, rest)| Some((scheme, rest.split_once('@')?.1))) {
                    Some((scheme, rest)) => format!("{scheme}//{rest}"),
                    None => https,
                };
                Repository {
                    full_name: text(&r["full_name"]),
                    clone_url,
                    default_branch: r["mainbranch"]["name"].as_str().unwrap_or("main").into(),
                    private: r["is_private"] == true,
                    updated_at: some(&r["updated_on"]),
                    description: some(&r["description"]),
                }
            })),
            "bitbucket-dc" => {
                let web = self.base.unwrap_or_default().trim().trim_end_matches('/');
                let (mut all, mut start) = (Vec::new(), 0);
                for _ in 0..20 {
                    let page = self.json(app, &format!("/repos?limit=100&start={start}")).await?;
                    for r in page["values"].as_array().into_iter().flatten().filter(|r| r["archived"] != true) {
                        let (project, name) = (text(&r["project"]["key"]), text(&r["slug"]));
                        all.push(Repository {
                            clone_url: format!("{web}/scm/{}/{name}.git", project.to_lowercase()),
                            full_name: format!("{project}/{name}"),
                            default_branch: r["defaultBranch"].as_str().map(|b| b.trim_start_matches("refs/heads/")).filter(|b| !b.is_empty()).unwrap_or("main").into(),
                            private: r["public"] != true,
                            updated_at: None,
                            description: some(&r["description"]),
                        });
                    }
                    match page["nextPageStart"].as_i64().filter(|n| *n > 0 && page["isLastPage"] == false) {
                        Some(next) => start = next,
                        None => break,
                    }
                }
                Ok(all)
            }
            _ => Ok(Vec::new()),
        }
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn some(v: &Value) -> Option<String> {
    v.as_str().filter(|t| !t.is_empty()).map(str::to_owned)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Repository {
    pub full_name: String,
    pub clone_url: String,
    pub default_branch: String,
    pub private: bool,
    pub updated_at: Option<String>,
    pub description: Option<String>,
}

impl Repository {
    pub fn of_github(r: &Value) -> Self {
        Self {
            full_name: text(&r["full_name"]),
            clone_url: text(&r["clone_url"]),
            default_branch: text(&r["default_branch"]),
            private: r["private"] == true,
            updated_at: some(&r["pushed_at"]),
            description: r["description"].as_str().map(str::to_owned),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(api("github", None), "https://api.github.com");
        assert_eq!(api("gitlab", Some("https://git.test/x/ ")), "https://git.test/x/api/v4");
        assert_eq!((api("bitbucket-dc", None).as_str(), data_center_path("scm/PRJ/app").as_str()), ("", "projects/PRJ/repos/app"));
        assert_eq!(token_header("gitea", "t", false), ("authorization", "token t".into()));
        assert_eq!(token_header("gitlab", "t", true), ("authorization", "Bearer t".into()));
    }
}
