use axum::{Json, extract::State, http::HeaderMap};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgPool};

use crate::{
    Shared,
    api::iso,
    error::{Answer, Error, Result},
    instance,
    permissions::Permission,
    session::{self, Member},
    settings,
};

/// What the frame around every page needs: the person, their organizations and projects, and the state of the instance.
pub async fn shell(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Org {
        id: String,
        name: String,
        logo: Option<String>,
        role: String,
        #[sqlx(skip)]
        is_root: bool,
    }
    #[derive(FromRow, Serialize)]
    struct Project {
        id: String,
        name: String,
        color: String,
    }
    let keys = ["onboardingDone", "rootOrganizationId", "allowOrganizationCreation", "instanceName", "workerHeartbeat", "workerSchemaVersion", "updateCheck"].map(str::to_owned);
    let (s, mut orgs, projects) = tokio::try_join!(
        settings::many(&app.db, &keys),
        async {
            sqlx::query_as::<_, Org>("select o.id, o.name, o.logo, m.role from member m join organization o on o.id = m.organization_id where m.user_id = $1 order by o.created_at")
                .bind(&me.user.id)
                .fetch_all(&app.db)
                .await
        },
        async {
            sqlx::query_as::<_, Project>("select id, name, color from project where organization_id = $1 and ($2::text[] is null or id = any($2)) order by name")
                .bind(&me.org.id)
                .bind(&me.project_ids)
                .fetch_all(&app.db)
                .await
        },
    )?;
    if me.is_instance_admin && !is_true(&s, "onboardingDone") {
        return Err(Error::go("/onboarding"));
    }
    let root = text(&s, "rootOrganizationId");
    for o in &mut orgs {
        o.is_root = root == Some(&o.id);
    }
    let heartbeat = text(&s, "workerHeartbeat").and_then(|at| at.parse::<DateTime<Utc>>().ok());
    let online = heartbeat.is_some_and(|at| Utc::now() - at < TimeDelta::minutes(1));
    let latest = s.get("updateCheck").and_then(|c| c.get("latest")).and_then(Value::as_str);
    Ok(Json(json!({
        "user": { "id": me.user.id, "name": me.user.name, "email": me.user.email, "image": me.user.image },
        "org": { "id": me.org.id, "name": me.org.name, "logo": me.org.logo, "role": me.role_name, "isRoot": me.is_root },
        "orgs": orgs,
        "projects": projects,
        "isInstanceAdmin": me.is_instance_admin,
        "isOrgAdmin": me.is_admin,
        "access": { "permissions": me.permissions, "roleName": me.role_name, "isAdmin": me.is_admin },
        "canCreateOrg": me.is_instance_admin || is_true(&s, "allowOrganizationCreation"),
        "instanceName": text(&s, "instanceName").unwrap_or("Serve"),
        "workerOnline": online,
        "workerOutdated": online && text(&s, "workerSchemaVersion") != schema_version().as_deref(),
        "version": instance::version(),
        "updateTo": latest.filter(|v| me.is_instance_admin && instance::is_newer(v, &instance::version())),
    })))
}

fn text<'a>(s: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    s.get(key).and_then(Value::as_str)
}

fn is_true(s: &Map<String, Value>, key: &str) -> bool {
    s.get(key) == Some(&Value::Bool(true))
}

/// The latest database migration this build knows. A worker that reports another one runs other code.
pub fn schema_version() -> Option<String> {
    static TAG: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| {
        let journal: Value = serde_json::from_str(include_str!("../../../drizzle/meta/_journal.json")).ok()?;
        Some(journal["entries"].as_array()?.last()?["tag"].as_str()?.to_owned())
    });
    TAG.clone()
}

/// Who is signed in.
pub async fn me(me: Member) -> Json<Value> {
    Json(json!({ "name": me.user.name, "email": me.user.email }))
}

/// The projects page.
pub async fn projects(State(app): State<Shared>, me: Member) -> Answer {
    let projects = summaries(&app.db, &me.org.id, me.project_ids.as_deref()).await?;
    Ok(Json(json!({ "projects": projects, "canCreate": me.can(Permission::ProjectsManage) })))
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    description: Option<String>,
    color: String,
    /// Of the project or its last changed service.
    #[serde(serialize_with = "iso")]
    updated_at: DateTime<Utc>,
    #[sqlx(skip)]
    pub services: Vec<ServiceSummary>,
}

#[derive(FromRow, Serialize)]
pub struct ServiceSummary {
    pub id: String,
    pub name: String,
    r#type: String,
    pub status: String,
    /// Running, or building over a version that still runs.
    #[sqlx(skip)]
    up: bool,
    #[serde(skip)]
    up_during_deploy: bool,
    #[serde(skip)]
    project_id: String,
    #[serde(skip)]
    updated_at: DateTime<Utc>,
    #[serde(skip)]
    reachable: bool,
}

/// The projects of an organization (only `project_ids`, when given) with the state of their services.
pub async fn summaries(db: &PgPool, organization_id: &str, project_ids: Option<&[String]>) -> Result<Vec<ProjectSummary>> {
    let mut projects: Vec<ProjectSummary> =
        sqlx::query_as("select id, name, description, color, updated_at from project where organization_id = $1 and ($2::text[] is null or id = any($2)) order by updated_at desc")
            .bind(organization_id)
            .bind(project_ids)
            .fetch_all(db)
            .await?;
    let ids: Vec<&str> = projects.iter().map(|p| p.id.as_str()).collect();
    let services: Vec<ServiceSummary> = sqlx::query_as(
        "select s.id, s.name, s.type, s.status, s.up_during_deploy, s.project_id, s.updated_at, v.is_local or v.status not in ('unreachable', 'error') as reachable
         from service s join server v on v.id = s.server_id where s.project_id = any($1)",
    )
    .bind(&ids)
    .fetch_all(db)
    .await?;
    for mut s in services {
        s.status = shown_status(s.status, s.reachable);
        // A build over a running version: the previous one still serves.
        s.up = s.status == "running" || (matches!(s.status.as_str(), "building" | "deploying") && s.up_during_deploy);
        if let Some(p) = projects.iter_mut().find(|p| p.id == s.project_id) {
            p.updated_at = p.updated_at.max(s.updated_at);
            p.services.push(s);
        }
    }
    Ok(projects)
}

/// Read from the containers: on a server Serve cannot reach, only the last thing it saw.
pub fn shown_status(status: String, reachable: bool) -> String {
    if !reachable && matches!(status.as_str(), "running" | "crashed" | "restarting") { "unknown".into() } else { status }
}

/// The sign-in page: which ways in there are.
pub async fn login(State(app): State<Shared>, headers: HeaderMap) -> Answer {
    let any_user: bool = sqlx::query_scalar("select exists (select from \"user\")").fetch_one(&app.db).await?;
    if !any_user {
        return Err(Error::go("/setup"));
    }
    let s = settings::many(&app.db, &["signIn", "email"].map(str::to_owned)).await?;
    let sign_in = s.get("signIn").cloned().unwrap_or_default();
    let forced = std::env::var("SERVE_ALLOW_PASSWORD_LOGIN").is_ok_and(|v| v == "1");
    let password = forced || sign_in["passwordEnabled"] != Value::Bool(false);
    let email = s.get("email").is_some_and(settings::is_email);
    Ok(Json(json!({
        "signedIn": session::signed_in(&app, &headers).await?,
        "password": password,
        "canReset": email && password,
        "providers": providers(&sign_in["providers"]),
    })))
}

/// The single sign-on buttons.
fn providers(saved: &Value) -> Vec<Value> {
    let filled = |p: &Value, key: &str| p[key].as_str().is_some_and(|v| !v.is_empty());
    [("github", "GitHub"), ("google", "Google"), ("microsoft", "Microsoft"), ("gitlab", "GitLab"), ("bitbucket", "Bitbucket"), ("oidc", "")]
        .into_iter()
        .filter_map(|(id, name)| {
            let p = saved.get(id)?;
            let on = p["enabled"] == Value::Bool(true) && filled(p, "clientId") && filled(p, "clientSecret") && (id != "oidc" || filled(p, "issuer"));
            let label = if id == "oidc" { oidc_label(p) } else { format!("Continue with {name}") };
            on.then(|| json!({ "id": id, "label": label }))
        })
        .collect()
}

fn oidc_label(p: &Value) -> String {
    let own = p["label"].as_str().map(str::trim).filter(|l| !l.is_empty());
    let preset = OIDC_PRESETS.iter().find(|(id, _)| p["preset"].as_str() == Some(id));
    match (own, preset) {
        (Some(label), _) => label.to_owned(),
        (None, Some((_, name))) => format!("Continue with {name}"),
        (None, None) => "Sign in with SSO".to_owned(),
    }
}

const OIDC_PRESETS: &[(&str, &str)] = &[
    ("keycloak", "Keycloak"),
    ("authentik", "Authentik"),
    ("okta", "Okta"),
    ("auth0", "Auth0"),
    ("zitadel", "Zitadel"),
    ("pocket-id", "Pocket ID"),
    ("authelia", "Authelia"),
    ("kanidm", "Kanidm"),
    ("casdoor", "Casdoor"),
    ("logto", "Logto"),
    ("dex", "Dex"),
    ("gitea", "Gitea or Forgejo"),
    ("infomaniak", "Infomaniak"),
];

#[cfg(test)]
mod tests {
    use semver::Version;

    use super::*;

    #[test]
    fn this_build_knows_its_version_and_migration() {
        assert!(Version::parse(&instance::version()).is_ok());
        assert!(schema_version().is_some());
    }
}
