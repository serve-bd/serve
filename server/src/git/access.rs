//! Which login reaches a repository

use std::collections::HashMap;

use url::Url;

use super::{
    Login, OauthApp, clone, github,
    providers::{Access, Repository},
    with_token,
};
use crate::App;

/// Repositories of logins that were listed already: a plan lists each once.
#[derive(Default)]
pub struct Listed(HashMap<String, Option<Vec<Repository>>>);

impl Listed {
    /// None when a login cannot list them, like an SSH key.
    async fn of(&mut self, app: &App, login: &Login) -> Option<&[Repository]> {
        if !self.0.contains_key(&login.id) {
            let list = async {
                match login.provider.as_str() {
                    "ssh" => Ok(None),
                    "github-app" => github::repositories(app, login).await.map(Some),
                    _ => {
                        let group = match &login.oauth_app_id {
                            Some(id) => OauthApp::find(app, id).await?.and_then(|a| a.group_path),
                            None => None,
                        };
                        let group = group.as_deref();
                        with_token(app, login, |token| Box::pin(async move { Access::of(login, &token).repositories(app, group).await })).await.map(Some)
                    }
                }
            };
            self.0.insert(login.id.clone(), list.await.unwrap_or_default());
        }
        self.0[&login.id].as_deref()
    }

    async fn has(&mut self, app: &App, login: &Login, path: &str) -> bool {
        self.of(app, login).await.is_some_and(|l| l.iter().any(|r| r.full_name.to_lowercase() == path))
    }
}

/// owner/repository of an https address in small letters; None for SSH.
fn path_of(repository: &str) -> Option<String> {
    let url = Url::parse(&clone::address(repository)).ok().filter(|u| u.scheme() != "ssh")?;
    let path = url.path().trim_matches('/').to_lowercase();
    Some(path.strip_suffix(".git").unwrap_or(&path).to_owned())
}

async fn reaches(app: &App, repository: &str, login: Option<&str>, organization_id: &str) -> bool {
    clone::branches(app, &clone::address(repository), login, organization_id).await.is_ok()
}

/// The login to use: its id and name, and what the person should know. A public repository without one deploys
/// too, but pushes do not deploy it.
#[derive(Debug, Default)]
pub struct Found {
    pub login: Option<(String, String)>,
    pub note: Option<String>,
}

/// The organization's first login with access. Public repositories get one too when one sees them: a login is
/// what holds the webhook. `preferred`: only the login with this name. Err: said to the person.
pub async fn find(app: &App, organization_id: &str, repository: &str, preferred: Option<&str>, listed: &mut Listed) -> sqlx::Result<Result<Found, String>> {
    let logins = clone::logins_for(app, organization_id, repository).await?;
    let path = path_of(repository).unwrap_or_default();
    let of = |l: &Login| Ok(Ok(Found { login: Some((l.id.clone(), l.name.clone())), note: None }));
    if let Some(name) = preferred.filter(|p| !p.is_empty()) {
        let known: bool =
            sqlx::query_scalar("select exists (select 1 from git_credential where organization_id = $1 and name = $2)").bind(organization_id).bind(name).fetch_one(&app.db).await?;
        if !known {
            return Ok(Err(format!("No git login is named \"{name}\". See Settings → Git for the names.")));
        }
        let Some(login) = logins.iter().find(|l| l.name == name) else {
            return Ok(Err(format!("The git login \"{name}\" is for another host than {repository}.")));
        };
        if listed.has(app, login, &path).await || reaches(app, repository, Some(&login.id), organization_id).await {
            return of(login);
        }
        return Ok(Err(format!("The git login \"{name}\" has no access to {repository}.")));
    }
    for login in &logins {
        if !path.is_empty() && listed.has(app, login, &path).await {
            return of(login);
        }
    }
    if !reaches(app, repository, None, organization_id).await {
        for login in &logins {
            if reaches(app, repository, Some(&login.id), organization_id).await {
                return of(login);
            }
        }
        let tried: Vec<&str> = logins.iter().map(|l| l.name.as_str()).collect();
        return Ok(Err(if tried.is_empty() {
            format!("Could not reach {repository}. If it is private, add a git login with access in Settings → Git.")
        } else {
            format!("None of the git logins can reach {repository} (tried {}). Check the URL, or add a login with access in Settings → Git.", tried.join(", "))
        }));
    }
    let note = if logins.is_empty() {
        format!("{repository} deploys as a public repository. Add a git login with access in Settings → Git to deploy on push.")
    } else {
        format!("No git login has access to {repository}: it deploys as a public repository, and pushes do not deploy it.")
    };
    Ok(Ok(Found { login: None, note: Some(note) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(path_of("A/b").as_deref(), Some("a/b"));
        assert_eq!(path_of("https://git.test/G/s/R.git/").as_deref(), Some("g/s/r"));
        assert_eq!((path_of("git@x.test:a/b"), path_of("ssh://git@x.test/a/b")), (None, None));
    }
}
