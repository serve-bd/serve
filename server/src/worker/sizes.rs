//! How much room volumes take, and whether an organization is at one of its limits.

use std::{collections::HashMap, time::Duration};

use anyhow::{anyhow, bail};
use serde_json::Value;

use crate::{
    App, Shared,
    access::limits::{LIMITS, note_reached},
    dashboard::organization::{effective_limits, organization_usage},
    machine::Machine,
};

/// A server that does not answer in this time is left out of a round.
const MOST: Duration = Duration::from_secs(300);

/// Measures each volume, for the canvas and the limits. Servers are asked side by side; one that fails keeps its last sizes.
pub async fn volumes(app: &Shared) -> anyhow::Result<()> {
    let servers: Vec<(String, String)> = sqlx::query_as("select id, name from server where is_local or status = 'ready'").fetch_all(&app.db).await?;
    let each = servers.iter().map(async |(id, name)| {
        let work = async { measure(app, &*app.machine(id).await?).await };
        let done = tokio::time::timeout(MOST, work).await.unwrap_or_else(|_| Err(anyhow!("No answer in time")));
        done.err().map(|e| format!("{name}: {e:#}"))
    });
    let failed: Vec<String> = futures_util::future::join_all(each).await.into_iter().flatten().collect();
    if failed.is_empty() { Ok(()) } else { bail!(failed.join("; ")) }
}

async fn measure(app: &App, m: &Machine) -> anyhow::Result<()> {
    let all = m.volume_sizes().await?;
    for v in &all {
        // -1 or nothing: Docker did not measure it, and its last size stays.
        let Some(size) = v.usage_data.as_ref().map(|u| u.size).filter(|s| *s >= 0) else { continue };
        sqlx::query(
            "insert into volume_size (server_id, name, compose_project, bytes, checked_at) values ($1, $2, $3, $4, now())
             on conflict (server_id, name) do update set bytes = excluded.bytes, compose_project = excluded.compose_project, checked_at = excluded.checked_at",
        )
        .bind(&m.row.id)
        .bind(&v.name)
        .bind(v.labels.get("com.docker.compose.project"))
        .bind(size)
        .execute(&app.db)
        .await?;
    }
    // Volumes that are no longer there.
    let names: Vec<&String> = all.iter().map(|v| &v.name).collect();
    sqlx::query("delete from volume_size where server_id = $1 and name <> all($2)").bind(&m.row.id).bind(names).execute(&app.db).await?;
    Ok(())
}

/// The service that a volume belongs to: those of a stack carry its project (the slug), the others are named
/// serve-<slug>-<source>. The longest slug wins: "serve-api-v2-data" is of "api-v2", and not of "api".
fn owner<'a>(name: &str, project: Option<&str>, services: &'a [(String, String)]) -> Option<&'a str> {
    let found = match project {
        Some(p) => services.iter().find(|s| s.0 == p),
        None => services.iter().filter(|s| name.strip_prefix("serve-").and_then(|n| n.strip_prefix(&s.0)).is_some_and(|n| n.starts_with('-'))).max_by_key(|s| s.0.len()),
    };
    found.map(|s| s.1.as_str())
}

/// Adds up the sizes for each organization. It asks no server, so a slow one cannot hold it up.
pub async fn organizations(app: &Shared) -> anyhow::Result<()> {
    let services: Vec<(String, String)> = sqlx::query_as("select s.slug, p.organization_id from service s join project p on p.id = s.project_id").fetch_all(&app.db).await?;
    let volumes: Vec<(String, Option<String>, i64)> = sqlx::query_as("select name, compose_project, bytes from volume_size").fetch_all(&app.db).await?;
    let mut totals: HashMap<&str, i64> = services.iter().map(|s| (s.1.as_str(), 0)).collect();
    for (name, project, bytes) in &volumes {
        if let Some(o) = owner(name, project.as_deref(), &services) {
            *totals.entry(o).or_default() += bytes;
        }
    }
    let (ids, bytes): (Vec<&str>, Vec<i64>) = totals.into_iter().unzip();
    sqlx::query(
        "insert into organization_limit (organization_id, disk_bytes, disk_measured_at) select id, bytes, now() from unnest($1::text[], $2::bigint[]) t(id, bytes)
         on conflict (organization_id) do update set disk_bytes = excluded.disk_bytes, disk_measured_at = excluded.disk_measured_at",
    )
    .bind(&ids)
    .bind(bytes)
    .execute(&app.db)
    .await?;
    // One with no services left uses no disk: its last size must not keep the limit full.
    sqlx::query("update organization_limit set disk_bytes = 0, disk_measured_at = now() where disk_bytes > 0 and organization_id <> all($1)").bind(ids).execute(&app.db).await?;
    Ok(())
}

/// Tells an organization once when it is at a limit, and again when that happens after there was room.
pub async fn limits(app: &Shared) -> anyhow::Result<()> {
    let all: Vec<String> = sqlx::query_scalar("select id from organization").fetch_all(&app.db).await?;
    for id in all {
        let (limits, _) = effective_limits(&app.db, &id).await?;
        if limits.as_object().is_none_or(serde_json::Map::is_empty) {
            continue;
        }
        let usage = organization_usage(&app.db, &id, &limits).await?;
        let number = |v: &Value, key: &str| v[key].as_f64();
        let full: Vec<&str> = LIMITS
            .iter()
            .map(|l| l.0)
            .filter(|key| *key != "concurrentBuilds" && number(&limits, key).is_some_and(|most| most <= 0.0 || number(&usage, key).unwrap_or(0.0) >= most))
            .collect();
        for key in &full {
            note_reached(app, &id, key, number(&usage, key).unwrap_or(0.0), number(&limits, key).unwrap_or(0.0)).await;
        }
        // There is room again: the next time is told too.
        sqlx::query("update organization_limit set notified = array(select k from unnest(notified) k where k = any($2)) where organization_id = $1 and not notified <@ $2")
            .bind(&id)
            .bind(&full)
            .execute(&app.db)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::owner;

    #[test]
    fn whose_volume() {
        let all = [("api".to_owned(), "a".to_owned()), ("api-v2".to_owned(), "b".to_owned()), ("stack".to_owned(), "c".to_owned())];
        assert_eq!((owner("serve-api-v2-data", None, &all), owner("serve-api-data", None, &all), owner("x_data", Some("stack"), &all)), (Some("b"), Some("a"), Some("c")));
        assert_eq!((owner("serve-apix-data", None, &all), owner("serve-api-data", Some("other"), &all)), (None, None));
    }
}
