//! The CLI on Serve's own machine needs no `serve login`: cli.json in the data folder has a token of an admin of the
//! Root organization. Root on this machine controls Serve already (the database, Docker's socket), so the file opens
//! nothing new. Only its owner may read it.

use std::{path::Path, time::Duration};

use anyhow::Context;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::{
    Shared,
    actions::tokens::new_token,
    common::{
        crypto::sha256_hex,
        ids::{new_id, token},
        settings,
    },
    instance::data_dir,
};

const NO_ADMIN: &str = "Server CLI: no admin yet, cli.json not written";

/// Looks again every ten minutes: an admin may have left, or Root may be another organization. Each minute while there is no
/// admin yet.
pub fn keep(app: &Shared, stop: &CancellationToken) {
    let (app, stop) = (app.clone(), stop.clone());
    tokio::spawn(async move {
        let mut last = String::new();
        loop {
            let said = match write(&app).await {
                Ok(said) => said,
                // Without it the CLI on this machine has to sign in.
                Err(e) => format!("Server CLI: could not write {}: {e:#}", data_dir().join("cli.json").display()),
            };
            if said != last {
                tracing::info!("{said}");
            }
            let wait = Duration::from_secs(if said == NO_ADMIN { 60 } else { 600 });
            last = said;
            if stop.run_until_cancelled(tokio::time::sleep(wait)).await.is_none() {
                return;
            }
        }
    });
}

/// Where the CLI on this machine reaches the dashboard. In a container the port is published on the machine; 127.0.0.1 inside
/// would be the container itself.
fn url(get: impl Fn(&str) -> Option<String>, public: Option<&str>) -> String {
    let is_port = |p: &String| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if let Some(port) = get("SERVE_DASHBOARD_PORT").map(|p| p.trim().to_owned()).filter(is_port) {
        return format!("http://127.0.0.1:{port}");
    }
    let own = format!("{}:{}", "http://127.0.0.1", get("PORT").filter(is_port).unwrap_or_else(|| "3000".into()));
    if get("SERVE_ROLE").is_none() {
        let set = get("BETTER_AUTH_URL").map(|u| u.trim_end_matches('/').to_owned());
        let is_here = |u: &String| u.split_once("://").is_some_and(|(_, h)| matches!(h.rsplit_once(':').map_or(h, |(h, _)| h), "localhost" | "127.0.0.1"));
        return set.filter(is_here).unwrap_or_else(|| own.replace("127.0.0.1", "localhost"));
    }
    public.map_or(own, str::to_owned)
}

async fn write(app: &Shared) -> anyhow::Result<String> {
    // One at a time: two workers at once (an update starts the new one early) would each make a token.
    let mut lock = app.db.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve:server-cli'))").execute(&mut *lock).await?;
    let (db, file) = (&app.db, data_dir().join("cli.json"));
    let saved: Value = tokio::fs::read_to_string(&file).await.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let organization: Option<(String, String)> = match settings::root_organization(db).await? {
        Some(root) => sqlx::query_as("select id, name from organization where id = $1").bind(root).fetch_optional(db).await?,
        None => None,
    };
    let root = organization.as_ref().map(|o| o.0.as_str());
    let admins: Vec<String> =
        sqlx::query_scalar("select user_id from member where organization_id = $1 and role in ('owner', 'admin') order by created_at").bind(root).fetch_all(db).await?;
    // Tokens are known by their id: one that someone named "Server CLI" is theirs.
    let stored = settings::text(db, "serverCliTokenId").await?;
    let in_file: Option<(String, String, Option<DateTime<Utc>>)> = match saved["token"].as_str() {
        Some(t) => {
            sqlx::query_as("select id, user_id, expires_at from api_token where token_hash = $1 and organization_id = $2").bind(sha256_hex(t)).bind(root).fetch_optional(db).await?
        }
        None => None,
    };
    let current = in_file.filter(|t| stored.as_ref().is_none_or(|s| *s == t.0));
    let revoke = async |keep: Option<&str>| match stored.as_deref().filter(|s| Some(*s) != keep && current.as_ref().is_none_or(|c| c.0 != **s)) {
        Some(old) => sqlx::query("delete from api_token where id = $1").bind(old).execute(db).await.map(drop),
        None => Ok(()),
    };
    let (Some((organization_id, organization)), Some(first)) = (&organization, admins.first()) else {
        // Nothing to write until someone signs up.
        let _ = tokio::fs::remove_file(&file).await;
        if let Some(id) = &stored {
            sqlx::query("delete from api_token where id = $1").bind(id).execute(db).await?;
            settings::save(db, "serverCliTokenId", None).await?;
        }
        return Ok(NO_ADMIN.into());
    };
    let works = current.as_ref().filter(|(_, user, until)| until.is_none_or(|t| t > Utc::now()) && admins.contains(user));
    let (secret, token_id, user_id, is_new) = match works {
        Some((id, user, _)) => (saved["token"].as_str().unwrap_or_default().to_owned(), id.clone(), user.clone(), false),
        None => {
            let ((secret, hash, prefix), id) = (new_token(), new_id());
            sqlx::query("insert into api_token (id, organization_id, user_id, name, token_hash, prefix, scopes) values ($1, $2, $3, 'Server CLI', $4, $5, '{admin}')")
                .bind(&id)
                .bind(organization_id)
                .bind(first)
                .bind(hash)
                .bind(prefix)
                .execute(db)
                .await?;
            (secret, id, first.clone(), true)
        }
    };
    let (name, email): (String, String) = sqlx::query_as("select name, email from \"user\" where id = $1").bind(&user_id).fetch_one(db).await?;
    let public = Some(settings::public_base_url(db).await?).filter(|u| !u.is_empty());
    let content = json!({
        "url": url(|k| std::env::var(k).ok(), public.as_deref()), "publicUrl": public, "token": secret,
        "organization": { "id": organization_id, "name": organization }, "user": { "name": name, "email": email },
    });
    if (is_new || saved != content)
        && let Err(e) = replace(&file, &content).await
    {
        // The token would be of no use without the file; the one before stays.
        if is_new {
            sqlx::query("delete from api_token where id = $1").bind(&token_id).execute(db).await?;
        }
        return Err(e);
    }
    if stored.as_deref() != Some(&token_id) {
        settings::save(db, "serverCliTokenId", Some(&json!(token_id))).await?;
    }
    revoke(Some(&token_id)).await?;
    lock.commit().await?;
    Ok(if is_new { format!("Server CLI: new token for {email} written to {}", file.display()) } else { "Server CLI: token still valid".into() })
}

/// Written beside it first, so nobody reads half a file. The name is random and the file must be new: nothing that lies at
/// that path, like a link, is written through.
async fn replace(file: &Path, content: &Value) -> anyhow::Result<()> {
    let beside = file.with_extension(format!("{}.tmp", token(16)));
    let done = async {
        let mut f = tokio::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&beside).await?;
        f.write_all(format!("{}\n", serde_json::to_string_pretty(content)?).as_bytes()).await?;
        f.sync_all().await?;
        tokio::fs::rename(&beside, file).await.context("The file cannot be put in its place")
    }
    .await;
    if done.is_err() {
        let _ = tokio::fs::remove_file(&beside).await;
    }
    done
}

#[cfg(test)]
mod tests {
    use super::url;

    #[test]
    fn where_it_is() {
        let of = |all: &'static [(&str, &str)], public: Option<&str>| url(move |k| all.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned()), public);
        assert_eq!(of(&[("SERVE_DASHBOARD_PORT", "8000"), ("SERVE_ROLE", "worker")], Some("https://s.test")), "http://127.0.0.1:8000");
        assert_eq!(of(&[("SERVE_ROLE", "worker")], Some("https://s.test")), "https://s.test");
        assert_eq!(of(&[("BETTER_AUTH_URL", "http://localhost:4000/")], None), "http://localhost:4000");
        assert_eq!(of(&[("BETTER_AUTH_URL", "https://s.test"), ("PORT", "5000")], None), "http://localhost:5000");
    }
}
