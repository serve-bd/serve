//! The servers an organization may use.

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::common::{error::Result, settings};

#[derive(FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ServerChoice {
    pub id: String,
    pub name: String,
    pub host: String,
    pub status: String,
    pub is_local: bool,
    #[sqlx(skip)]
    pub is_default: bool,
}

/// Its own servers and those shared with it, the default first: pickers start there.
pub async fn for_organization(db: &PgPool, organization_id: &str) -> Result<Vec<ServerChoice>> {
    let mut servers: Vec<ServerChoice> = sqlx::query_as(
        "select id, name, host, status, is_local from server
         where owner_organization_id = $1 or organization_ids is null or $1 = any(organization_ids) order by is_local desc, created_at",
    )
    .bind(organization_id)
    .fetch_all(db)
    .await?;
    let chosen = settings::get(db, &format!("defaultServer:{organization_id}")).await?;
    let usable = |s: &ServerChoice| s.is_local || s.status == "ready";
    // The chosen one while it can be used, else the first that can.
    let default = servers.iter().position(|s| usable(s) && chosen.as_ref().and_then(Value::as_str) == Some(&s.id)).or_else(|| servers.iter().position(usable));
    if let Some(i) = default {
        servers[i].is_default = true;
        servers[..=i].rotate_right(1);
    }
    Ok(servers)
}
