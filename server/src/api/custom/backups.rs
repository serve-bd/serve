//! Backups of databases and stacks.

use axum::{
    http::{HeaderMap, HeaderValue, header},
    response::IntoResponse,
};
use serde_json::{Map, Value, json};
use tokio_util::io::ReaderStream;

use super::over;
use crate::{
    api::router::{Done, Req, bad, status},
    backups::{self, Backup, import::Upload},
    common::error::{Error, Result},
    files::http::attachment,
};

pub async fn list(c: &Req) -> Done {
    let id = c.service().await?.id;
    let sql = "select id, status, trigger, target, databases, filename, size, destination, error, restore_status as \"restoreStatus\", restored_at as \"restoredAt\", checksum,
         coalesce(key_hint, '') <> '' or coalesce(filename, '') like '%.enc' as encrypted, coalesce(copies, '[]') as copies, verify_status as \"verifyStatus\", verified_at as \"verifiedAt\",
         verify_detail as \"verifyDetail\", verify_error as \"verifyError\", created_at as \"createdAt\", finished_at as \"finishedAt\"
       from backup where service_id = $1 order by created_at desc limit 200";
    Ok(json!({ "backups": c.rows(sql, &[&id]).await? }).into())
}

fn passphrase(h: &HeaderMap) -> Option<String> {
    h.get("x-backup-passphrase").and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()).map(str::to_owned)
}

pub async fn contents(c: &Req) -> Done {
    Ok(c.act("services/restoreChoices", vec![c.param("backupId").into(), json!(passphrase(&c.headers))]).await?.into())
}

/// A backup as a download, from this machine or from the storage that has it.
pub async fn file(app: &crate::App, b: &Backup) -> Result<axum::response::Response> {
    let none = |why: &str| status(404, why);
    let name = b.filename.as_deref().filter(|_| b.status == "success").ok_or_else(|| none("Backup not found"))?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_DISPOSITION, attachment(name));
    if let Some(sum) = b.checksum.as_ref().and_then(|s| HeaderValue::from_str(s).ok()) {
        headers.insert("x-checksum-sha256", sum);
    }
    let here = match b.file() {
        Some(path) => tokio::fs::File::open(path).await.ok(),
        None => None,
    };
    let (body, size) = match here {
        Some(f) => {
            let size = f.metadata().await.ok().map(|m| m.len());
            (axum::body::Body::from_stream(ReaderStream::new(f)), size)
        }
        None => {
            let found = backups::open_stored(app, b).await.ok().flatten().ok_or_else(|| none("The backup file is no longer stored."))?;
            (axum::body::Body::from_stream(ReaderStream::new(found.body)), found.size)
        }
    };
    if let Some(size) = size {
        headers.insert(header::CONTENT_LENGTH, size.into());
    }
    Ok((headers, body).into_response())
}

pub async fn download(c: &Req) -> Done {
    let b = Backup::load(&c.app.db, c.param("backupId")).await?.ok_or_else(|| Error::not_found("Backup"))?;
    c.service_of(&b.service_id).await?;
    Ok(file(&c.app, &b).await?.into())
}

/// What is imported goes over live data: for admins, as a restore.
pub async fn import(c: &Req) -> Done {
    let s = c.service().await?;
    if !c.auth.admin {
        return Err(status(403, "Only organization admins can import backups."));
    }
    let given = |k: &str| c.query[k].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    let upload = Upload {
        service: &s,
        target: given("target"),
        filename: given("filename").unwrap_or_default(),
        declared: c.headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse().ok()),
        backup_first: c.asks("backupFirst"),
        receive_only: false,
        into_database: given("database"),
        users: c.asks("users"),
        passphrase: passphrase(&c.headers),
        user_id: &c.auth.user_id,
    };
    let id = backups::import::receive(&c.app, c.take_file(), upload).await.map_err(|(s, why)| Error::Status(s, why))?;
    Ok(json!({ "id": id }).into())
}

/* Settings */

/// A field of the API, and of the database's settings.
const FIELDS: [(&str, &str); 12] = [
    ("schedule", "backupSchedule"),
    ("databases", "backupDatabases"),
    ("retention", "backupRetention"),
    ("retentionS3", "backupRetentionS3"),
    ("s3DestinationId", "s3DestinationId"),
    ("copyDestinationIds", "backupCopyDestinationIds"),
    ("local", "backupLocal"),
    ("timeoutMinutes", "backupTimeoutMinutes"),
    ("lowPriority", "backupLowPriority"),
    ("verify", "backupVerify"),
    ("users", "backupUsers"),
    ("passphrase", "backupPassphrase"),
];

pub async fn settings(c: &Req) -> Done {
    let s = c.service().await?;
    let cfg = s.database.as_ref().ok_or_else(|| bad("Not a database. Compose stacks: GET /services/{serviceId}/compose-backups."))?;
    let mut out = Map::new();
    for (k, from) in FIELDS {
        let v = &cfg[from];
        let (k, v) = match k {
            "copyDestinationIds" => (k, if v.is_null() { json!([]) } else { v.clone() }),
            "local" => (k, json!(*v != json!(false))),
            "lowPriority" | "verify" | "users" => (k, json!(*v == json!(true))),
            "passphrase" => ("encrypted", json!(v.as_str().is_some_and(|p| !p.is_empty()))),
            _ => (k, v.clone()),
        };
        if k != "retention" || !v.is_null() {
            out.insert(k.into(), v);
        }
    }
    Ok(Value::from(out).into())
}

pub async fn save_settings(c: &Req) -> Done {
    if c.service().await?.database.is_none() {
        return Err(bad("Not a database. Compose stacks: PUT /services/{serviceId}/compose-backups/{key}."));
    }
    let next: Map<String, Value> = FIELDS.iter().filter_map(|(k, to)| Some(((*to).to_owned(), c.body.get(k)?.clone()))).collect();
    c.act("services/updateService", vec![c.param("serviceId").into(), json!({ "database": next })]).await?;
    Ok(json!({ "ok": true }).into())
}

async fn saved(c: &Req) -> Result<Value> {
    let id = c.service().await?.id;
    let all: Option<Value> = sqlx::query_scalar("select compose_backups from service where id = $1").bind(id).fetch_one(&c.app.db).await?;
    Ok(all.unwrap_or_default())
}

pub async fn of_stack(c: &Req) -> Done {
    let mut all = saved(c).await?.as_object().cloned().unwrap_or_default();
    for o in all.iter_mut().filter_map(|(_, v)| v.as_object_mut()) {
        let secret = o.shift_remove("passphrase").unwrap_or_default();
        o.insert("encrypted".into(), secret.as_str().is_some_and(|s| !s.is_empty()).into());
    }
    Ok(json!({ "backups": all }).into())
}

pub async fn save_of_stack(c: &Req) -> Done {
    let (id, key) = (c.param("serviceId"), c.param("key"));
    if saved(c).await?[key].is_null() {
        c.act("compose-backups/addComposeBackup", vec![id.into(), key.into()]).await?;
    }
    let mut now = saved(c).await?[key].take();
    match now.as_object_mut() {
        Some(o) => drop(o.shift_remove("passphrase")),
        None => now = json!({ "schedule": null, "retention": 7 }),
    }
    let next = over(over(json!({ "retentionS3": null, "s3DestinationId": null }), &now), &c.body);
    c.act("compose-backups/saveComposeBackup", vec![id.into(), key.into(), next]).await?;
    Ok(json!({ "ok": true }).into())
}
