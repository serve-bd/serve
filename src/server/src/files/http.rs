//! Requests for files, of the dashboard and the API.

use axum::{
    body::{Body, Bytes, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{TryStreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio_util::io::StreamReader;
use url::form_urlencoded;

use super::{Failed, MOST_TEXT, Result, Target, clean, of_server, of_service, why};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    common::{error::Error, sse},
    dashboard::Service,
    machine::{Process, Reader},
};

impl IntoResponse for Failed {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, axum::Json(json!({ "error": self.message }))).into_response()
    }
}

/// Content-Disposition for any name.
pub fn attachment(name: &str) -> HeaderValue {
    let plain: String = name.chars().map(|c| if matches!(c, ' '..='~') && !matches!(c, '"' | '\\') { c } else { '_' }).collect();
    HeaderValue::from_str(&format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{}", crate::common::net::component(name))).unwrap_or(HeaderValue::from_static("attachment"))
}

/// A body as something to read.
pub fn reader(body: Body) -> Reader {
    Box::new(StreamReader::new(body.into_data_stream().map_err(std::io::Error::other)))
}

/// What a process writes, and an error at the end when it did not work: then the download breaks, and is not taken for a
/// whole one. The process is stopped when nobody reads.
pub fn output(p: Process) -> Body {
    sse::body(stream::try_unfold(Some(p), async |p| {
        let Some(mut p) = p else { return Ok(None) };
        let mut buffer = vec![0; 64 * 1024];
        let n = p.stdout.read(&mut buffer).await?;
        if n > 0 {
            buffer.truncate(n);
            return Ok(Some((Bytes::from(buffer), Some(p))));
        }
        let mut err = Vec::new();
        let _ = (&mut p.stderr).take(8000).read_to_end(&mut err).await;
        match p.wait().await {
            0 => Ok(None),
            code => Err(std::io::Error::other(why(code, &err).message)),
        }
    }))
}

pub async fn listed(t: &Target, path: &str) -> Result<Value> {
    let ((path, entries), mounts) = tokio::try_join!(t.list(path), async { Ok(t.mounts().await) })?;
    Ok(json!({ "path": path, "entries": entries, "mounts": mounts }))
}

pub async fn download(t: &Target, path: &str, names: &[String]) -> Result<Response> {
    let (s, name, p) = t.download(path, names).await?;
    let what = if names.is_empty() { s.path.clone() } else { format!("{} items of {}", names.len(), s.path) };
    t.log(format!("Downloaded {what} {}", t.where_)).await;
    let is_dir = s.r#type == "dir";
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(if is_dir { "application/gzip" } else { "application/octet-stream" }));
    headers.insert(header::CONTENT_DISPOSITION, attachment(&name));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(sse::NOW, HeaderValue::from_static("no"));
    // Files of /proc say 0 and have something all the same.
    if !is_dir && s.size > 0 {
        headers.insert(header::CONTENT_LENGTH, s.size.into());
    }
    Ok((headers, output(p)).into_response())
}

/// The body becomes the file, or, when `unpack`, is a .tar.gz for a folder.
pub async fn upload(t: &Target, path: &str, body: Body, replace: bool, unpack: bool) -> Result<Value> {
    let path = clean(path)?;
    if unpack {
        t.extract(path, reader(body), replace).await?;
        t.log(format!("Uploaded a folder into {path} {}", t.where_)).await;
    } else {
        t.upload(path, reader(body), replace).await?;
        t.log(format!("Uploaded {path} {}", t.where_)).await;
    }
    Ok(json!({ "path": path }))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Change {
    Save { path: String, content: String, hash: Option<String> },
    Mkdir { path: String },
    Move { from: String, to: String },
    Delete { path: String },
}

pub async fn change(t: &Target, c: Change) -> Result<Value> {
    let (said, answer) = match c {
        Change::Save { path, content, hash } => {
            if content.len() as u64 > MOST_TEXT {
                return Err(Failed::new(5, "The text is larger than 2 MB."));
            }
            let new = t.write_text(&path, &content, hash.as_deref()).await?;
            (format!("{} {path}", if hash.is_some() { "Edited" } else { "Created" }), json!({ "hash": new }))
        }
        Change::Mkdir { path } => {
            let path = t.make_dir(&path).await?;
            (format!("Created the folder {path}"), json!({ "path": path }))
        }
        Change::Move { from, to } => {
            let path = t.rename(&from, &to).await?;
            (format!("Moved {from} to {path}"), json!({ "path": path }))
        }
        Change::Delete { path } => {
            t.delete(&path).await?;
            (format!("Deleted {path}"), json!({ "ok": true }))
        }
    };
    t.log(format!("{said} {}", t.where_)).await;
    Ok(answer)
}

/* The dashboard's file manager */

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new().route("/api/servers/{id}/files", get(server).put(server).post(server)).route("/api/services/{id}/files", get(service).put(service).post(service))
}

struct Asked {
    query: Vec<(String, String)>,
}

impl Asked {
    fn of(req: &Request) -> Self {
        Self { query: form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes()).into_owned().collect() }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

async fn server(State(app): State<Shared>, me: Member, Path(id): Path<String>, req: Request) -> crate::common::error::Result<Response> {
    Ok(match of_server(&app, &me, &id).await {
        Ok(t) => handle(&t, req).await.unwrap_or_else(IntoResponse::into_response),
        Err(e) => e.into_response(),
    })
}

/// `container` picks one, as in the console.
async fn service(State(app): State<Shared>, me: Member, Path(id): Path<String>, req: Request) -> crate::common::error::Result<Response> {
    me.need(Permission::ConsoleAccess)?;
    let s = Service::find(&app.db, &me, &id).await.map_err(|_| Error::Status(StatusCode::NOT_FOUND, "Not found".into()))?;
    let asked = Asked::of(&req);
    Ok(match of_service(&app, &me, &s, asked.get("container"), None).await {
        Ok(t) => handle(&t, req).await.unwrap_or_else(IntoResponse::into_response),
        Err(e) => e.into_response(),
    })
}

async fn handle(t: &Target, req: Request) -> Result<Response> {
    let asked = Asked::of(&req);
    let path = asked.get("path").unwrap_or("/");
    let answer = match *req.method() {
        Method::GET => match asked.get("op") {
            Some("list") => listed(t, path).await?,
            Some("read") => {
                let (path, content, hash) = t.read_text(path).await?;
                json!({ "path": path, "content": content, "hash": hash })
            }
            Some("download") => {
                let names: Vec<String> = asked.query.iter().filter(|(k, _)| k == "name").map(|(_, v)| v.clone()).collect();
                return download(t, path, &names).await;
            }
            _ => return Err(Failed::new(5, "Unknown operation")),
        },
        Method::PUT => {
            let (replace, unpack) = (asked.get("replace") == Some("1"), asked.get("extract") == Some("1"));
            upload(t, path, req.into_body(), replace, unpack).await?
        }
        _ => {
            let body = to_bytes(req.into_body(), MOST_TEXT as usize * 4).await.map_err(|_| Failed::new(5, "Invalid request"))?;
            change(t, serde_json::from_slice(&body).map_err(|_| Failed::new(5, "Invalid request"))?).await?
        }
    };
    Ok(axum::Json(answer).into_response())
}
