//! Changing a server to another proxy, and the history of its settings.

use std::time::Duration;

use anyhow::bail;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::{Kind, State, apply, render};
use crate::{
    App,
    common::{crypto::sha256_hex, ids::new_id},
    docker,
    machine::Machine,
};

/// Changes kept for each server.
const KEEP: i64 = 50;
/// The end of the log of a switch that is kept, in bytes.
const LOG: usize = 20_000;

/// What the page shows while a server changes to another proxy.
struct Progress<'a> {
    db: &'a PgPool,
    server_id: &'a str,
    saved: Value,
    log: String,
}

impl Progress<'_> {
    async fn save(&mut self) {
        let mut from = self.log.len().saturating_sub(LOG);
        while !self.log.is_char_boundary(from) {
            from += 1;
        }
        self.saved["log"] = json!(self.log[from..]);
        let done = sqlx::query("update server set proxy_switch = $2 where id = $1").bind(self.server_id).bind(&self.saved).execute(self.db).await;
        if let Err(e) = done {
            tracing::warn!("The progress of the proxy switch on {} was not saved: {e}", self.server_id);
        }
    }

    async fn say(&mut self, line: impl AsRef<str>) {
        self.log += line.as_ref();
        self.log.push('\n');
        self.save().await;
    }
}

/// Replaces a server's proxy by another kind. Everything that can be made before is, so sites are away for a
/// few seconds only. When the new one fails, the old one comes back.
pub async fn switch(app: &App, id: &str, to: Kind) -> anyhow::Result<()> {
    let m = app.machine(id).await?;
    let before = apply::state(app, &m).await?;
    let saved = json!({ "state": "running", "from": before.kind.id(), "to": to.id(), "startedAt": crate::instance::now_iso(), "log": "" });
    let mut p = Progress { db: &app.db, server_id: id, saved, log: String::new() };
    p.save().await;
    let mut replaced = false;
    let done = change(app, &m, &before, to, &mut p, &mut replaced).await;
    if let Err(e) = &done {
        let message = apply::explain(e);
        p.saved["state"] = json!("failed");
        p.saved["error"] = json!(message);
        p.say(format!("==> Failed: {message}")).await;
        if replaced {
            p.say(format!("==> Restoring {}", before.kind.label())).await;
            match restore(app, &m, before.kind).await {
                Ok(()) => p.say(format!("{} restored", before.kind.label())).await,
                Err(e) => p.say(format!("Restore failed: {}. Use Rebuild on the Proxy page.", apply::explain(&e))).await,
            }
        }
    } else {
        p.saved["state"] = json!("success");
        p.say("==> Done").await;
    }
    p.saved["finishedAt"] = json!(crate::instance::now_iso());
    p.save().await;
    done
}

async fn set_kind(app: &App, id: &str, kind: Kind) -> sqlx::Result<()> {
    sqlx::query("update server set proxy_kind = $2 where id = $1").bind(id).bind(kind.id()).execute(&app.db).await.map(drop)
}

async fn change(app: &App, m: &Machine, before: &State, to: Kind, p: &mut Progress<'_>, replaced: &mut bool) -> anyhow::Result<()> {
    let (id, name) = (&m.row.id, to.label());
    if before.kind == to {
        p.say(format!("{name} is already running; rebuilding its configuration.")).await;
        return apply::sync_server(app, id).await;
    }
    p.say(format!("==> Switching from {} to {name}", before.kind.label())).await;
    let mut images = Vec::new();
    if to != Kind::None {
        images.push(before.config[to.id()]["container"]["image"].as_str().filter(|i| !i.is_empty()).map_or_else(|| apply::image(to), str::to_owned));
    }
    if to == Kind::Traefik {
        images.push(apply::image(Kind::Nginx));
    }
    for image in images {
        if !docker::image_exists(&m.docker, &image).await? {
            p.say(format!("Pulling {image}")).await;
            docker::pull(&m.docker, &image, None, None, None).await?;
        }
    }
    if to == Kind::None {
        p.say("==> Removing the proxy container (domains stop answering)").await;
    } else {
        p.say("==> Writing the configuration for every site").await;
        apply::write_all(app, m, &before.as_kind(to)).await?;
        p.say("==> Replacing the proxy container (sites are unreachable for a few seconds)").await;
    }
    *replaced = true;
    apply::remove(m).await?;
    set_kind(app, id, to).await?;
    apply::ensure(app, m).await?;
    if to == Kind::None {
        p.say("No proxy runs on this server now. Use published ports or your own proxy.").await;
    } else if before.stopped {
        p.say(format!("The proxy is stopped, so {name} stays stopped. Start it on the Proxy page.")).await;
    } else {
        if !apply::wait_healthy(m, to, Duration::from_secs(20)).await {
            bail!("{name} did not start. See the proxy logs.");
        }
        p.say(format!("{name} is running")).await;
        p.say("==> Checking the configuration").await;
        apply::sync_server(app, id).await?;
        apply::reload_now(app, id).await?;
    }
    Ok(())
}

async fn restore(app: &App, m: &Machine, kind: Kind) -> anyhow::Result<()> {
    set_kind(app, &m.row.id, kind).await?;
    apply::remove(m).await?;
    apply::write_all(app, m, &apply::state(app, m).await?).await?;
    apply::ensure(app, m).await?;
    if render::container(m).await?.is_some() {
        apply::wait_healthy(m, kind, Duration::from_secs(20)).await;
    }
    apply::sync_server(app, &m.row.id).await
}

/* History */

/// A secret's stand-in: never the value, but another one when the value changed.
fn hidden(v: &mut Value) {
    if let Some(text) = v.as_str().filter(|t| !t.is_empty()) {
        *v = json!(format!("(hidden {})", &sha256_hex(text)[..6]));
    }
}

/// Without what is null or an empty list.
fn dropped(v: &Value) -> Option<Value> {
    match v {
        Value::Null => None,
        Value::Array(a) if a.is_empty() => None,
        Value::Array(a) => Some(a.iter().map(|v| dropped(v).unwrap_or_default()).collect()),
        Value::Object(o) => Some(Value::Object(o.iter().filter_map(|(k, v)| Some((k.clone(), dropped(v)?))).collect())),
        v => Some(v.clone()),
    }
}

/// The settings to compare or to show, without passwords and values of the environment.
pub fn shown(config: &Value) -> Value {
    let mut clean = config.clone();
    for kind in ["nginx", "caddy", "traefik"] {
        for e in clean.pointer_mut(&format!("/{kind}/container/env")).and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(v) = e.get_mut("value") {
                hidden(v);
            }
        }
    }
    if let Some(v) = clean.pointer_mut("/traefik/dashboard/passwordHash") {
        hidden(v);
    }
    dropped(&clean).unwrap_or_else(|| json!({}))
}

/// Remembers the settings from before a change. A save that changed nothing leaves no entry.
pub async fn remember(db: &PgPool, server_id: &str, before: &Value, after: &Value, note: &str, user_id: &str) -> sqlx::Result<()> {
    if shown(before) == shown(after) {
        return Ok(());
    }
    sqlx::query("insert into proxy_history (id, server_id, user_id, note, config) values ($1, $2, $3, $4, $5)")
        .bind(new_id())
        .bind(server_id)
        .bind(user_id)
        .bind(note)
        .bind(before)
        .execute(db)
        .await?;
    sqlx::query("delete from proxy_history where server_id = $1 and id not in (select id from proxy_history where server_id = $1 order by created_at desc limit $2)")
        .bind(server_id)
        .bind(KEEP)
        .execute(db)
        .await?;
    Ok(())
}

/// What is shown of two texts: lines that stay, came and went, and how many that stay are left out.
fn difference(before: &str, after: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let d = similar::TextDiff::from_lines(before, after);
    let groups = d.grouped_ops(3);
    let skip = |n: usize| (n > 0).then(|| json!({ "kind": "skip", "count": n }));
    let mut at = 0;
    for group in &groups {
        out.extend(skip(group.first().map_or(0, |o| o.old_range().start) - at));
        for op in group {
            at = op.old_range().end;
            out.extend(d.iter_changes(op).map(|c| {
                let kind = match c.tag() {
                    similar::ChangeTag::Equal => "same",
                    similar::ChangeTag::Delete => "remove",
                    similar::ChangeTag::Insert => "add",
                };
                json!({ "kind": kind, "text": c.value().trim_end_matches('\n') })
            }));
        }
    }
    out.extend(skip(before.lines().count() - at));
    out
}

/// The changes of a server's proxy settings, newest first, each with what it changed.
pub async fn changes(db: &PgPool, server_id: &str) -> anyhow::Result<Vec<Value>> {
    let text = |v: &Value| -> anyhow::Result<String> {
        let v = shown(v);
        Ok(if v.as_object().is_some_and(serde_json::Map::is_empty) { String::new() } else { crate::stacks::export::yaml(&v)? })
    };
    let (rows, now) = tokio::try_join!(
        sqlx::query_as::<_, (String, String, Option<String>, chrono::DateTime<chrono::Utc>, Value)>(
            "select h.id, h.note, u.name, h.created_at, h.config from proxy_history h left join \"user\" u on u.id = h.user_id where h.server_id = $1 order by h.created_at desc"
        )
        .bind(server_id)
        .fetch_all(db),
        sqlx::query_scalar::<_, Value>("select proxy_config from server where id = $1").bind(server_id).fetch_optional(db),
    )?;
    // Each holds the settings before it. Those after it are in the next newer one, or in use now.
    let mut after = text(&now.unwrap_or_default())?;
    let mut out = Vec::new();
    for (id, note, by, at, config) in rows {
        let before = text(&config)?;
        out.push(json!({ "id": id, "note": note, "by": by, "at": crate::status::iso(at), "diff": difference(&before, &after) }));
        after = before;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_hidden() {
        let config = json!({ "nginx": { "files": [], "gzipLevel": null, "container": { "env": [{ "name": "A", "value": "secret" }] } }, "traefik": { "dashboard": { "passwordHash": "x" } } });
        let text = shown(&config).to_string();
        assert!(!text.contains("secret") && !text.contains("\"x\"") && !text.contains("files") && !text.contains("gzipLevel"));
        let mut other = config.clone();
        other["nginx"]["container"]["env"][0]["value"] = json!("another");
        assert_ne!(shown(&config), shown(&other));
    }
}
