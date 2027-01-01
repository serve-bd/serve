//! Files that the browser saves, and backups that it sends.

use axum::{
    Json,
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bollard::query_parameters::DownloadFromContainerOptionsBuilder;
use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::FromRow;
use tokio_util::io::ReaderStream;
use url::form_urlencoded;

use super::{Query, refused, service};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    api::{custom, iso, iso_opt},
    backups::{self, Backup, import::Upload, storage::Storage},
    common::{
        error::{Error, Result},
        settings,
    },
    databases::own_tls,
    docker,
    files::http::attachment,
    instance,
};

/* Backups */

#[derive(Deserialize)]
pub struct Of {
    target: Option<String>,
}

/// Those of a database, or of one part of a stack.
pub async fn backups(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<Of>) -> Result<Json<Value>> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: String,
        service_id: String,
        target: Option<String>,
        trigger: String,
        status: String,
        databases: Option<Value>,
        filename: Option<String>,
        size: Option<i64>,
        checksum: Option<String>,
        destination: Option<String>,
        copies: Option<Value>,
        s3_status: Option<String>,
        error: Option<String>,
        log: String,
        restore_status: Option<String>,
        #[serde(serialize_with = "iso_opt")]
        restored_at: Option<DateTime<Utc>>,
        restore_stopped: Option<Vec<String>>,
        verify_status: Option<String>,
        #[serde(serialize_with = "iso_opt")]
        verified_at: Option<DateTime<Utc>>,
        verify_detail: Option<Value>,
        verify_error: Option<String>,
        encrypted: bool,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        #[serde(serialize_with = "iso_opt")]
        finished_at: Option<DateTime<Utc>>,
        #[sqlx(skip)]
        local: bool,
    }
    let s = service(&app, &me, &id, Some(Permission::DatabasesBackups)).await?;
    let mut rows: Vec<Row> = sqlx::query_as(
        "select *, to_jsonb(verify_detail) as verify_detail, coalesce(key_hint, '') <> '' as encrypted from backup
         where service_id = $1 and target is not distinct from $2 order by created_at desc limit 100",
    )
    .bind(&s.id)
    .bind(q.target.filter(|t| !t.is_empty()))
    .fetch_all(&app.db)
    .await?;
    for r in &mut rows {
        r.local = r.filename.as_ref().is_some_and(|f| backups::file_of(&r.service_id, f).exists());
    }
    Ok(Json(json!({ "backups": rows })))
}

pub async fn backup(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Response> {
    me.need(Permission::DatabasesBackups)?;
    let gone = || refused(404, "Not found");
    let Some(mut b) = Backup::load(&app.db, &id).await? else { return Ok(gone()) };
    if service(&app, &me, &b.service_id, None).await.is_err() {
        return Ok(gone());
    }
    // One that is still written is not whole. A file that someone sent is, once its size is known.
    if b.status == "running" && !(b.trigger == "import" && b.size.is_some()) {
        return Ok(gone());
    }
    b.status = "success".into();
    custom::backup_file(&app, &b).await
}

/// Takes a dump and leaves the restore to the worker. What is imported goes over live data: for admins.
pub async fn import(State(app): State<Shared>, me: Member, Path(id): Path<String>, req: Request) -> Result<Response> {
    let s = service(&app, &me, &id, Some(Permission::DatabasesBackups)).await?;
    if !me.is_admin {
        return Ok(refused(403, "Only organization admins can import backups."));
    }
    let (parts, body) = req.into_parts();
    let q: Vec<(String, String)> = form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes()).into_owned().collect();
    let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
    let header = |k: &str| parts.headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let upload = Upload {
        service: &s,
        target: get("target"),
        filename: get("filename").unwrap_or_default(),
        declared: header("content-length").and_then(|v| v.parse().ok()),
        backup_first: get("backupFirst").as_deref() == Some("1"),
        receive_only: get("restore").as_deref() == Some("0"),
        into_database: get("database"),
        users: get("users").as_deref() == Some("1"),
        // In a header: addresses stay in logs.
        passphrase: header("x-backup-passphrase"),
        user_id: &me.user.id,
    };
    Ok(match backups::import::receive(&app, body, upload).await {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err((status, why)) => (status, Json(json!({ "error": why }))).into_response(),
    })
}

/// A backup of Serve itself, for admins of the Root organization.
pub async fn instance_backup(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Response> {
    let gone = || refused(404, "Not found");
    if !me.is_instance_admin {
        return Ok(gone());
    }
    let Some(b) = instance::backups::find(&app, &id).await?.filter(|b| b["status"] == "success") else { return Ok(gone()) };
    let Some(name) = b["filename"].as_str().filter(|n| !n.is_empty()) else { return Ok(gone()) };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(if name.ends_with(".enc") { "application/octet-stream" } else { "application/gzip" }));
    headers.insert(header::CONTENT_DISPOSITION, attachment(name));
    let (body, size) = if let Ok(f) = tokio::fs::File::open(instance::backups::file(name)).await {
        let size = f.metadata().await.ok().map(|m| m.len());
        (Body::from_stream(ReaderStream::new(f)), size)
    } else {
        let usual = settings::text(&app.db, "instanceBackupS3DestinationId").await?;
        let at = b["s3DestinationId"].as_str().map(str::to_owned).or(usual);
        let found = async {
            let storage = Storage::load(&app, at.as_deref()?).await.ok()??;
            storage.open(b["s3Key"].as_str()?).await.ok()?
        };
        let Some(found) = found.await else { return Ok(refused(404, "The backup file is no longer stored.")) };
        (Body::from_stream(ReaderStream::new(found.body)), found.size)
    };
    if let Some(size) = size {
        headers.insert(header::CONTENT_LENGTH, size.into());
    }
    Ok((headers, body).into_response())
}

/* Of a service */

/// The certificate that clients check a database's own one with.
pub async fn authority(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Response> {
    let s = service(&app, &me, &id, None).await?;
    let found = async { own_tls::authority(&*app.machine(&s.server_id).await?, &s.id).await };
    let Some(text) = found.await.ok().flatten() else {
        return Ok((StatusCode::NOT_FOUND, "TLS has not been set up for this database yet. Turn it on and apply.").into_response());
    };
    let name = attachment(&format!("{}-ca.crt", s.slug));
    Ok(([(header::CONTENT_TYPE, HeaderValue::from_static("application/x-pem-file")), (header::CONTENT_DISPOSITION, name)], text).into_response())
}

#[derive(Deserialize)]
pub struct Mount {
    path: Option<String>,
    /// A service of a stack.
    container: Option<String>,
}

/// A path without dots and double slashes, so that it cannot lead out of a mount.
fn plain(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => drop(parts.pop()),
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// What is in a volume of a running container, as a .tar.
pub async fn volume(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<Mount>) -> Result<Response> {
    let say = |status: StatusCode, why: &str| Ok((status, why.to_owned()).into_response());
    if !me.can(Permission::ServicesManage) || !me.can(Permission::VariablesViewSecrets) {
        return say(StatusCode::FORBIDDEN, "Your role cannot download volume data.");
    }
    let s = service(&app, &me, &id, None).await?;
    // With folders of the host it would read the host's own files.
    if s.has_host_access() && !me.is_instance_admin {
        return say(StatusCode::FORBIDDEN, "This service has host-level access: only admins of the Root organization can download its files.");
    }
    let asked = q.path.unwrap_or_default();
    if !asked.starts_with('/') || asked.contains('\0') {
        return say(StatusCode::BAD_REQUEST, "Choose a mount path.");
    }
    let m = app.machine(&s.server_id).await?;
    let running = docker::of_service(&m.docker, &s.id, false).await.map_err(|e| Error::Status(StatusCode::BAD_GATEWAY, docker::reason(&e)))?;
    let fits = |c: &bollard::models::ContainerSummary| {
        q.container.as_deref().filter(|n| !n.is_empty()).is_none_or(|n| c.labels.as_ref().and_then(|l| l.get("com.docker.compose.service")).is_some_and(|x| x == n))
    };
    let Some(c) = running.into_iter().find(fits) else {
        return say(StatusCode::CONFLICT, "Start the service first: the archive is read from its running container.");
    };
    // Only its volumes and mounts: its other files are the console's.
    let wanted = plain(&asked);
    let inside = |at: &str| wanted == at || wanted.starts_with(&format!("{}/", at.trim_end_matches('/')));
    if !c.mounts.iter().flatten().filter_map(|x| x.destination.as_deref()).any(inside) {
        return say(StatusCode::BAD_REQUEST, "Choose one of the service's volumes or mounts.");
    }
    let options = DownloadFromContainerOptionsBuilder::default().path(&wanted).build();
    let mut all = Box::pin(m.docker.download_from_container(c.id.as_deref().unwrap_or_default(), Some(options)));
    // The first part tells whether it can be read.
    let first = match all.try_next().await {
        Ok(first) => first,
        Err(e) => return say(StatusCode::NOT_FOUND, &format!("Could not read {asked}: {}", docker::reason(&e))),
    };
    let safe: String = asked.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '-' }).collect();
    let name = attachment(&format!("{}{safe}-{}.tar", s.slug, Utc::now().format("%Y-%m-%d")));
    let body = futures_util::stream::iter(first.map(Ok)).chain_all(all);
    Ok(([(header::CONTENT_TYPE, HeaderValue::from_static("application/x-tar")), (header::CONTENT_DISPOSITION, name)], Body::from_stream(body)).into_response())
}

/// `StreamExt::chain`, without its name next to that of `TryStreamExt`.
trait ChainAll: futures_util::Stream + Sized {
    fn chain_all<S: futures_util::Stream<Item = Self::Item>>(self, next: S) -> futures_util::stream::Chain<Self, S> {
        futures_util::StreamExt::chain(self, next)
    }
}
impl<T: futures_util::Stream> ChainAll for T {}

/* Pictures of the brand */

#[derive(Deserialize)]
pub struct Version {
    v: Option<String>,
}

/// For everyone: the sign-in page shows the logo.
pub async fn branding(State(app): State<Shared>, Path(asset): Path<String>, Query(q): Query<Version>, asked: HeaderMap) -> Result<Response> {
    let kind = match asset.as_str() {
        "logo" => "logo",
        "logo-dark" => "logoDark",
        "favicon" => "favicon",
        _ => return Ok(StatusCode::NOT_FOUND.into_response()),
    };
    let read = async |kind: &str| settings::get(&app.db, &format!("brandAsset:{kind}")).await;
    let mut found = read(kind).await?;
    // Without its own icon the logo is the icon.
    if found.is_none() && kind == "favicon" {
        found = read("logo").await?;
    }
    let Some(a) = found else {
        return Ok(match kind {
            "favicon" => Redirect::temporary("/favicon.ico").into_response(),
            _ => (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response(),
        });
    };
    let text = |k: &str| a[k].as_str().unwrap_or_default();
    let tag = format!("\"{}\"", text("hash"));
    let fixed = q.v.as_deref() == Some(text("hash"));
    let mut headers = HeaderMap::new();
    let mut set = |k: header::HeaderName, v: &str| {
        if let Ok(v) = HeaderValue::from_str(v) {
            headers.insert(k, v);
        }
    };
    set(header::CONTENT_TYPE, text("mime"));
    set(header::ETAG, &tag);
    // An address with the mark of the picture never shows another one.
    set(header::CACHE_CONTROL, if fixed { "public, max-age=31536000, immutable" } else { "public, max-age=300, must-revalidate" });
    set(header::HeaderName::from_static("cross-origin-resource-policy"), "same-origin");
    if text("mime") == "image/svg+xml" {
        // Opened on its own an SVG could run scripts.
        set(header::HeaderName::from_static("content-security-policy"), "default-src 'none'; style-src 'unsafe-inline'; sandbox");
    }
    if asked.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(&tag) {
        return Ok((StatusCode::NOT_MODIFIED, headers).into_response());
    }
    Ok((headers, STANDARD.decode(text("data")).unwrap_or_default()).into_response())
}

#[cfg(test)]
mod tests {
    #[test]
    fn paths() {
        assert_eq!((super::plain("/data/../etc//x/."), super::plain("/../..")), ("/etc/x".to_owned(), "/".to_owned()));
    }
}
