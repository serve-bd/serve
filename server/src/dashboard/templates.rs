//! The template pages and the page that makes a new service.

use std::sync::LazyLock;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    project::{Project, current, environments},
    servers,
};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    api::iso,
    common::error::{Answer, Error, Result},
    compose,
    databases::engines::ENGINES,
};

/// Categories offered for the organization's own templates; the catalog may use others.
const CATEGORIES: [&str; 12] =
    ["Automation", "Analytics", "CMS", "Productivity", "Developer tools", "Monitoring", "Storage", "AI", "Communication", "Security", "Media", "Databases"];

#[derive(FromRow)]
struct Custom {
    id: String,
    name: String,
    description: String,
    category: String,
    icon_url: Option<String>,
    compose: String,
    vars: Value,
    expose_service: Option<String>,
    expose_port: Option<i32>,
    updated_at: DateTime<Utc>,
    author: Option<String>,
}

const CUSTOM: &str = "select t.id, t.name, t.description, t.category, t.icon_url, t.compose, t.vars, t.expose_service, t.expose_port, t.updated_at, u.name as author
   from custom_template t left join \"user\" u on u.id = t.created_by where t.organization_id = $1";

pub async fn list(State(app): State<Shared>, me: Member) -> Answer {
    static SERVICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^ {2}[A-Za-z0-9._-]+:\s*$").expect("a valid pattern"));
    #[derive(Serialize)]
    struct At(#[serde(serialize_with = "iso")] DateTime<Utc>);
    me.need(Permission::IntegrationsManage)?;
    let custom: Vec<Custom> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{CUSTOM} order by t.name"))).bind(&me.org.id).fetch_all(&app.db).await?;
    let custom: Vec<Value> = custom
        .iter()
        .map(|t| {
            json!({
                "id": t.id,
                "name": t.name,
                "description": t.description,
                "category": t.category,
                "iconUrl": t.icon_url,
                "services": SERVICE.find_iter(&t.compose).count(),
                "updatedAt": At(t.updated_at),
                "author": t.author,
            })
        })
        .collect();
    let own: Vec<Value> = app
        .templates
        .all()
        .await
        .iter()
        .map(|t| json!({ "id": t.id, "name": t.name, "description": t.description, "category": t.category, "hostAccess": t.host_access, "website": t.website }))
        .collect();
    Ok(Json(json!({ "canManage": true, "custom": custom, "builtIn": own })))
}

fn editor(initial: Value) -> Answer {
    Ok(Json(json!({ "initial": initial, "categories": CATEGORIES })))
}

pub async fn one(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    me.need(Permission::IntegrationsManage)?;
    let t: Custom = sqlx::query_as(sqlx::AssertSqlSafe(format!("{CUSTOM} and t.id = $2")))
        .bind(&me.org.id)
        .bind(&id)
        .fetch_optional(&app.db)
        .await?
        .ok_or_else(|| Error::not_found("Template"))?;
    editor(json!({
        "id": t.id,
        "name": t.name,
        "description": t.description,
        "category": t.category,
        "iconUrl": t.icon_url.unwrap_or_default(),
        "compose": t.compose,
        "vars": t.vars,
        "exposeService": t.expose_service,
        "exposePort": t.expose_port,
    }))
}

#[derive(Deserialize)]
pub struct StartFrom {
    /// A template of the catalog.
    from: Option<String>,
    /// A compose service.
    service: Option<String>,
}

/// A new template: blank, a copy of one in the catalog, or an existing stack.
pub async fn new(State(app): State<Shared>, me: Member, Query(start): Query<StartFrom>) -> Answer {
    me.need(Permission::IntegrationsManage)?;
    let mut initial =
        json!({ "id": null, "name": "", "description": "", "category": "Custom", "iconUrl": "", "compose": "", "vars": [], "exposeService": null, "exposePort": null });
    let mut set = |values: Value| {
        for (key, value) in values.as_object().into_iter().flatten() {
            initial[key] = value.clone();
        }
    };
    let own = match start.from.filter(|f| !f.is_empty()) {
        Some(id) => app.templates.get(&id).await,
        None => None,
    };
    if let Some(t) = own {
        set(json!({
            "name": format!("{} (copy)", t.name),
            "description": t.description,
            "category": t.category,
            "compose": t.compose,
            "vars": t.vars,
            "exposeService": t.expose.service,
            "exposePort": t.expose.port,
        }));
    } else if let Some(id) = start.service.filter(|s| !s.is_empty()) {
        type Stack = (String, String, String, Option<i32>, Option<String>);
        let found: Option<Stack> = sqlx::query_as(
            "select s.project_id, s.name, s.compose->>'content', d.port, d.compose_service
             from service s join project p on p.id = s.project_id left join lateral (select * from domain where service_id = s.id order by created_at limit 1) d on true
             where s.id = $1 and p.organization_id = $2 and s.compose->>'mode' = 'inline' and s.compose->>'content' <> ''",
        )
        .bind(&id)
        .bind(&me.org.id)
        .fetch_optional(&app.db)
        .await?;
        if let Some((_, name, content, port, service)) = found.filter(|(project, ..)| me.can_access_project(project)) {
            let ports = compose::service_ports(&content);
            let service = service.or_else(|| ports.keys().next().cloned());
            let port = port.map(i64::from).or_else(|| ports.get(service.as_ref()?)?[0].as_i64());
            let vars: Vec<Value> = compose::variables(&content).into_iter().filter(|v| !v.has_default).map(|v| guess(&v.name)).collect();
            set(json!({ "name": name, "compose": content, "vars": vars, "exposeService": service, "exposePort": port }));
        }
    }
    editor(initial)
}

/// How a ${VARIABLE} is probably filled. Only values the stack creates for itself are generated
/// (database passwords, session secrets); a key of another service stays empty for the user to paste.
fn guess(name: &str) -> Value {
    static RULES: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        [
            r"(?i)(PUBLIC_URL|BASE_URL|SITE_URL|ROOT_URL|APP_URL|WEBHOOK_URL|EXTERNAL_URL)$",
            r"(?i)^(AWS|R2|S3|B2|GCP|GOOGLE|AZURE|GITHUB|GITLAB|BITBUCKET|STRIPE|PAYPAL|SMTP|MAIL|MAILGUN|SENDGRID|POSTMARK|RESEND|SES|SNS|CLOUDFLARE|CF|OPENAI|ANTHROPIC|SENTRY|TWILIO|SLACK|DISCORD|TELEGRAM|FIREBASE|SUPABASE|DO|SPACES)_|(CLIENT_ID|CLIENT_SECRET|ACCESS_KEY|ACCESS_KEY_ID|SECRET_ACCESS_KEY|API_KEY|API_TOKEN|API_SECRET|ACCOUNT_ID|AUTH_TOKEN|BOT_TOKEN|APP_PASSWORD)$",
            r"(?i)(PASSWORD|PASS|PASSWD)$",
            r"(?i)(AUTH_SECRET|SESSION_SECRET|COOKIE_SECRET|JWT_SECRET|ENCRYPTION_KEY|SECRET_KEY_BASE|SECRET_KEY|APP_KEY|APP_SECRET|SIGNING_SECRET|WEBHOOK_SECRET|SALT)$",
        ]
        .map(|p| Regex::new(p).expect("a valid pattern"))
    });
    let [address, third_party, password, secret] = &*RULES;
    match name {
        n if address.is_match(n) => json!({ "key": n, "publicUrl": true }),
        n if third_party.is_match(n) => json!({ "key": n, "value": "" }),
        n if password.is_match(n) => json!({ "key": n, "generate": "password" }),
        n if secret.is_match(n) => json!({ "key": n, "generate": "secret" }),
        n => json!({ "key": n, "value": "" }),
    }
}

/// The logo of a template. Its address has the logo's hash, so it can be cached.
pub async fn logo(State(app): State<Shared>, _: Member, Path(id): Path<String>) -> Result<Response> {
    let svg = app.templates.logo(&id).await.ok_or_else(|| Error::not_found("Logo"))?;
    let mut res = svg.into_response();
    let headers = res.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=86400"));
    // Logos come from the internet: opened on their own they may not run anything.
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; sandbox"));
    Ok(res)
}

pub async fn brands(State(app): State<Shared>, _: Member) -> Answer {
    Ok(Json(json!(app.templates.brands().await)))
}

/// The page that makes a new service.
pub async fn new_service(State(app): State<Shared>, me: Member, Path(project_id): Path<String>, Query(asked): Query<Environment>) -> Answer {
    #[derive(FromRow, Serialize)]
    struct Credential {
        id: String,
        name: String,
        provider: String,
        oauth: bool,
    }
    #[derive(FromRow, Serialize)]
    struct Registry {
        id: String,
        name: String,
        host: String,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Kept {
        id: String,
        name: String,
        engine: String,
        version: String,
        server_id: String,
        server_name: String,
        project_id: Option<String>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    me.need(Permission::ServicesManage)?;
    let db = &app.db;
    let project = Project::open(db, &me, &project_id).await?;
    let all = environments(db, &project.id).await?;
    let environment = current(&all, asked.env.as_deref())?;
    let (credentials, registries, custom, mut kept) = tokio::try_join!(
        sqlx::query_as::<_, Credential>("select id, name, provider, oauth_app_id is not null as oauth from git_credential where organization_id = $1 order by created_at")
            .bind(&me.org.id)
            .fetch_all(db),
        sqlx::query_as::<_, Registry>("select id, name, host from container_registry where organization_id = $1 order by name").bind(&me.org.id).fetch_all(db),
        sqlx::query_as::<_, Custom>(sqlx::AssertSqlSafe(format!("{CUSTOM} order by t.name"))).bind(&me.org.id).fetch_all(db),
        // Data of databases deleted with their volume kept.
        sqlx::query_as::<_, Kept>(
            "select k.id, k.name, k.engine, k.version, k.server_id, v.name as server_name, k.project_id, k.created_at
             from kept_database k join server v on v.id = k.server_id where k.organization_id = $1 order by k.created_at desc",
        )
        .bind(&me.org.id)
        .fetch_all(db),
    )?;
    let servers = servers::for_organization(db, &me.org.id).await?;
    // Members limited to some projects see only what their projects left.
    kept.retain(|k| {
        servers.iter().any(|s| s.id == k.server_id)
            && match &k.project_id {
                Some(project) => me.can_access_project(project),
                None => me.project_ids.is_none(),
            }
    });
    let own = custom.iter().map(|t| {
        json!({ "id": format!("custom:{}", t.id), "name": t.name, "description": t.description, "category": t.category, "website": null, "popular": false, "hostAccess": false, "custom": true,
            "iconUrl": t.icon_url, "note": null, "vars": t.vars })
    });
    let catalog = app.templates.all().await;
    let of_catalog = catalog.iter().map(|t| {
        json!({ "id": t.id, "name": t.name, "description": t.description, "category": t.category, "website": t.website, "popular": t.popular, "hostAccess": t.host_access, "custom": false,
            "iconUrl": null, "note": t.note, "vars": t.vars })
    });
    let engines: Vec<Value> = ENGINES
        .iter()
        .map(|e| {
            json!({ "engine": e.engine, "label": e.label, "versions": e.versions, "defaultVersion": e.default_version, "hasUser": e.has_user, "hasDatabase": e.has_database,
                "defaultUser": e.default_user, "defaultDatabase": e.default_database, "imagePattern": e.image_pattern })
        })
        .collect();
    Ok(Json(json!({
        "projectId": project.id,
        "projectName": project.name,
        "environmentId": environment.id,
        "environmentName": environment.name,
        "credentials": credentials,
        "registries": registries,
        "nixpacks": is_installed("nixpacks"),
        "templates": own.chain(of_catalog).collect::<Vec<_>>(),
        "kept": kept,
        "canManageTemplates": me.can(Permission::IntegrationsManage),
        "engines": engines,
        "servers": servers,
    })))
}

#[derive(Deserialize)]
pub struct Environment {
    env: Option<String>,
}

/// Whether a program is on the PATH.
pub fn is_installed(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guesses_how_a_variable_is_filled() {
        for (name, field, value) in [
            ("SITE_URL", "publicUrl", json!(true)),
            ("AWS_SECRET_ACCESS_KEY", "value", json!("")),
            ("SMTP_PASSWORD", "value", json!("")),
            ("DB_PASSWORD", "generate", json!("password")),
            ("jwt_secret", "generate", json!("secret")),
            ("PORT", "value", json!("")),
        ] {
            assert_eq!(guess(name)[field], value, "{name}");
        }
    }
}
