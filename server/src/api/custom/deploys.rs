//! Deploying, also from files that the CLI sends.

use axum::http::header;
use serde_json::{Value, json};

use crate::{
    access::permissions::Permission,
    api::router::{Done, Req, bad, status},
    common::{
        error::{Error, Result},
        ids::new_id,
    },
    deploy::{
        queue::{self as deploys, Failed, New},
        uploads::{self, Stored},
    },
    stacks,
};

/// A .tar.gz may come as any of these, or as nothing in particular.
const TYPES: [&str; 6] = ["application/gzip", "application/x-gzip", "application/octet-stream", "application/x-tar", "application/x-compressed-tar", "application/tar+gzip"];

fn refused(e: Failed) -> Error {
    match e {
        Failed::Refused(why) => status(409, why),
        Failed::Database(e) => e.into(),
        Failed::Read(e) => e,
    }
}

pub async fn deploy(c: &Req) -> Done {
    c.service().await?;
    let action = if c.body["noCache"] == true { "services/deployWithoutCache" } else { "services/deployService" };
    let done = c.act(action, vec![c.param("serviceId").into()]).await?;
    Ok(json!({ "deploymentId": done["id"] }).into())
}

pub async fn upload(c: &Req) -> Done {
    let s = c.service().await?;
    if s.r#type != "app" {
        return Err(bad(format!("Only apps can be deployed from uploaded files. This is a {}.", if s.r#type == "compose" { "compose stack" } else { "database" })));
    }
    let from = s.source()["type"].as_str().unwrap_or("image").to_owned();
    if from == "image" {
        return Err(bad("This app runs an image, so there is nothing to build from files. Set its source to {\"type\": \"upload\"} to deploy it from the CLI."));
    }
    // Other files than its source has change what it runs, as a new source does.
    if from != "upload" {
        c.need(Permission::ServicesManage)?;
    }
    if s.has_host_access() && !(c.me.is_root && c.me.is_instance_admin) {
        return Err(status(403, "This app has host access (privileged mode, host paths or devices), so only admins of the Root organization can deploy uploaded files to it."));
    }
    let text = |name| c.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let kind = text(header::CONTENT_TYPE).split(';').next().unwrap_or_default().trim().to_lowercase();
    if !kind.is_empty() && !TYPES.contains(&kind.as_str()) {
        return Err(bad(format!("Send the project folder as a .tar.gz with Content-Type: application/gzip (got {kind}).")));
    }
    // Before the files come: they can be large.
    if let Some(why) = deploys::refusal(&c.app.db, &s.id, "cli", &c.auth.user_id).await.map_err(refused)? {
        return Err(status(409, why));
    }
    let id = new_id();
    let declared = text(header::CONTENT_LENGTH).parse().unwrap_or(0);
    let stored = uploads::receive(&s.id, &id, c.take_file(), declared).await.map_err(|(s, why)| Error::Status(s, why))?;
    let no_cache = c.asks("noCache") && s.build.is_some();
    let was_set = s.build.as_ref().is_some_and(|b| b["noCacheOnce"] == true);
    if no_cache {
        once(c, &s.id, true).await?;
    }
    let done = queue(c, &s.id, &id, &stored).await;
    if done.is_err() {
        uploads::discard(&stored).await;
        // Nothing was queued: the next one must not pay for this one's wish.
        if no_cache && !was_set {
            let _ = once(c, &s.id, false).await;
        }
    }
    done
}

async fn once(c: &Req, service_id: &str, on: bool) -> Result<()> {
    sqlx::query("update service set build = jsonb_set(build, '{noCacheOnce}', $2) where id = $1").bind(service_id).bind(Value::from(on)).execute(&c.app.db).await?;
    Ok(())
}

async fn queue(c: &Req, service_id: &str, id: &str, stored: &Stored) -> Done {
    if stored.files == 0 {
        return Err(bad("The upload holds no files. Check that the folder is not empty and that your ignore files do not leave out everything."));
    }
    let upload = json!({ "archive": stored.archive, "size": stored.size, "files": stored.files, "dirty": c.asks("dirty") });
    let given = |k: &str| c.query[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
    if let Some(run) = given("stackRun") {
        if !stacks::run::attach(&c.app, &run, service_id, upload, &c.auth.user_id).await? {
            return Err(status(409, "This service is not waiting for your files in that stack run (only who ran serve compose up sends them)."));
        }
        return Ok(json!({ "deploymentId": null, "stackRun": run }).into());
    }
    let new = New {
        id: Some(id.to_owned()),
        user_id: Some(c.auth.user_id.clone()),
        commit_sha: given("commit").map(|s| s.to_lowercase()),
        commit_message: given("message"),
        branch: given("branch"),
        upload: Some(upload),
        ..New::default()
    };
    let id = deploys::queue(&c.app, service_id, "cli", new).await.map_err(refused)?;
    let _ = uploads::prune(&c.app.db, service_id).await;
    Ok(json!({ "deploymentId": id }).into())
}
