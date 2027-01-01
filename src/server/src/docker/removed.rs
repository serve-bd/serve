//! Docker deletes a container's logs with it. Serve keeps their end, so the output of the version a deploy replaced
//! can still be read.

use std::{collections::HashMap, time::Duration};

use bollard::{
    Docker,
    models::ContainerInspectResponse,
    query_parameters::{ListContainersOptionsBuilder, LogsOptionsBuilder, StopContainerOptionsBuilder},
};
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, future::join_all};
use sqlx::PgPool;
use tokio::{sync::oneshot, time::timeout};

use crate::{common::ids::new_id, docker};

const LINES: &str = "2000";
const MOST: usize = 512 * 1024;
/// Removed containers kept per service.
const KEPT: i64 = 50;

struct Info {
    container_id: String,
    service_id: String,
    deployment_id: Option<String>,
    name: String,
    image: String,
    /// None while it still ran when Serve removed it.
    exit_code: Option<i32>,
    oom_killed: bool,
    started_at: DateTime<Utc>,
}

/// What to remember of a container about to go; None for helpers and one-off commands.
fn describe(c: ContainerInspectResponse) -> Option<Info> {
    let config = c.config?;
    let labels = config.labels.unwrap_or_default();
    let kind = labels.get(docker::label::KIND).map_or("", String::as_str);
    let kept = matches!(kind, "app" | "database" | "pooler" | "compose") || kind.starts_with("replica");
    if !kept || labels.get("com.docker.compose.oneoff").is_some_and(|v| v == "True") {
        return None;
    }
    let state = c.state.unwrap_or_default();
    let started_at = state.started_at.as_deref().and_then(|t| t.parse::<DateTime<Utc>>().ok()).filter(|t| t.timestamp() > 0)?;
    let ended = state.running != Some(true) || state.restarting == Some(true);
    Some(Info {
        container_id: c.id?,
        service_id: labels.get(docker::label::SERVICE)?.clone(),
        deployment_id: labels.get(docker::label::DEPLOYMENT).cloned(),
        name: c.name.unwrap_or_default().trim_start_matches('/').to_owned(),
        image: config.image.unwrap_or_default(),
        exit_code: state.exit_code.filter(|_| ended).and_then(|c| i32::try_from(c).ok()),
        oom_killed: ended && state.oom_killed == Some(true),
        started_at,
    })
}

/// The end of a log that fits, from a whole line on. Postgres text holds no NUL.
fn trim(text: &[u8]) -> String {
    let clean = String::from_utf8_lossy(text).replace('\0', "");
    if clean.len() <= MOST {
        return clean;
    }
    let start = clean.len() - MOST;
    let start = clean.as_bytes()[start..].iter().position(|b| *b == b'\n').map_or(clean.ceil_char_boundary(start), |i| start + i + 1);
    clean[start..].to_owned()
}

async fn save(db: &PgPool, i: &Info, logs: &[u8]) -> sqlx::Result<()> {
    sqlx::query(
        "insert into removed_container (id, container_id, service_id, deployment_id, name, image, exit_code, oom_killed, started_at, logs)
         select $1, $2, id, $4, $5, $6, $7, $8, $9, $10 from service where id = $3 on conflict do nothing",
    )
    .bind(new_id())
    .bind(&i.container_id)
    .bind(&i.service_id)
    .bind(&i.deployment_id)
    .bind(&i.name)
    .bind(&i.image)
    .bind(i.exit_code)
    .bind(i.oom_killed)
    .bind(i.started_at)
    .bind(trim(logs))
    .execute(db)
    .await?;
    sqlx::query("delete from removed_container where service_id = $1 and id not in (select id from removed_container where service_id = $1 order by removed_at desc limit $2)")
        .bind(&i.service_id)
        .bind(KEPT)
        .execute(db)
        .await?;
    Ok(())
}

/// Containers of a service whose logs are kept, newest first.
pub async fn list(db: &PgPool, service_id: &str) -> sqlx::Result<Vec<serde_json::Value>> {
    type Row = (String, String, Option<String>, String, String, Option<i32>, bool, DateTime<Utc>, DateTime<Utc>);
    let rows: Vec<Row> = sqlx::query_as(
        "select id, container_id, deployment_id, name, image, exit_code, oom_killed, started_at, removed_at from removed_container where service_id = $1 order by removed_at desc",
    )
    .bind(service_id)
    .fetch_all(db)
    .await?;
    let iso = crate::status::iso;
    Ok(rows
        .into_iter()
        .map(|(id, container, deployment, name, image, code, oom, started, removed)| {
            serde_json::json!({
                "id": id, "containerId": container, "deploymentId": deployment, "name": name, "image": image, "exitCode": code, "oomKilled": oom, "startedAt": iso(started), "removedAt": iso(removed),
            })
        })
        .collect())
}

/// The lines of one, each with its time in front. None: they are kept no longer.
pub async fn logs(db: &PgPool, service_id: &str, id: &str) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("select logs from removed_container where id = $1 and service_id = $2").bind(id).bind(service_id).fetch_optional(db).await
}

/// A slow Docker does not hold up a deploy for old logs.
async fn within<T>(seconds: u64, work: impl Future<Output = Option<T>>) -> Option<T> {
    timeout(Duration::from_secs(seconds), work).await.ok().flatten()
}

async fn look(d: &Docker, container: &str) -> Option<Info> {
    describe(d.inspect_container(container, None).await.ok()?)
}

/// Reads a container's log until it ends or `stop` says so.
async fn read(d: &Docker, container: &str, follow: bool, stop: oneshot::Receiver<()>) -> Vec<u8> {
    let options = LogsOptionsBuilder::default().stdout(true).stderr(true).timestamps(true).tail(LINES).follow(follow).build();
    let mut parts = d.logs(container, Some(options)).take_until(stop);
    let mut text = Vec::new();
    while let Some(Ok(part)) = parts.next().await {
        text.extend_from_slice(&part.into_bytes());
        if text.len() > MOST * 4 {
            text.drain(..text.len() - MOST * 2);
        }
    }
    text
}

/// Stops a container, keeps the end of its log and removes it. One that is gone is fine.
pub async fn remove(db: &PgPool, d: &Docker, container: &str, stop_seconds: i32) -> anyhow::Result<()> {
    // Afterwards every exit code is the stop's own.
    let info = within(5, look(d, container)).await;
    if stop_seconds > 0 {
        let _ = d.stop_container(container, Some(StopContainerOptionsBuilder::default().t(stop_seconds).build())).await;
    }
    let (_stop, stopped) = oneshot::channel();
    let logs = if info.is_some() { within(10, async { Some(read(d, container, false, stopped).await) }).await } else { None };
    docker::remove_now(d, container).await?;
    if let (Some(info), Some(logs)) = (info, logs)
        && let Err(e) = save(db, &info, &logs).await
    {
        tracing::warn!("The logs of {container} were not kept: {e}");
    }
    Ok(())
}

/// Runs something that may remove containers of a stack: compose does that itself, so their logs are
/// followed meanwhile and those of the containers that are gone afterwards are kept.
pub async fn keeping_logs<T>(db: &PgPool, d: &Docker, project: &str, work: impl Future<Output = T>) -> T {
    let filters = HashMap::from([("label", vec![format!("com.docker.compose.project={project}")])]);
    let followed = within(10, async {
        let list = d.list_containers(Some(ListContainersOptionsBuilder::default().all(true).filters(&filters).build())).await.ok()?;
        let ids: Vec<String> = list.into_iter().filter_map(|c| c.id).collect();
        let all = join_all(ids.iter().map(|id| look(d, id))).await;
        Some(
            all.into_iter()
                .flatten()
                .map(|info| {
                    let (stop, stopped) = oneshot::channel();
                    let (d, id) = (d.clone(), info.container_id.clone());
                    (info, stop, tokio::spawn(async move { read(&d, &id, true, stopped).await }))
                })
                .collect::<Vec<_>>(),
        )
    })
    .await
    .unwrap_or_default();
    let out = work.await;
    for (info, stop, mut logs) in followed {
        let gone = matches!(d.inspect_container(&info.container_id, None).await, Err(e) if docker::status(&e) == Some(404));
        if !gone {
            logs.abort();
            continue;
        }
        let text = match timeout(Duration::from_secs(2), &mut logs).await {
            Ok(text) => text.ok(),
            Err(_) => {
                let _ = stop.send(());
                logs.await.ok()
            }
        };
        if let Some(text) = text
            && let Err(e) = save(db, &info, &text).await
        {
            tracing::warn!("The logs of {} were not kept: {e}", info.name);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_logs_start_at_a_line() {
        assert_eq!(trim(b"a\0b\n"), "ab\n");
        let long = trim(&[vec![b'x'; 10], b"\n".to_vec(), "ü".repeat(MOST / 2 - 1).into_bytes()].concat());
        assert!(long.starts_with('ü') && long.len() == MOST - 2);
        assert!(trim("ü".repeat(MOST).as_bytes()).starts_with('ü'));
    }
}
