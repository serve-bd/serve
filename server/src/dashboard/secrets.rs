//! API tokens, SSH keys and shared variables.

use axum::{Json, extract::State};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::FromRow;

use super::servers;
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    api::{Query, iso, iso_opt},
    common::{
        error::{Answer, Error},
        settings,
    },
};

#[derive(FromRow, Serialize)]
struct Named {
    id: String,
    name: String,
}

/// The projects a member reaches, by name.
async fn projects_of(app: &Shared, me: &Member) -> sqlx::Result<Vec<Named>> {
    sqlx::query_as("select id, name from project where organization_id = $1 and ($2::text[] is null or id = any($2)) order by name")
        .bind(&me.org.id)
        .bind(&me.project_ids)
        .fetch_all(&app.db)
        .await
}

pub async fn api_tokens(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Token {
        id: String,
        name: String,
        prefix: String,
        scopes: Vec<String>,
        project_ids: Option<Vec<String>>,
        oauth_client_id: Option<String>,
        #[serde(serialize_with = "iso_opt")]
        expires_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso_opt")]
        paused_at: Option<DateTime<Utc>>,
        paused_by_other: bool,
        #[serde(serialize_with = "iso_opt")]
        previous_until: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso_opt")]
        last_used_at: Option<DateTime<Utc>>,
        last_used_ip: Option<String>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        user_name: String,
        user_id: String,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Trust {
        id: String,
        provider: String,
        host: Option<String>,
        repository: String,
        branch: Option<String>,
        environment: Option<String>,
        scopes: Vec<String>,
        project_ids: Option<Vec<String>>,
        user_name: String,
        #[serde(serialize_with = "iso_opt")]
        last_used_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    // Members who do not manage members only see their own.
    let all = me.can(Permission::MembersManage);
    let (tokens, trusts, projects) = tokio::try_join!(
        sqlx::query_as::<_, Token>(
            "select t.id, t.name, t.prefix, t.scopes, t.project_ids, t.oauth_client_id, t.expires_at, t.paused_at,
               t.paused_at is not null and t.paused_by is distinct from t.user_id as paused_by_other, t.previous_until, t.last_used_at, t.last_used_ip, t.created_at,
               u.name as user_name, t.user_id
             from api_token t join \"user\" u on u.id = t.user_id
             where t.organization_id = $1 and t.ci_trust_id is null and ($2 or t.user_id = $3) order by t.created_at desc",
        )
        .bind(&me.org.id)
        .bind(all)
        .bind(&me.user.id)
        .fetch_all(&app.db),
        sqlx::query_as::<_, Trust>(
            "select c.id, c.provider, c.host, c.repository, c.branch, c.environment, c.scopes, c.project_ids, u.name as user_name, c.last_used_at, c.created_at
             from ci_trust c join \"user\" u on u.id = c.user_id where c.organization_id = $1 and ($2 or c.user_id = $3) order by c.created_at desc",
        )
        .bind(&me.org.id)
        .bind(all)
        .bind(&me.user.id)
        .fetch_all(&app.db),
        projects_of(&app, &me),
    )?;
    // What the person may put on a token: their own permissions, never the AI agent's.
    let mut allowed: Vec<&str> = me.permissions.iter().filter(|p| **p != Permission::AgentUse).map(|p| p.id()).collect();
    if me.is_admin {
        allowed.push("admin");
    }
    Ok(Json(json!({
        "canManage": all,
        "me": me.user.id,
        "allowed": allowed,
        "limitedToProjects": me.project_ids.is_some(),
        "baseUrl": settings::public_base_url(&app.db).await?,
        "projects": projects,
        "trusts": trusts,
        "tokens": tokens,
    })))
}

/// The apps connected to the MCP server: tokens made by connecting one.
pub async fn ai_tools(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct App {
        id: String,
        name: String,
        scopes: Vec<String>,
        project_ids: Option<Vec<String>>,
        #[serde(serialize_with = "iso_opt")]
        expires_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso_opt")]
        last_used_at: Option<DateTime<Utc>>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        user_name: String,
    }
    let apps: Vec<App> = sqlx::query_as(
        "select t.id, t.name, t.scopes, t.project_ids, t.expires_at, t.last_used_at, t.created_at, u.name as user_name
         from api_token t join \"user\" u on u.id = t.user_id
         where t.organization_id = $1 and t.oauth_client_id is not null and ($2 or t.user_id = $3) order by t.created_at desc",
    )
    .bind(&me.org.id)
    // Members who do not manage members only see their own.
    .bind(me.can(Permission::MembersManage))
    .bind(&me.user.id)
    .fetch_all(&app.db)
    .await?;
    let base = settings::public_base_url(&app.db).await?;
    Ok(Json(json!({ "mcpUrl": format!("{base}/api/mcp"), "apiEnabled": settings::api(&app.db).await?.enabled, "apps": apps })))
}

/// The keys of this organization's servers (the instance's in Root).
pub async fn ssh_keys(State(app): State<Shared>, me: Member) -> Answer {
    if !me.can_add_servers() {
        return Err(Error::go("/keys/api-tokens"));
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Key {
        id: String,
        name: String,
        description: Option<String>,
        public_key: String,
        fingerprint: String,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        rotation: Option<Value>,
        servers: Vec<String>,
        #[serde(skip)]
        running: bool,
    }
    let mut keys: Vec<Key> = sqlx::query_as(
        "select k.id, k.name, k.description, k.public_key, k.fingerprint, k.created_at, k.rotation, array(select s.name from server s where s.private_key_id = k.id order by s.name) as servers,
           exists (select from job j where j.type = 'ssh-key.rotate' and j.status in ('pending', 'running') and j.payload->>'keyId' = k.id) as running
         from private_key k where k.organization_id is not distinct from $1 order by k.created_at desc",
    )
    .bind((!me.is_root).then_some(&me.org.id))
    .fetch_all(&app.db)
    .await?;
    for k in &mut keys {
        k.rotation = k.rotation.take().filter(|r| !r.is_null()).map(|r| json!({ "running": k.running, "fromId": r["fromId"], "failed": r["failed"], "error": r["error"] }));
    }
    Ok(Json(json!({ "keys": keys })))
}

#[derive(Deserialize)]
pub struct VariablesQuery {
    scope: Option<String>,
    project: Option<String>,
    env: Option<String>,
    server: Option<String>,
}

pub async fn shared_variables(State(app): State<Shared>, me: Member, Query(q): Query<VariablesQuery>) -> Answer {
    #[derive(FromRow)]
    struct Environment {
        id: String,
        name: String,
        project_id: String,
    }
    let scope = q.scope.as_deref().filter(|s| matches!(*s, "project" | "environment" | "server")).unwrap_or("org");
    let projects = projects_of(&app, &me).await?;
    let project = projects.iter().find(|p| Some(&p.id) == q.project.as_ref()).or(projects.first());
    let environments: Vec<Environment> =
        sqlx::query_as("select id, name, project_id from environment where project_id = $1 order by created_at").bind(project.map(|p| &p.id)).fetch_all(&app.db).await?;
    let named = |name: &str| environments.iter().find(|e| e.name == name);
    let environment = q.env.as_deref().and_then(named).or_else(|| named("production")).or(environments.first());
    let servers: Vec<Named> = servers::for_organization(&app.db, &me.org.id).await?.into_iter().map(|s| Named { id: s.id, name: s.name }).collect();
    let server = servers.iter().find(|s| Some(&s.id) == q.server.as_ref()).or(servers.first());

    let rows: Vec<(String, String)> = match scope {
        "server" => sqlx::query_as("select key, value from server_var where server_id = $1 and organization_id = $2 order by key").bind(server.map(|s| &s.id)).bind(&me.org.id),
        "project" => sqlx::query_as("select key, value from shared_var where project_id = $1 order by key").bind(project.map(|p| &p.id)),
        "environment" => sqlx::query_as("select key, value from shared_var where environment_id = $1 order by key").bind(environment.map(|e| &e.id)),
        _ => sqlx::query_as("select key, value from shared_var where organization_id = $1 order by key").bind(&me.org.id),
    }
    .fetch_all(&app.db)
    .await?;
    // Values are edited in place, so editing them needs seeing them. The organization's and servers' are for admins;
    // others see which keys exist.
    let can_edit = me.can(Permission::VariablesEdit) && me.can(Permission::VariablesViewSecrets) && (me.is_admin || !matches!(scope, "org" | "server"));
    let vars: Vec<Value> =
        rows.iter().map(|(key, value)| json!({ "key": key, "value": if can_edit { app.cipher.decrypt(value).unwrap_or_default() } else { String::new() } })).collect();
    let short = |e: &Environment| json!({ "id": e.id, "name": e.name });
    debug_assert!(environments.iter().all(|e| project.is_some_and(|p| p.id == e.project_id)));
    Ok(Json(json!({
        "scope": scope,
        "canEdit": can_edit,
        "canDeploy": me.can(Permission::ServicesDeploy),
        "projects": projects,
        "environments": environments.iter().map(short).collect::<Vec<_>>(),
        "project": project,
        "environment": environment.map(short),
        "servers": servers,
        "server": server,
        "vars": vars,
    })))
}
