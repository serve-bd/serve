use std::cmp::Ordering;

use axum::{Json, extract::State};
use chrono::{DateTime, Utc};
use icu_collator::{Collator, CollatorBorrowed, options::CollatorOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};
use strum::IntoEnumIterator;

use super::{Page, Query, iso, iso_opt};
use crate::{
    Shared,
    access::{
        auth::Auth,
        permissions::{self, BUILTIN_ROLES, Permission},
    },
    common::{
        error::{Answer, Error, Result},
        settings,
    },
};

pub async fn me(State(app): State<Shared>, auth: Auth) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Token {
        id: String,
        name: String,
        granted: Vec<String>,
        #[serde(serialize_with = "iso_opt")]
        expires_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    #[derive(FromRow, Serialize)]
    struct User {
        id: String,
        name: String,
        email: String,
    }
    #[derive(FromRow, Serialize)]
    struct Organization {
        id: String,
        name: String,
        slug: String,
    }
    let (user, organization, token) = tokio::try_join!(
        sqlx::query_as::<_, User>("select id, name, email from \"user\" where id = $1").bind(&auth.user_id).fetch_optional(&app.db),
        sqlx::query_as::<_, Organization>("select id, name, slug from organization where id = $1").bind(&auth.organization_id).fetch_optional(&app.db),
        sqlx::query_as::<_, Token>("select id, name, scopes as granted, expires_at, created_at from api_token where id = $1").bind(&auth.token_id).fetch_optional(&app.db),
    )?;
    // Deleted while this request ran.
    let token = token.ok_or_else(|| Error::unauthorized("This token no longer exists."))?;
    Ok(Json(json!({
        "token": token,
        "user": user,
        "organization": organization,
        "permissions": auth.permissions,
        "admin": auth.admin,
        "projectIds": auth.project_ids,
    })))
}

pub async fn permissions(_: Auth) -> Answer {
    let mut all: Vec<Value> = Permission::iter()
        .map(|p| {
            let (label, description, verb) = p.info();
            json!({ "id": p, "label": label, "description": description, "verb": verb })
        })
        .collect();
    all.push(json!({ "id": "admin", "label": "Admin", "description": "Everything an organization admin may do." }));
    Ok(Json(json!({ "permissions": all })))
}

pub async fn organization(State(app): State<Shared>, auth: Auth) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Organization {
        id: String,
        name: String,
        slug: String,
        logo: Option<String>,
        #[sqlx(skip)]
        root: bool,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    let mut organization: Organization =
        sqlx::query_as("select id, name, slug, logo, created_at from organization where id = $1").bind(&auth.organization_id).fetch_one(&app.db).await?;
    organization.root = settings::root_organization(&app.db).await?.as_deref() == Some(&organization.id);
    Ok(Json(json!({ "organization": organization })))
}

pub async fn members(State(app): State<Shared>, auth: Auth) -> Answer {
    auth.need(Permission::ProjectsView)?;
    #[derive(FromRow)]
    struct Row {
        id: String,
        user_id: String,
        name: String,
        email: String,
        role: String,
        role_id: Option<String>,
        project_ids: Option<Vec<String>>,
        created_at: DateTime<Utc>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Member<'a> {
        id: String,
        user: Value,
        role_id: &'a str,
        role: &'a str,
        project_ids: Option<Vec<String>>,
        #[serde(serialize_with = "iso")]
        joined_at: DateTime<Utc>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select m.id, u.id as user_id, u.name, u.email, m.role, m.role_id, m.project_ids, m.created_at
         from member m join \"user\" u on u.id = m.user_id where m.organization_id = $1",
    )
    .bind(&auth.organization_id)
    .fetch_all(&app.db)
    .await?;
    let roles = organization_roles(&app.db, &auth.organization_id).await?;
    let members: Vec<_> = rows
        .iter()
        .map(|m| {
            let role_id = permissions::effective_role_id(&m.role, m.role_id.as_deref());
            Member {
                id: m.id.clone(),
                user: json!({ "id": m.user_id, "name": m.name, "email": m.email }),
                role_id,
                role: roles.iter().find(|r| r.id == role_id).map_or(role_id, |r| &r.name),
                project_ids: m.project_ids.clone().filter(|ids| !ids.is_empty()),
                joined_at: m.created_at,
            }
        })
        .collect();
    Ok(Json(json!({ "members": members })))
}

pub async fn invitations(State(app): State<Shared>, auth: Auth) -> Answer {
    auth.need(Permission::MembersManage)?;
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Invitation {
        id: String,
        email: String,
        role_id: Option<String>,
        #[serde(serialize_with = "iso")]
        expires_at: DateTime<Utc>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    let rows: Vec<Invitation> = sqlx::query_as(
        "select id, email, coalesce(role_id, role) as role_id, expires_at, created_at from invitation
         where organization_id = $1 and status = 'pending' and expires_at > now()",
    )
    .bind(&auth.organization_id)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "invitations": rows })))
}

pub async fn roles(State(app): State<Shared>, auth: Auth) -> Answer {
    auth.need(Permission::ProjectsView)?;
    Ok(Json(json!({ "roles": organization_roles(&app.db, &auth.organization_id).await? })))
}

#[derive(Serialize)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub builtin: Option<&'static str>,
    pub permissions: Vec<Permission>,
}

/// The built-in roles (with the organization's changes to them), then its own by name.
pub async fn organization_roles(db: &PgPool, organization_id: &str) -> Result<Vec<Role>> {
    #[derive(FromRow)]
    struct Row {
        id: String,
        builtin: Option<String>,
        name: String,
        description: Option<String>,
        permissions: Vec<String>,
    }
    let rows: Vec<Row> = sqlx::query_as("select id, builtin, name, description, permissions from org_role where organization_id = $1").bind(organization_id).fetch_all(db).await?;
    let mut roles: Vec<Role> = BUILTIN_ROLES
        .iter()
        .map(|b| Role {
            id: b.id.into(),
            name: b.name.into(),
            description: Some(b.description.into()),
            builtin: Some(b.id),
            permissions: rows
                .iter()
                .find(|r| b.editable && r.builtin.as_deref() == Some(b.id))
                .map_or_else(|| permissions::default_permissions(b.id), |r| permissions::normalize(&r.permissions).into_iter().collect()),
        })
        .collect();
    let mut custom: Vec<Role> = rows
        .into_iter()
        .filter(|r| r.builtin.as_deref().unwrap_or("").is_empty())
        .map(|r| Role { permissions: permissions::normalize(&r.permissions).into_iter().collect(), id: r.id, name: r.name, description: r.description, builtin: None })
        .collect();
    custom.sort_by(|a, b| by_name(&a.name, &b.name));
    roles.append(&mut custom);
    Ok(roles)
}

/// The order of JavaScript's localeCompare.
pub fn by_name(a: &str, b: &str) -> Ordering {
    static COLLATOR: std::sync::LazyLock<Option<CollatorBorrowed<'static>>> = std::sync::LazyLock::new(|| Collator::try_new(Default::default(), CollatorOptions::default()).ok());
    COLLATOR.as_ref().map_or_else(|| a.cmp(b), |c| c.compare(a, b))
}

pub async fn tokens(State(app): State<Shared>, auth: Auth) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Token {
        id: String,
        name: String,
        prefix: String,
        user_id: String,
        granted: Vec<String>,
        project_ids: Option<Vec<String>>,
        #[serde(serialize_with = "iso_opt")]
        expires_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso_opt")]
        paused_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso_opt")]
        last_used_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    let rows: Vec<Token> = sqlx::query_as(
        "select id, name, prefix, user_id, scopes as granted, project_ids, expires_at, paused_at, last_used_at, created_at
         from api_token where organization_id = $1 and ($2 or user_id = $3) order by created_at desc",
    )
    .bind(&auth.organization_id)
    .bind(auth.can(Permission::MembersManage))
    .bind(&auth.user_id)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "tokens": rows })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityQuery {
    project_id: Option<String>,
    limit: Option<String>,
    offset: Option<String>,
}

pub async fn activity(State(app): State<Shared>, auth: Auth, Query(q): Query<ActivityQuery>) -> Answer {
    auth.need(Permission::ProjectsView)?;
    let page = Page { limit: q.limit, offset: q.offset };
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        entry: Entry,
        user_id: Option<String>,
        user_name: Option<String>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        id: String,
        action: String,
        message: String,
        target_type: Option<String>,
        target_id: Option<String>,
        project_id: Option<String>,
        #[sqlx(skip)]
        user: Option<Value>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select a.id, a.action, a.message, a.target_type, a.target_id, a.project_id, a.created_at, u.id as user_id, u.name as user_name
         from activity a left join \"user\" u on u.id = a.user_id
         where a.organization_id = $1 and ($2::text is null or a.project_id = $2) and ($3::text[] is null or a.project_id is null or a.project_id = any($3))
         order by a.created_at desc limit $4 offset $5",
    )
    .bind(&auth.organization_id)
    // An empty ?projectId= is no filter, as in Node.
    .bind(q.project_id.filter(|id| !id.is_empty()))
    .bind(&auth.project_ids)
    .bind(page.limit()?)
    .bind(page.offset()?)
    .fetch_all(&app.db)
    .await?;
    let activity: Vec<_> = rows.into_iter().map(|r| Entry { user: r.user_id.map(|id| json!({ "id": id, "name": r.user_name })), ..r.entry }).collect();
    Ok(Json(json!({ "activity": activity })))
}
