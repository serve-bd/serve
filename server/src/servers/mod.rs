//! Who may do what with servers

pub mod host;
pub mod join;
pub mod keys;
#[cfg(test)]
mod live;
pub mod relay;
pub mod rotate;
pub mod routes;
pub mod setup;
pub mod updates;

use axum::http::{HeaderMap, StatusCode};

use crate::{
    App,
    access::session::{self, Member},
    common::error::{Error, Result},
    machine,
};

pub use machine::Row;

/// A server for those who manage it: Root's admins, or the admins of the organization that brought it.
pub async fn managed(app: &App, headers: &HeaderMap, id: &str) -> Result<(Member, Row)> {
    let me = session::member(app, headers).await?;
    let row = Row::find(&app.db, id).await?.ok_or_else(|| Error::Status(StatusCode::NOT_FOUND, "Server not found".into()))?;
    if row.managed_by(&me) {
        return Ok((me, row));
    }
    Err(Error::Status(StatusCode::FORBIDDEN, "Only admins of the organization that owns this server, or Root admins, can change it".into()))
}

/// The server to deploy to: the one named, else the organization's default. Err: why it cannot be.
pub async fn for_deploys(app: &App, id: Option<&str>, organization_id: &str) -> Result<std::result::Result<Row, String>> {
    let id = match id.filter(|i| !i.is_empty()) {
        Some(id) => id.to_owned(),
        None => crate::dashboard::servers::for_organization(&app.db, organization_id).await?.into_iter().find(|s| s.is_default).map_or_else(|| machine::LOCAL.into(), |s| s.id),
    };
    let Some(row) = Row::find(&app.db, &id).await? else { return Ok(Err("Server not found.".into())) };
    if !row.allows(organization_id) {
        return Ok(Err(format!("This organization cannot deploy to {}.", row.name)));
    }
    if !row.is_local && row.status != "ready" {
        return Ok(Err(format!("{} is not ready ({}). Validate it in Servers first.", row.name, row.status)));
    }
    Ok(Ok(row))
}
