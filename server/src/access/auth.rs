//! API tokens.

use std::sync::Arc;

use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, header, request::Parts},
};
use chrono::{DateTime, TimeDelta, Utc};
use sqlx::{FromRow, PgPool};

use crate::{
    App,
    access::{
        permissions::{self, Permission, Permissions},
        visitor,
    },
    common::{
        crypto::sha256_hex,
        error::{Error, Result},
        settings,
    },
};

/// Whom a request acts as, with what the token and its owner's role both allow right now.
#[derive(Debug, Clone)]
pub struct Auth {
    pub token_id: String,
    pub user_id: String,
    pub organization_id: String,
    pub permissions: Permissions,
    /// Organization admin: the token has "admin" and its owner is an owner or admin.
    pub admin: bool,
    /// None means every project.
    pub project_ids: Option<Vec<String>>,
}

impl Auth {
    pub fn can(&self, p: Permission) -> bool {
        self.permissions.contains(&p)
    }

    /// Refuses the request without this permission.
    pub fn need(&self, p: Permission) -> Result<()> {
        if self.can(p) {
            return Ok(());
        }
        Err(Error::Missing {
            message: format!("This token cannot do this. It needs: {} ({}). A token never has more than its owner's role allows.", p.id(), p.info().0),
            missing: vec![p.id()],
        })
    }

    pub fn can_access_project(&self, id: &str) -> bool {
        self.project_ids.as_ref().is_none_or(|ids| ids.iter().any(|p| p == id))
    }
}

/// Handlers take the Auth that `authenticate` left on the request.
impl<S: Sync> FromRequestParts<S> for Auth {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        parts.extensions.get::<Arc<Self>>().map(|a| Self::clone(a)).ok_or_else(|| Error::unauthorized("Invalid or missing API token"))
    }
}

#[derive(FromRow)]
struct TokenRow {
    id: String,
    organization_id: String,
    user_id: String,
    scopes: Vec<String>,
    project_ids: Option<Vec<String>>,
    paused_at: Option<DateTime<Utc>>,
    expires_at: Option<DateTime<Utc>>,
    last_used_at: Option<DateTime<Utc>>,
    /// The owner's membership; None once they left the organization.
    member_role: Option<String>,
    member_role_id: Option<String>,
    member_project_ids: Option<Vec<String>>,
}

/// Whom a request acts as. `id`: a token that Serve signed the request for.
pub async fn token_auth(app: &App, headers: &HeaderMap, id: Option<&str>) -> Result<Auth> {
    const INVALID: &str = "Invalid or missing API token";
    let db = &app.db;
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").trim();
    if id.is_none() && !token.starts_with("srv_") {
        return Err(Error::unauthorized(INVALID));
    }
    // The secret, or the one before it while that still works.
    let row: TokenRow = sqlx::query_as(
        "select t.id, t.organization_id, t.user_id, t.scopes, t.project_ids, t.paused_at, t.expires_at, t.last_used_at,
           m.role as member_role, m.role_id as member_role_id, m.project_ids as member_project_ids
         from api_token t left join member m on m.organization_id = t.organization_id and m.user_id = t.user_id
         where case when $2::text is null then t.token_hash = $1 or (t.previous_hash = $1 and t.previous_until > now()) else t.id = $2 end",
    )
    .bind(sha256_hex(token))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Error::unauthorized(INVALID))?;
    let now = Utc::now();
    if row.paused_at.is_some() {
        return Err(Error::unauthorized("This token is paused"));
    }
    if row.expires_at.is_some_and(|at| at <= now) {
        return Err(Error::unauthorized("Token expired"));
    }
    let Some(member_role) = &row.member_role else {
        return Err(Error::unauthorized("The owner of this token is no longer a member of the organization"));
    };
    if row.last_used_at.is_none_or(|at| now - at > TimeDelta::minutes(1)) {
        let ip = visitor::address(app, headers).await.map(|ip| ip.to_string());
        sqlx::query("update api_token set last_used_at = now(), last_used_ip = $2 where id = $1").bind(&row.id).bind(ip).execute(db).await?;
    }

    let role_id = permissions::effective_role_id(member_role, row.member_role_id.as_deref());
    let owner_admin = matches!(role_id, "owner" | "admin");
    let owner = role_permissions(db, &row.organization_id, role_id).await?;
    let (granted, admin) = permissions::token_grants(&row.scopes);

    // Both the token and its owner limit the projects; the stricter one wins.
    let some = |ids: Option<Vec<String>>| ids.filter(|ids| !ids.is_empty());
    let of_owner = if owner_admin { None } else { some(row.member_project_ids) };
    let project_ids = match (some(row.project_ids), of_owner) {
        (Some(token), Some(owner)) => Some(token.into_iter().filter(|id| owner.contains(id)).collect()),
        (token, owner) => token.or(owner),
    };
    Ok(Auth {
        token_id: row.id,
        user_id: row.user_id,
        organization_id: row.organization_id,
        permissions: granted.intersection(&owner).copied().collect(),
        admin: admin && owner_admin,
        project_ids,
    })
}

/// What a role allows in an organization, with the organization's changes to it.
pub async fn role_permissions(db: &PgPool, organization_id: &str, role_id: &str) -> Result<Permissions> {
    if matches!(role_id, "owner" | "admin") {
        return Ok(permissions::default_permissions(role_id).into_iter().collect());
    }
    let builtin = matches!(role_id, "developer" | "viewer");
    let stored: Option<Vec<String>> = sqlx::query_scalar(if builtin {
        "select permissions from org_role where organization_id = $1 and builtin = $2"
    } else {
        "select permissions from org_role where organization_id = $1 and id = $2 and builtin is null"
    })
    .bind(organization_id)
    .bind(role_id)
    .fetch_optional(db)
    .await?;
    // A custom role that is gone gives the default Viewer permissions, not the organization's own Viewer.
    Ok(stored.map_or_else(|| permissions::default_permissions(role_id).into_iter().collect(), |p| permissions::normalize(&p)))
}

/// Admin of the Root organization.
pub async fn is_instance_admin(db: &PgPool, user_id: &str) -> Result<bool> {
    let Some(root) = settings::root_organization(db).await? else { return Ok(false) };
    let role: Option<String> = sqlx::query_scalar("select role from member where organization_id = $1 and user_id = $2").bind(root).bind(user_id).fetch_optional(db).await?;
    Ok(matches!(role.as_deref(), Some("owner" | "admin")))
}
