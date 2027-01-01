//! Settings of the instance, for admins of the Root organization.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{FromRequestParts, Path, State},
    http::request::Parts,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::FromRow;

use super::organization::{effective_limits, organization_usage};
use crate::{
    Shared,
    access::{permissions, session::Member},
    api::{iso, iso_opt, org::organization_roles},
    common::{
        error::{Answer, Error, Result},
        settings,
    },
};

/// A member who manages the instance; everyone else is sent to the overview.
pub struct InstanceAdmin(pub Member);

impl<S: Sync> FromRequestParts<S> for InstanceAdmin {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let me = Member::from_request_parts(parts, state).await?;
        if me.is_instance_admin { Ok(Self(me)) } else { Err(Error::go("/")) }
    }
}

/// Settings with what they are when nothing is saved.
pub async fn with_defaults(app: &Shared, defaults: &[(&str, Value)]) -> Result<Map<String, Value>> {
    let keys: Vec<String> = defaults.iter().map(|(k, _)| (*k).to_owned()).collect();
    let mut all: Map<String, Value> = defaults.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
    all.extend(settings::many(&app.db, &keys).await?);
    Ok(all)
}

pub async fn branding(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    let s = with_defaults(&app, &[("instanceName", json!("Serve")), ("branding", Value::Null)]).await?;
    Ok(Json(json!({ "name": s["instanceName"], "config": s["branding"] })))
}

pub async fn email(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    let initial = settings::get(&app.db, "email").await?.filter(settings::is_email).map(|e| {
        let or = |v: &Value, default: Value| if v.is_null() { default } else { v.clone() };
        let filled = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
        let smtp = &e["smtp"];
        // Whether a password or key is saved, never what it is.
        json!({
            "provider": e["provider"],
            "fromName": e["fromName"],
            "fromAddress": e["fromAddress"],
            "smtpHost": or(&smtp["host"], json!("")),
            "smtpPort": or(&smtp["port"], json!(587)),
            "smtpSecurity": or(&smtp["security"], json!("starttls")),
            "smtpUsername": or(&smtp["username"], json!("")),
            "hasPassword": filled(&smtp["password"]),
            "hasApiKey": filled(&e["apiKey"]),
        })
    });
    Ok(Json(json!({ "initial": initial })))
}

pub async fn backups(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    #[derive(FromRow, Serialize)]
    struct Destination {
        id: String,
        name: String,
        bucket: String,
    }
    let s = with_defaults(
        &app,
        &[
            ("instanceBackupSchedule", Value::Null),
            ("instanceBackupRetention", json!(7)),
            ("instanceBackupS3DestinationId", Value::Null),
            ("instanceBackups", json!([])),
            ("timezone", json!("UTC")),
            ("rootOrganizationId", Value::Null),
        ],
    )
    .await?;
    let destinations: Vec<Destination> =
        sqlx::query_as("select id, name, bucket from s3_destination where organization_id = $1").bind(s["rootOrganizationId"].as_str()).fetch_all(&app.db).await?;
    Ok(Json(json!({
        "settings": { "schedule": s["instanceBackupSchedule"], "retention": s["instanceBackupRetention"], "s3DestinationId": s["instanceBackupS3DestinationId"] },
        "backups": s["instanceBackups"],
        "destinations": destinations,
        "timezone": s["timezone"],
    })))
}

pub async fn advanced(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Org {
        id: String,
        name: String,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        members: i32,
        projects: i32,
        #[sqlx(skip)]
        is_root: bool,
    }
    let cleanup = [
        ("cleanupEnabled", json!(true)),
        ("cleanupIntervalHours", json!(24)),
        ("cleanupDiskThreshold", json!(80)),
        ("cleanupBuildCacheDays", json!(7)),
        ("cleanupUnusedImages", json!(false)),
        ("cleanupUnusedVolumes", json!(false)),
        ("cleanupUnusedNetworks", json!(false)),
    ];
    let other = [("allowOrganizationCreation", json!(false)), ("domainVerification", json!(true)), ("lastCleanup", Value::Null), ("rootOrganizationId", Value::Null)];
    let (cleanup, s) = tokio::try_join!(with_defaults(&app, &cleanup), with_defaults(&app, &other))?;
    let mut organizations: Vec<Org> = sqlx::query_as(
        "select id, name, created_at, (select count(*)::int from member m where m.organization_id = o.id) as members,
           (select count(*)::int from project p where p.organization_id = o.id) as projects
         from organization o order by created_at",
    )
    .fetch_all(&app.db)
    .await?;
    for o in &mut organizations {
        o.is_root = s["rootOrganizationId"].as_str() == Some(&o.id);
    }
    Ok(Json(json!({
        "advanced": {
            "orgSettings": { "allowOrganizationCreation": s["allowOrganizationCreation"], "domainVerification": s["domainVerification"] },
            "organizations": organizations,
        },
        "cleanup": { "latest": s["lastCleanup"], "settings": cleanup },
    })))
}

pub async fn users(State(app): State<Shared>, InstanceAdmin(me): InstanceAdmin) -> Answer {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        user: User,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct User {
        id: String,
        name: String,
        email: String,
        image: Option<String>,
        two_factor: bool,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        methods: Vec<String>,
        #[serde(serialize_with = "iso_opt")]
        last_active: Option<DateTime<Utc>>,
        #[sqlx(skip)]
        memberships: Vec<Value>,
    }
    #[derive(FromRow)]
    struct Membership {
        user_id: String,
        organization_id: String,
        role: String,
        role_id: Option<String>,
    }
    let (users, memberships, orgs) = tokio::try_join!(
        sqlx::query_as::<_, Row>(
            "select u.id, u.name, u.email, u.image, u.two_factor_enabled as two_factor, u.created_at,
               array(select distinct a.provider_id from account a where a.user_id = u.id order by 1) as methods,
               (select max(s.updated_at) from session s where s.user_id = u.id) as last_active
             from \"user\" u order by u.created_at",
        )
        .fetch_all(&app.db),
        sqlx::query_as::<_, Membership>("select user_id, organization_id, role, role_id from member").fetch_all(&app.db),
        sqlx::query_as::<_, (String, String)>("select id, name from organization order by created_at").fetch_all(&app.db),
    )?;
    let root = settings::root_organization(&app.db).await?;
    let is_root = |id: &str| root.as_deref() == Some(id);
    let mut roles = HashMap::new();
    for (id, _) in &orgs {
        roles.insert(id.as_str(), organization_roles(&app.db, id).await?);
    }
    let users: Vec<User> = users
        .into_iter()
        .map(|Row { mut user }| {
            for m in memberships.iter().filter(|m| m.user_id == user.id) {
                let role_id = permissions::effective_role_id(&m.role, m.role_id.as_deref());
                let role = roles.get(m.organization_id.as_str()).and_then(|r| r.iter().find(|r| r.id == role_id)).map_or("Viewer", |r| &r.name);
                let name = orgs.iter().find(|(id, _)| *id == m.organization_id).map_or("?", |(_, name)| name);
                user.memberships.push(json!({ "organizationId": m.organization_id, "name": name, "root": is_root(&m.organization_id), "role": role }));
            }
            user
        })
        .collect();
    // Root's members change only through its owners.
    let root_owner = memberships.iter().any(|m| m.user_id == me.user.id && is_root(&m.organization_id) && m.role == "owner");
    let shown: Vec<Value> = orgs.iter().filter(|(id, _)| root_owner || !is_root(id)).map(|(id, name)| json!({ "id": id, "name": name, "root": is_root(id) })).collect();
    let roles: Map<String, Value> =
        roles.into_iter().map(|(id, list)| (id.to_owned(), list.iter().map(|r| json!({ "id": r.id, "name": r.name, "description": r.description })).collect())).collect();
    Ok(Json(json!({ "me": me.user.id, "orgs": shown, "roles": roles, "users": users })))
}

/// The timezone and the dashboard's own address.
pub async fn general(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    #[derive(FromRow)]
    struct Tunnel {
        id: String,
        account: String,
        status: String,
    }
    #[derive(FromRow, Serialize)]
    struct Certificate {
        id: String,
        name: String,
        domains: Vec<String>,
    }
    let s = with_defaults(
        &app,
        &[
            ("timezone", json!("UTC")),
            ("serverIp", Value::Null),
            ("rootOrganizationId", Value::Null),
            ("dashboardDomain", Value::Null),
            ("dashboardHttps", json!(true)),
            ("dashboardCertificateId", Value::Null),
            ("dashboardTunnelId", Value::Null),
            ("dashboardWantsTunnel", json!(false)),
            ("acmeEmail", Value::Null),
            ("acmeStaging", json!(false)),
        ],
    )
    .await?;
    let root = s["rootOrganizationId"].as_str();
    // Only the Root organization's tunnels and certificates on this server may carry the dashboard.
    let (ip, tunnels, certificates) = tokio::try_join!(
        sqlx::query_scalar::<_, Option<String>>("select public_ip from server where id = 'local'").fetch_optional(&app.db),
        sqlx::query_as::<_, Tunnel>(
            "select t.id, a.name as account, t.status from cloudflare_tunnel t join cloudflare_account a on a.id = t.cloudflare_account_id
             where t.server_id = 'local' and t.organization_id = $1 and t.service_id is null",
        )
        .bind(root)
        .fetch_all(&app.db),
        sqlx::query_as::<_, Certificate>(
            "select id, name, domains from certificate where server_id = 'local' and organization_id = $1 and status = 'active' and provider not like 'letsencrypt%'",
        )
        .bind(root)
        .fetch_all(&app.db),
    )?;
    let filled = |key: &str| s[key].as_str().filter(|v| !v.is_empty());
    let saved_tunnel = filled("dashboardTunnelId");
    let labels: Vec<Value> =
        tunnels.iter().map(|t| json!({ "id": t.id, "label": format!("{} · {}", t.account, if t.status == "healthy" { "connected" } else { &t.status }) })).collect();
    // The local server's row is the source of its address; the setting is from before it had one.
    let server_ip = match &ip {
        Some(ip) => json!(ip),
        None => s["serverIp"].clone(),
    };
    Ok(Json(json!({
        "general": { "initial": { "timezone": s["timezone"] } },
        "dashboard": {
            "serverIp": server_ip,
            "dashboard": {
                "dashboardDomain": s["dashboardDomain"].as_str().unwrap_or_default(),
                "dashboardHttps": s["dashboardHttps"],
                "dashboardCertificateId": s["dashboardCertificateId"],
                // The id of a tunnel that is gone means "waiting for a tunnel", not a usable choice.
                "dashboardTunnelId": saved_tunnel.filter(|id| tunnels.iter().any(|t| t.id == *id)),
                "dashboardWantsTunnel": filled("dashboardDomain").is_some() && (s["dashboardWantsTunnel"] == json!(true) || saved_tunnel.is_some()),
            },
            "tunnels": labels,
            "acme": { "acmeEmail": s["acmeEmail"].as_str().unwrap_or_default(), "acmeStaging": s["acmeStaging"] },
            "certificates": certificates,
        },
    })))
}

/// What the settings menu marks: a scheduler that failed, and a security check that warns.
pub async fn warnings(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    let s = with_defaults(
        &app,
        &[("dashboardDomain", Value::Null), ("dashboardTunnelId", Value::Null), ("dashboardHttps", json!(true)), ("acmeEmail", Value::Null), ("acmeStaging", json!(false))],
    )
    .await?;
    let filled = |key: &str| s[key].as_str().is_some_and(|v| !v.is_empty());
    let on = |key: &str| s[key] == json!(true);
    let plain = !filled("dashboardDomain") || (!filled("dashboardTunnelId") && !on("dashboardHttps"));
    let certificates = !filled("acmeEmail") || on("acmeStaging");
    let (jobs, no_second_factor): (bool, bool) = sqlx::query_as(
        "select exists (select from scheduler_run where last_error is not null),
           exists (select from member m join \"user\" u on u.id = m.user_id where m.organization_id = $1 and m.role in ('owner', 'admin') and not u.two_factor_enabled)",
    )
    .bind(settings::root_organization(&app.db).await?)
    .fetch_one(&app.db)
    .await?;
    Ok(Json(json!({ "jobs": jobs, "security": plain || certificates || no_second_factor })))
}

pub async fn organization(State(app): State<Shared>, InstanceAdmin(me): InstanceAdmin, Path(id): Path<String>) -> Answer {
    #[derive(FromRow, Serialize)]
    struct Named {
        id: String,
        name: String,
    }
    #[derive(FromRow, Serialize)]
    struct User {
        id: String,
        name: String,
        email: String,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct MemberRow {
        id: String,
        role: String,
        role_id: Option<String>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        user_id: String,
        name: String,
        email: String,
        image: Option<String>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Invitation {
        id: String,
        email: String,
        role: String,
        #[serde(skip)]
        role_id: Option<String>,
        #[serde(serialize_with = "iso")]
        expires_at: DateTime<Utc>,
    }
    #[derive(Serialize)]
    struct At(#[serde(serialize_with = "iso")] DateTime<Utc>);
    let (name, created_at): (String, DateTime<Utc>) =
        sqlx::query_as("select name, created_at from organization where id = $1").bind(&id).fetch_optional(&app.db).await?.ok_or_else(|| Error::not_found("Organization"))?;
    let (mut members, users, mut invitations, servers) = tokio::try_join!(
        sqlx::query_as::<_, MemberRow>(
            "select m.id, m.role, m.role_id, m.created_at, u.id as user_id, u.name, u.email, u.image from member m join \"user\" u on u.id = m.user_id
             where m.organization_id = $1 order by m.created_at",
        )
        .bind(&id)
        .fetch_all(&app.db),
        sqlx::query_as::<_, User>(
            "select id, name, email from \"user\" u where not exists (select from member m where m.user_id = u.id and m.organization_id = $1) order by name",
        )
        .bind(&id)
        .fetch_all(&app.db),
        sqlx::query_as::<_, Invitation>(
            "select id, email, coalesce(role, 'member') as role, role_id, expires_at from invitation
             where organization_id = $1 and status = 'pending' and expires_at > now() order by created_at",
        )
        .bind(&id)
        .fetch_all(&app.db),
        sqlx::query_as::<_, Named>("select id, name from server order by created_at").fetch_all(&app.db),
    )?;
    let roles = organization_roles(&app.db, &id).await?;
    let effective = |role: &str, role_id: &Option<String>| permissions::effective_role_id(role, role_id.as_deref()).to_owned();
    for m in &mut members {
        m.role_id = Some(effective(&m.role, &m.role_id));
    }
    for i in &mut invitations {
        let role_id = effective(&i.role, &i.role_id);
        i.role = roles.iter().find(|r| r.id == role_id).map_or("Viewer", |r| &r.name).to_owned();
    }
    let root = settings::root_organization(&app.db).await?.as_ref() == Some(&id);
    let root_owner = members.iter().any(|m| m.user_id == me.user.id && m.role == "owner");
    let (limits, custom) = effective_limits(&app.db, &id).await?;
    let usage = organization_usage(&app.db, &id, &limits).await?;
    let roles: Vec<Value> = roles.iter().map(|r| json!({ "id": r.id, "name": r.name, "description": r.description })).collect();
    Ok(Json(json!({
        "org": { "id": id, "name": name, "members": members.len(), "root": root, "custom": custom, "limits": limits, "usage": usage },
        "createdAt": At(created_at),
        // Root's members change here only for its owners.
        "canEdit": !root || root_owner,
        "me": me.user.id,
        "roles": roles,
        "members": members,
        "users": users,
        "invitations": invitations,
        "servers": servers,
    })))
}

pub async fn organizations(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    #[derive(FromRow, Serialize)]
    struct Server {
        id: String,
        name: String,
    }
    let orgs: Vec<(String, String, i32)> =
        sqlx::query_as("select id, name, (select count(*)::int from member m where m.organization_id = o.id) from organization o order by created_at").fetch_all(&app.db).await?;
    let servers: Vec<Server> = sqlx::query_as("select id, name from server order by created_at").fetch_all(&app.db).await?;
    let root = settings::root_organization(&app.db).await?;
    let mut list = Vec::new();
    for (id, name, members) in orgs {
        let (limits, custom) = effective_limits(&app.db, &id).await?;
        let usage = organization_usage(&app.db, &id, &limits).await?;
        list.push(json!({ "id": id, "name": name, "members": members, "root": root.as_ref() == Some(&id), "custom": custom, "limits": limits, "usage": usage }));
    }
    let defaults = settings::get(&app.db, "defaultOrgLimits").await?.unwrap_or_else(|| json!({}));
    Ok(Json(json!({ "orgs": list, "defaults": defaults, "servers": servers })))
}
