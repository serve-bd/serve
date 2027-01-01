//! Previews of pull requests, and the secret of the deploy hook.

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, confirm_name, confirm_yes, deploy, is_list_only, short};
use crate::{
    api::{Json, empty, p},
    app::{App, Kind, is_named, is_preview, kind_of},
    errors::{Result, usage},
    ui,
};

/// List the open pull requests and their previews
///
/// List the open pull requests of the app's repository, with the preview each one has. For an app that runs an image, list its
/// previews (deployed by image tag).
///
/// Previews must be on for the app (Settings → Previews in the dashboard).
#[derive(Args)]
#[command(after_help = "Examples:\n  serve previews\n  serve previews deploy 42\n  serve previews rm 42")]
pub struct Previews {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<PreviewsCommand>,
}

#[derive(Subcommand)]
enum PreviewsCommand {
    /// List the open pull requests and their previews
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Deploy the preview of a pull request (again)
    ///
    /// Deploy the preview of an open pull request: one opened before previews were on, or one to build again. Pull requests from forks
    /// are not deployed.
    ///
    /// For an app that runs an image, --tag deploys that image tag (or a sha256 digest) as the preview with this number; the same
    /// number again moves that preview to the new tag.
    ///
    /// --wait follows the build log until the preview is live.
    #[command(after_help = "Examples:\n  serve previews deploy 42\n  serve previews deploy 42 --wait\n  serve previews deploy 7 --tag pr-7")]
    Deploy {
        #[arg(value_name = "PR_NUMBER")]
        pr: String,
        /// An image app: the image tag (or digest) to run
        #[arg(long)]
        tag: Option<String>,
        /// Follow the build log until it ends
        #[arg(long, short)]
        wait: bool,
    },
    /// Remove a pull request preview
    ///
    /// Remove a preview (and its database copy) before its pull request closes. Name it by the pull request number, or by the
    /// preview's name or id. Asks for the preview's name unless you pass --yes. Pushing to the pull request again deploys a new
    /// preview.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve previews rm 42\n  serve previews rm 42 --yes")]
    Rm {
        #[arg(value_name = "PR_NUMBER_OR_PREVIEW")]
        preview: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
}

/// The app that has the previews, also when the folder is linked to one of them.
fn target(app: &App) -> Result<Value> {
    let s = app.target(Kind::App)?;
    if is_preview(&s) {
        return app.api()?.service(s.s("parentServiceId"));
    }
    if s.s("type") != "app" {
        bail!("{} is a {}: previews are for apps", s.s("name"), kind_of(&s));
    }
    Ok(s)
}

fn of(app: &App, s: &Value) -> Result<Vec<Value>> {
    Ok(app.api()?.services(s.s("projectId"), "")?.into_iter().filter(|x| x["parentServiceId"] == s["id"]).collect())
}

/// "42" or "#42".
fn number(text: &str) -> Option<u32> {
    text.strip_prefix('#').unwrap_or(text).parse().ok().filter(|n| *n > 0)
}

fn url(app: &App, id: &str) -> String {
    let all = app.api().and_then(|api| api.list(&format!("/services/{}/domains", p(id)), "domains")).unwrap_or_default();
    all.iter().find(|d| d.yes("primary")).or(all.first()).map(|d| d.s("url").to_owned()).unwrap_or_default()
}

fn is_image(s: &Value) -> bool {
    s["source"].s("type") == "image"
}

impl Previews {
    pub fn run(self, app: &App) -> Result {
        let json = match self.command {
            None => self.out.json,
            Some(PreviewsCommand::Ls(out)) => out.json || self.out.json,
            Some(PreviewsCommand::Deploy { pr, tag, wait }) => {
                is_list_only(self.out.json)?;
                return start(app, &pr, tag.filter(|t| !t.is_empty()), wait);
            }
            Some(PreviewsCommand::Rm { preview, yes }) => {
                is_list_only(self.out.json)?;
                return remove(app, &preview, yes);
            }
        };
        let s = target(app)?;
        // An app that runs an image has no pull requests to read.
        if is_image(&s) {
            return list_of_image(app, &s, json);
        }
        let all = app.api()?.list(&format!("/services/{}/pull-requests", p(s.s("id"))), "pullRequests")?;
        if json {
            return ui::json(&all.into());
        }
        if all.is_empty() {
            ui::info(&format!("{} has no open pull requests.", s.s("name")));
            return Ok(());
        }
        let rows = all.iter().map(|pr| {
            let preview = match pr.text("previewId") {
                Some(id) => Some(url(app, id)).filter(|u| !u.is_empty()).unwrap_or_else(|| "yes".into()),
                None => ui::out_dim(if pr.yes("fork") { "fork: not deployed" } else { "none" }),
            };
            vec![format!("#{}", pr.int("number")), short(pr.s("title"), 50), pr.s("branch").into(), pr.s("author").into(), preview]
        });
        ui::table(&["PR", "TITLE", "BRANCH", "AUTHOR", "PREVIEW"], rows.collect());
        Ok(())
    }
}

fn list_of_image(app: &App, s: &Value, json: bool) -> Result {
    let all = of(app, s)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info(&format!("{} has no previews. Deploy one with `serve previews deploy <number> --tag <image tag>`.", s.s("name")));
        return Ok(());
    }
    let rows = all.iter().map(|x| vec![format!("#{}", x.int("previewPr")), ui::status(x.s("status")), x.s("name").into(), url(app, x.s("id"))]);
    ui::table(&["NUMBER", "STATUS", "PREVIEW", "URL"], rows.collect());
    Ok(())
}

fn start(app: &App, pr: &str, tag: Option<String>, wait: bool) -> Result {
    let n = number(pr).ok_or_else(|| usage(format!("\"{pr}\" is not a pull request number")))?;
    let s = target(app)?;
    let (api, id, name) = (app.api()?, p(s.s("id")), s.s("name"));
    let r = match tag {
        Some(tag) if is_image(&s) => api.post(&format!("/services/{id}/previews"), &json!({ "pr": n, "tag": tag }))?,
        None if is_image(&s) => return Err(usage(format!("{name} runs an image: pass --tag with the image tag to preview"))),
        Some(_) => return Err(usage(format!("--tag is for apps that run an image; {name} is built from a repository"))),
        None => api.post(&format!("/services/{id}/pull-requests/{n}/preview"), &empty())?,
    };
    ui::success(&format!("Deploying the preview of #{n} for {}.", ui::bold(name)));
    match r.text("deploymentId") {
        None => Ok(()),
        Some(d) if wait => deploy::wait(app, &api.service(r.s("previewId"))?, d),
        Some(d) => {
            ui::line(&ui::dim(&format!("Follow it with: serve logs --build {d} -f")));
            Ok(())
        }
    }
}

fn remove(app: &App, typed: &str, yes: bool) -> Result {
    let (s, n) = (target(app)?, number(typed));
    let all = of(app, &s)?;
    let found = all.iter().find(|x| n.is_some_and(|n| x.int("previewPr") == i64::from(n)) || x.s("id") == typed || is_named(x, typed));
    let preview = found.with_context(|| match n {
        Some(n) => format!("{} has no preview for #{n}", s.s("name")),
        None => format!("{} has no preview \"{typed}\"", s.s("name")),
    })?;
    confirm_name("a preview", preview.s("name"), yes)?;
    app.api()?.delete(&format!("/previews/{}", p(preview.s("id"))))?;
    ui::success(&format!("Removed the preview {} (#{}).", ui::bold(preview.s("name")), preview.int("previewPr")));
    Ok(())
}

/* The deploy hook */

/// Manage the service's deploy hook
///
/// Manage the deploy hook of the service: the secret URL that deploys it when called (from CI, for example).
#[derive(Subcommand)]
pub enum Webhook {
    /// Make a new deploy hook secret (the old URL stops working)
    ///
    /// Make a new secret for the service's deploy hook and print the new deploy hook URL. The old URL stops working right away, so
    /// update the places that call it. A repository hook Serve registered gets the new secret by itself. Asks first unless you pass
    /// --yes.
    #[command(after_help = "Examples:\n  serve webhook rotate\n  serve webhook rotate --yes --service api")]
    Rotate {
        /// Do not ask first
        #[arg(long, short)]
        yes: bool,
    },
}

/// The address, or the secret alone to make it of.
fn hook(base: &str, service: &str, r: &Value) -> Option<String> {
    let whole = r.text("deployHookUrl").or_else(|| r.text("url")).map(str::to_owned);
    let secret = ["webhookSecret", "secret", "token"].iter().find_map(|k| r.text(k));
    whole.or_else(|| secret.map(|t| format!("{base}/api/deploy-hooks/{}?token={t}", p(service))))
}

impl Webhook {
    pub fn run(self, app: &App) -> Result {
        let Self::Rotate { yes } = self;
        let s = app.target(Kind::Any)?;
        let question = format!("Make a new deploy hook secret for {}? The old URL stops working.", s.s("name"));
        confirm_yes(&question, "make a new deploy hook secret", yes)?;
        let r = app.api()?.post(&format!("/services/{}/webhook-secret", p(s.s("id"))), &empty())?;
        ui::success(&format!("Made a new deploy hook secret for {}. The old URL no longer works.", ui::bold(s.s("name"))));
        match hook(&app.login()?.url, s.s("id"), &r) {
            Some(url) => ui::out(&url),
            None => ui::line(&ui::dim(&format!("Copy the new URL from {}/settings/webhooks", app.page_of(&s)?))),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_numbers_and_hooks() {
        assert_eq!(["42", "#42", "0", "-1", "x"].map(number), [Some(42), Some(42), None, None, None]);
        assert_eq!(hook("https://a.test", "s1", &json!({ "secret": "t" })).unwrap(), "https://a.test/api/deploy-hooks/s1?token=t");
        assert_eq!(hook("https://a.test", "s1", &json!({ "url": "https://b.test/x" })).unwrap(), "https://b.test/x");
        assert_eq!(hook("https://a.test", "s1", &json!({})), None);
    }
}
