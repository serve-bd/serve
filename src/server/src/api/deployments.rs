use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use const_format::concatcp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::{Page, Query, iso, iso_opt, services, whole_number};
use crate::{
    Shared,
    access::{auth::Auth, permissions::Permission},
    common::error::{Answer, Error, Result},
};

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Deployment {
    id: String,
    service_id: String,
    status: String,
    trigger: String,
    image: Option<String>,
    commit_sha: Option<String>,
    commit_message: Option<String>,
    commit_author: Option<String>,
    branch: Option<String>,
    rollback_of: Option<String>,
    /// Files uploaded from the CLI that the deployment builds.
    #[serde(serialize_with = "upload_view")]
    upload: Option<Value>,
    targets: Option<Value>,
    error: Option<String>,
    created_by: Option<String>,
    #[serde(serialize_with = "iso")]
    created_at: DateTime<Utc>,
    #[serde(serialize_with = "iso_opt")]
    started_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "iso_opt")]
    finished_at: Option<DateTime<Utc>>,
}

fn upload_view<S: serde::Serializer>(v: &Option<Value>, s: S) -> std::result::Result<S::Ok, S::Error> {
    let shown = v.as_ref().and_then(Value::as_object).map(|o| ["size", "files", "dirty"].iter().filter_map(|k| Some((*k, o.get(*k)?))).collect::<Vec<_>>());
    match shown {
        Some(fields) => s.collect_map(fields),
        None => s.serialize_none(),
    }
}

/// Without `logs`, which can be megabytes per row.
const COLUMNS: &str = "d.id, d.service_id, d.status, d.trigger, d.image, d.commit_sha, d.commit_message, d.commit_author, d.branch, d.rollback_of, d.upload,
    d.targets, d.error, d.created_by, d.created_at, d.started_at, d.finished_at";

/// Fails unless the token reaches the deployment's service.
async fn check(db: &PgPool, auth: &Auth, id: &str) -> Result<()> {
    let not_found = || Error::not_found("Deployment");
    let service: String = sqlx::query_scalar("select service_id from deployment where id = $1").bind(id).fetch_optional(db).await?.ok_or_else(not_found)?;
    services::check(db, auth, &service).await.map_err(|e| if matches!(e, Error::Status(..)) { not_found() } else { e })
}

pub async fn of_service(State(app): State<Shared>, auth: Auth, Path(id): Path<String>, Query(page): Query<Page>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    let (limit, offset) = (page.limit()?, page.offset()?);
    services::check(&app.db, &auth, &id).await?;
    let rows: Vec<Deployment> = sqlx::query_as(concatcp!("select ", COLUMNS, " from deployment d where d.service_id = $1 order by d.created_at desc limit $2 offset $3"))
        .bind(&id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&app.db)
        .await?;
    Ok(Json(json!({ "deployments": rows })))
}

#[derive(Deserialize)]
pub struct RecentQuery {
    status: Option<String>,
    limit: Option<String>,
}

pub async fn recent(State(app): State<Shared>, auth: Auth, Query(q): Query<RecentQuery>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        #[sqlx(flatten)]
        #[serde(flatten)]
        deployment: Deployment,
        service_name: String,
    }
    let page = Page { limit: q.limit, offset: None };
    let rows: Vec<Row> = sqlx::query_as(concatcp!(
        "select ",
        COLUMNS,
        ", s.name as service_name from deployment d join service s on s.id = d.service_id join project p on p.id = s.project_id
         where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) and ($3::text is null or d.status = $3)
         order by d.created_at desc limit $4"
    ))
    .bind(&auth.organization_id)
    .bind(&auth.project_ids)
    .bind(q.status.filter(|s| !s.is_empty()))
    .bind(page.limit()?)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "deployments": rows })))
}

pub async fn one(State(app): State<Shared>, auth: Auth, Path(id): Path<String>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Full {
        #[sqlx(flatten)]
        #[serde(flatten)]
        deployment: Deployment,
        /// The log tail is part of the logs: only with logs.view.
        #[serde(skip_serializing_if = "Option::is_none")]
        log_tail: Option<String>,
    }
    check(&app.db, &auth, &id).await?;
    let mut row: Full = sqlx::query_as(concatcp!("select ", COLUMNS, ", case when $2 then right(d.logs, 4000) end as log_tail from deployment d where d.id = $1"))
        .bind(&id)
        .bind(auth.can(Permission::LogsView))
        .fetch_optional(&app.db)
        .await?
        .ok_or_else(|| Error::not_found("Deployment"))?;
    row.log_tail = row.log_tail.map(|tail| from_unit(&tail, utf16_len(&tail).saturating_sub(4000)).to_owned());
    Ok(Json(json!({ "deployment": row })))
}

#[derive(Deserialize)]
pub struct LogsQuery {
    offset: Option<String>,
}

pub async fn logs(State(app): State<Shared>, auth: Auth, Path(id): Path<String>, Query(q): Query<LogsQuery>) -> Answer {
    auth.need(Permission::LogsView)?;
    let offset = whole_number(q.offset.as_deref())?.unwrap_or(0);
    let offset = usize::try_from(offset).map_err(|_| Error::Status(axum::http::StatusCode::BAD_REQUEST, "query.offset: Use 0 or more".into()))?;
    check(&app.db, &auth, &id).await?;
    let (status, logs): (String, String) =
        sqlx::query_as("select status, logs from deployment where id = $1").bind(&id).fetch_optional(&app.db).await?.ok_or_else(|| Error::not_found("Deployment"))?;
    let len = utf16_len(&logs);
    // The stored log keeps its newest part: an offset past the end starts over.
    let from = if offset <= len { offset } else { 0 };
    Ok(Json(json!({ "status": status, "logs": from_unit(&logs, from), "offset": len })))
}

/// Offsets count UTF-16 units, as JavaScript does: clients send back the ones Node gave them.
fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// The text from a UTF-16 offset on; inside a character, from the next one.
fn from_unit(s: &str, offset: usize) -> &str {
    let mut units = 0;
    for (at, c) in s.char_indices() {
        if units >= offset {
            return &s[at..];
        }
        units += c.len_utf16();
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_count_like_javascript() {
        let log = "aé🚀b";
        assert_eq!(utf16_len(log), 5);
        assert_eq!(from_unit(log, 0), log);
        assert_eq!(from_unit(log, 2), "🚀b");
        assert_eq!(from_unit(log, 3), "b");
        assert_eq!(from_unit(log, 4), "b");
        assert_eq!(from_unit(log, 5), "");
    }
}
