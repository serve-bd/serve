//! Project folders that the CLI sends, kept as.tar.gz under uploads/<service>/. A deployment points at its archive,
//! and a redeploy builds it again.

use std::{
    collections::HashSet,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use anyhow::Context;
use axum::{body::Body, http::StatusCode};
use futures_util::StreamExt;
use serde_json::Value;
use sqlx::PgPool;
use tokio::{fs, io::AsyncWriteExt};

use super::{archive, volumes::no_room};
use crate::instance::data_dir;

/// The files of this many newest uploads stay. A rollback uses the image, and not the files.
const KEPT: i64 = 5;
/// The disk is looked at each time this much came.
const LOOK: u64 = 64 << 20;

pub type Refused = (StatusCode, String);

pub struct Stored {
    /// Under uploads/: <service>/<deployment>.tar.gz.
    pub archive: String,
    pub size: u64,
    pub files: u64,
}

fn folder() -> PathBuf {
    data_dir().join("uploads")
}

fn no_end(e: anyhow::Error) -> Refused {
    let full = e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::StorageFull));
    if full {
        return (StatusCode::INSUFFICIENT_STORAGE, "Not enough disk space on the Serve server: the disk filled up during the upload.".into());
    }
    (StatusCode::BAD_REQUEST, format!("The upload did not finish: {e:#}"))
}

/// Writes an archive to the disk as it comes, and checks that each entry stays inside its folder.
pub async fn receive(service_id: &str, deployment_id: &str, body: Body, declared: u64) -> Result<Stored, Refused> {
    let full = |why: String| (StatusCode::INSUFFICIENT_STORAGE, why);
    let dir = folder().join(service_id);
    fs::create_dir_all(&dir).await.map_err(|e| no_end(e.into()))?;
    if let Some(why) = no_room(&dir, declared) {
        return Err(full(why));
    }
    let archive = format!("{service_id}/{deployment_id}.tar.gz");
    let (file, part) = (folder().join(&archive), folder().join(format!("{archive}.part")));
    let work = async {
        let mut to = fs::File::create_new(&part).await.map_err(|e| no_end(e.into()))?;
        let (mut size, mut looked) = (0, 0);
        let mut parts = body.into_data_stream();
        while let Some(p) = tokio::time::timeout(Duration::from_secs(120), parts.next()).await.context("Nothing came any more.").map_err(no_end)? {
            let p = p.map_err(|e| no_end(e.into()))?;
            size += p.len() as u64;
            if size - looked >= LOOK {
                looked = size;
                if let Some(why) = no_room(&dir, 0) {
                    return Err(full(why));
                }
            }
            to.write_all(&p).await.map_err(|e| no_end(e.into()))?;
        }
        to.flush().await.map_err(|e| no_end(e.into()))?;
        if size == 0 {
            return Err((StatusCode::BAD_REQUEST, "The upload is empty.".into()));
        }
        let found = archive::check(&part).await.map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
        fs::rename(&part, &file).await.map_err(|e| no_end(e.into()))?;
        Ok(Stored { archive: archive.clone(), size, files: found.files })
    };
    // A file of a sender who went away is left to `prune`.
    let done = work.await;
    if done.is_err() {
        let _ = fs::remove_file(&part).await;
    }
    done
}

/// Removes one that no deployment was made for.
pub async fn discard(s: &Stored) {
    let _ = fs::remove_file(folder().join(&s.archive)).await;
}

/// Removes archives that no recent deployment needs.
pub async fn prune(db: &PgPool, service_id: &str) -> anyhow::Result<()> {
    let used: Vec<Option<String>> = sqlx::query_scalar(
        "(select upload->>'archive' from deployment where service_id = $1 and upload is not null order by created_at desc limit $2)
         union all select upload->>'archive' from deployment where service_id = $1 and upload is not null and status in ('queued', 'waiting', 'building', 'deploying')",
    )
    .bind(service_id)
    .bind(KEPT)
    .fetch_all(db)
    .await?;
    // Files for a stack's run wait there for the service's turn.
    let runs: Vec<Value> = sqlx::query_scalar("select steps from stack_run where status = 'running'").fetch_all(db).await?;
    let waiting = runs.iter().filter_map(Value::as_array).flatten().filter(|s| s["serviceId"] == service_id).filter_map(|s| s["upload"]["archive"].as_str().map(str::to_owned));
    let keep: HashSet<String> = used.into_iter().flatten().chain(waiting).filter_map(|a| a.rsplit('/').next().map(str::to_owned)).collect();
    let Ok(mut all) = fs::read_dir(folder().join(service_id)).await else { return Ok(()) };
    while let Some(f) = all.next_entry().await? {
        let name = f.file_name().to_string_lossy().into_owned();
        let Ok(at) = f.metadata().await.and_then(|m| m.modified()) else { continue };
        let age = SystemTime::now().duration_since(at).unwrap_or_default();
        // A new one may have its deployment on the way, and one that still comes in can take long.
        let least = if name.ends_with(".part") { 86_400 } else { 600 };
        if !keep.contains(&name) && age.as_secs() >= least {
            let _ = fs::remove_file(f.path()).await;
        }
    }
    Ok(())
}
