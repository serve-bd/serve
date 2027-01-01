//! A new SSH key in place of an old one, on every server that uses it.
//!
//! The new key is a row of its own. A server goes over to it only after a login with the new key alone worked, so one
//! that is offline or refuses it stays on the old one. The old key goes from the servers last. What is left to do stays
//! in the new key's `rotation`, so a run that was cut off goes on from there.

use std::{
    collections::{BTreeSet, HashMap},
    time::Duration,
};

use anyhow::{bail, ensure};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, types::Json};

use super::{keys, setup::accepts};
use crate::{
    App,
    machine::{self, Row, process::Options, sh},
    worker::queue::{Job, enqueue},
};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Failed {
    #[serde(rename = "serverId")]
    server_id: String,
    name: String,
    error: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rotation {
    pub from_id: String,
    pub from_public_key: String,
    pub remove_old: bool,
    /// Servers that still have the old key.
    pub cleanup: BTreeSet<String>,
    pub failed: Vec<Failed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(FromRow)]
struct Key {
    id: String,
    public_key: String,
    private_key: String,
    rotation: Option<Json<Rotation>>,
}

impl Key {
    async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as("select id, public_key, private_key, rotation from private_key where id = $1").bind(id).fetch_optional(&app.db).await
    }

    fn private(&self, app: &App) -> anyhow::Result<String> {
        app.cipher.decrypt(&self.private_key).ok_or_else(|| anyhow::anyhow!("The SSH key was saved with another encryption key."))
    }
}

async fn run(app: &App, row: &Row, script: &str) -> anyhow::Result<()> {
    let m = app.machine(&row.id).await?;
    let out = m.run_with(&format!("sh -c {}", sh(script)), Options { limit: Some(Duration::from_secs(30)), ..Options::default() }).await?;
    let said = out.stderr.trim().lines().last().map_or_else(|| format!("exit code {}", out.code), str::to_owned);
    ensure!(out.code == 0, "Could not change ~/.ssh/authorized_keys: {said}");
    Ok(())
}

/// Puts the new key on a server, and has Serve use it there.
async fn switch(app: &App, row: &Row, from: &Key, to: &Key) -> anyhow::Result<()> {
    ensure!(row.host_key.is_some(), "Its setup is not finished, so Serve cannot sign in yet.");
    let target = machine::target(app, row, None).await?;
    run(app, row, &keys::allow(&from.public_key, &to.public_key)).await?;
    if !accepts(&target, &to.private(app)?).await? {
        let _ = run(app, row, &keys::forbid(&to.public_key, None)).await;
        if keys::is_quantum_safe(&to.public_key) {
            bail!("The server refused the new key. A quantum-safe key needs OpenSSH 10.6 or newer on the server.");
        }
        bail!("The server refused the new key. It may read its allowed keys from another place than ~/.ssh/authorized_keys.");
    }
    sqlx::query("update server set private_key_id = $3 where id = $1 and private_key_id = $2").bind(&row.id).bind(&from.id).bind(&to.id).execute(&app.db).await?;
    Ok(())
}

/// Takes the old key from a server that uses the new one, and looks whether it opens it still.
async fn retire(app: &App, row: &Row, old: &str, from: Option<&Key>, to: &Key) -> anyhow::Result<()> {
    let target = machine::target(app, row, None).await?;
    run(app, row, &keys::forbid(old, Some(&to.public_key))).await?;
    let Some(from) = from else { return Ok(()) };
    if !accepts(&target, &from.private(app)?).await? {
        return Ok(());
    }
    // One that lets every key in, like Tailscale's SSH, decides by other means.
    if accepts(&target, &keys::make("", false)?.private).await? {
        return Ok(());
    }
    bail!("Uses the new key, but still lets the old one in. Remove the old key on the server: it is allowed in another place than ~/.ssh/authorized_keys.")
}

fn account(r: &Row) -> (String, String, i32) {
    (r.username.clone(), r.host.clone(), r.port)
}

/// Each on its own: one that fails does not hold the others up.
async fn each<'a, F: Future<Output = anyhow::Result<()>> + Send>(rows: impl Iterator<Item = &'a Row>, failed: &mut Vec<Failed>, work: impl Fn(&'a Row) -> F) -> Vec<String> {
    let (rows, work): (Vec<&Row>, Vec<F>) = rows.map(|r| (r, work(r))).unzip();
    let done = rows.into_iter().zip(futures_util::future::join_all(work).await);
    let mut good = Vec::new();
    for (r, done) in done {
        match done {
            Ok(()) => good.push(r.id.clone()),
            Err(e) => failed.push(Failed { server_id: r.id.clone(), name: r.name.clone(), error: format!("{e:#}") }),
        }
    }
    good
}

/// The job: every server of the old key goes over to this one, and then the old key goes.
pub async fn rotate(app: &App, key_id: &str) -> anyhow::Result<()> {
    let Some(to) = Key::find(app, key_id).await? else { return Ok(()) };
    let Some(Json(mut r)) = to.rotation.clone() else { return Ok(()) };
    let from = Key::find(app, &r.from_id).await?;
    let on_old = async || Row::of_key(&app.db, &r.from_id).await;
    let waiting = if from.is_some() { on_old().await? } else { Vec::new() };
    let mut cleanup = r.cleanup.clone();
    if r.remove_old {
        cleanup.extend(waiting.iter().map(|s| s.id.clone()));
    }
    let save = async |r: Option<&Rotation>| sqlx::query("update private_key set rotation = $2 where id = $1").bind(key_id).bind(r.map(Json)).execute(&app.db).await;
    // Saved before anything changes: one that is cut off still knows where the old key is.
    save(Some(&Rotation { cleanup: cleanup.clone(), failed: Vec::new(), ..r.clone() })).await?;
    let mut failed = Vec::new();
    if let Some(from) = &from {
        each(waiting.iter(), &mut failed, async |row| switch(app, row, from, &to).await).await;
    }
    if !cleanup.is_empty() {
        let mut rows = Vec::new();
        for id in &cleanup {
            rows.extend(Row::find(&app.db, id).await?);
        }
        // One that is gone, or got another key by hand, is not ours to change.
        let has = |row: &Row, key: &str| row.private_key_id.as_deref() == Some(key);
        cleanup.retain(|id| rows.iter().any(|row| row.id == *id && (has(row, key_id) || has(row, &r.from_id))));
        let still: HashMap<_, String> = on_old().await?.into_iter().map(|s| (account(&s), s.name)).collect();
        let done = each(rows.iter().filter(|row| has(row, key_id)), &mut failed, async |row| {
            if let Some(other) = still.get(&account(row)) {
                bail!("Uses the new key. The old one stays until {other}, the same machine, has moved too.");
            }
            retire(app, row, &r.from_public_key, from.as_ref(), &to).await
        })
        .await;
        cleanup.retain(|id| !done.contains(id));
    }
    if !failed.is_empty() {
        failed.sort_by(|a, b| a.name.cmp(&b.name));
        (r.cleanup, r.failed) = (cleanup, failed);
        save(Some(&r)).await?;
        return Ok(());
    }
    save(None).await?;
    // It stays when a server got it meanwhile, or when it is to stay good.
    if r.remove_old {
        sqlx::query("delete from private_key where id = $1 and not exists (select 1 from server where private_key_id = $1)").bind(&r.from_id).execute(&app.db).await?;
    }
    Ok(())
}

/// The job did not come to its end.
pub async fn fail(app: &App, key_id: &str, why: &str) -> sqlx::Result<()> {
    sqlx::query("update private_key set rotation = rotation || jsonb_build_object('error', $2::text) where id = $1 and rotation is not null")
        .bind(key_id)
        .bind(why)
        .execute(&app.db)
        .await
        .map(drop)
}

/// Whether a key is being put on the servers now.
pub async fn is_running(app: &App, key_id: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("select exists (select 1 from job where type = 'ssh-key.rotate' and status in ('pending', 'running') and payload->>'keyId' = $1)")
        .bind(key_id)
        .fetch_one(&app.db)
        .await
}

pub async fn queue(app: &App, key_id: &str) -> sqlx::Result<()> {
    enqueue(&app.db, Job { kind: "ssh-key.rotate", payload: serde_json::json!({ "keyId": key_id }), key: Some(&format!("ssh-key:{key_id}")), ..Job::default() }).await.map(drop)
}
