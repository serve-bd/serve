//! Activity, tags, members, roles and usage of the open organization.

use std::collections::{HashMap, HashSet};

use axum::{Json, extract::State};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use crate::{
    Shared,
    access::{
        permissions::{self, Permission},
        session::Member,
    },
    api::{iso, iso_opt, org::organization_roles},
    common::{
        error::{Answer, Result},
        settings,
    },
};

pub async fn activity(State(app): State<Shared>, me: Member) -> Answer {
    Ok(Json(json!({ "items": activity_items(&app.db, &me, None).await? })))
}

/// The newest entries of the organization, or of one project, with a link to what they are about.
pub async fn activity_items(db: &PgPool, me: &Member, project_id: Option<&str>) -> Result<Value> {
    #[derive(FromRow)]
    struct Row {
        id: String,
        message: String,
        project_id: Option<String>,
        target_id: Option<String>,
        created_at: DateTime<Utc>,
        user_name: Option<String>,
        /// The project the service is in now; None for other entries and deleted services.
        service_in: Option<String>,
        project_lives: bool,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Item {
        id: String,
        message: String,
        user_name: Option<String>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        href: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select a.id, a.message, a.project_id, a.target_id, a.created_at, u.name as user_name, e.project_id as service_in, p.id is not null as project_lives
         from activity a
         left join \"user\" u on u.id = a.user_id
         left join service s on a.target_type = 'service' and s.id = a.target_id
         left join environment e on e.id = s.environment_id
         left join project p on p.id = a.project_id and p.organization_id = a.organization_id
         where a.organization_id = $1 and ($2::text[] is null or a.project_id is null or a.project_id = any($2)) and ($3::text is null or a.project_id = $3)
         order by a.created_at desc limit 200",
    )
    .bind(&me.org.id)
    .bind(&me.project_ids)
    .bind(project_id)
    .fetch_all(db)
    .await?;
    let items: Vec<Item> = rows
        .into_iter()
        .map(|r| {
            let service = r.service_in.filter(|p| me.can_access_project(p)).zip(r.target_id).map(|(project, id)| format!("/projects/{project}/services/{id}"));
            let project = r.project_id.filter(|p| r.project_lives && me.can_access_project(p)).map(|p| format!("/projects/{p}"));
            Item { id: r.id, message: r.message, user_name: r.user_name, created_at: r.created_at, href: service.or(project) }
        })
        .collect();
    Ok(json!(items))
}

pub async fn tags(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow)]
    struct Tag {
        id: String,
        name: String,
        color: String,
        deploy_secret: String,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Link {
        tag_id: String,
        id: String,
        name: String,
        r#type: String,
        status: String,
        project_id: String,
        project: String,
        environment: String,
    }
    let (tags, links) = tokio::try_join!(
        sqlx::query_as::<_, Tag>("select id, name, color, deploy_secret from tag where organization_id = $1 order by name").bind(&me.org.id).fetch_all(&app.db),
        sqlx::query_as::<_, Link>(
            "select st.tag_id, s.id, s.name, s.type, s.status, s.project_id, p.name as project, e.name as environment
             from service_tag st join tag t on t.id = st.tag_id join service s on s.id = st.service_id
             join project p on p.id = s.project_id join environment e on e.id = s.environment_id
             where t.organization_id = $1 and ($2::text[] is null or p.id = any($2)) order by p.name, s.name",
        )
        .bind(&me.org.id)
        .bind(&me.project_ids)
        .fetch_all(&app.db),
    )?;
    // Tags span every project, and a hook deploys all of a tag's services: members limited to some projects only use them.
    let can_manage = me.can(Permission::ServicesManage) && me.project_ids.is_none();
    // The hook carries its secret and deploys: only for members who may do both and see secrets.
    let can_see_hook = can_manage && me.can(Permission::ServicesDeploy) && me.can(Permission::VariablesViewSecrets);
    let base = settings::public_base_url(&app.db).await?;
    let tags: Vec<Value> = tags
        .iter()
        .map(|t| {
            json!({
                "id": t.id,
                "name": t.name,
                "color": t.color,
                "hook": can_see_hook.then(|| format!("{base}/api/deploy-hooks/tags/{}?token={}", t.id, t.deploy_secret)),
                "services": links.iter().filter(|l| l.tag_id == t.id).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(Json(json!({ "canManage": can_manage, "canDeploy": me.can(Permission::ServicesDeploy), "tags": tags })))
}

pub async fn settings(me: Member) -> Answer {
    Ok(Json(json!({ "org": { "id": me.org.id, "name": me.org.name, "slug": me.org.slug }, "role": me.role, "isRoot": me.is_root })))
}

pub async fn members(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow)]
    struct Row {
        id: String,
        role: String,
        role_id: Option<String>,
        project_ids: Option<Vec<String>>,
        created_at: DateTime<Utc>,
        user_id: String,
        name: String,
        email: String,
        image: Option<String>,
        two_factor: bool,
        passkey: bool,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Shown {
        id: String,
        role: String,
        role_id: String,
        project_ids: Option<Vec<String>>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        user_id: String,
        name: String,
        email: String,
        image: Option<String>,
        sign_in: Option<Value>,
    }
    #[derive(FromRow)]
    struct InvitationRow {
        id: String,
        email: String,
        role: Option<String>,
        role_id: Option<String>,
        expires_at: DateTime<Utc>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Invitation {
        id: String,
        email: String,
        role_id: String,
        #[serde(serialize_with = "iso")]
        expires_at: DateTime<Utc>,
    }
    #[derive(FromRow, Serialize)]
    struct Project {
        id: String,
        name: String,
    }
    let can_manage = me.can(Permission::MembersManage);
    let (members, invitations, projects) = tokio::try_join!(
        sqlx::query_as::<_, Row>(
            "select m.id, m.role, m.role_id, m.project_ids, m.created_at, u.id as user_id, u.name, u.email, u.image, u.two_factor_enabled as two_factor,
               exists (select from passkey k where k.user_id = u.id) as passkey
             from member m join \"user\" u on u.id = m.user_id where m.organization_id = $1 order by m.created_at",
        )
        .bind(&me.org.id)
        .fetch_all(&app.db),
        // Invite links are credentials: only roles that manage members see them.
        sqlx::query_as::<_, InvitationRow>(
            "select id, email, role, role_id, expires_at from invitation
             where $2 and organization_id = $1 and status = 'pending' and expires_at > now() order by created_at",
        )
        .bind(&me.org.id)
        .bind(can_manage)
        .fetch_all(&app.db),
        // A member limited to some projects only hands out those.
        sqlx::query_as::<_, Project>("select id, name from project where organization_id = $1 and ($2::text[] is null or id = any($2)) order by name")
            .bind(&me.org.id)
            .bind(&me.project_ids)
            .fetch_all(&app.db),
    )?;
    let members: Vec<Shown> = members
        .into_iter()
        .map(|m| Shown {
            role_id: permissions::effective_role_id(&m.role, m.role_id.as_deref()).to_owned(),
            project_ids: m.project_ids.filter(|ids| m.role == "member" && !ids.is_empty()),
            // How each member signs in beyond a password: shown to those who manage members.
            sign_in: can_manage.then(|| json!({ "twoFactor": m.two_factor, "passkey": m.passkey })),
            id: m.id,
            role: m.role,
            created_at: m.created_at,
            user_id: m.user_id,
            name: m.name,
            email: m.email,
            image: m.image,
        })
        .collect();
    let invitations: Vec<Invitation> = invitations
        .into_iter()
        .map(|i| Invitation {
            role_id: permissions::effective_role_id(i.role.as_deref().unwrap_or("member"), i.role_id.as_deref()).to_owned(),
            id: i.id,
            email: i.email,
            expires_at: i.expires_at,
        })
        .collect();
    Ok(Json(json!({
        "baseUrl": settings::public_base_url(&app.db).await?,
        "emailEnabled": settings::email_configured(&app.db).await?,
        "canResetPasswords": me.is_instance_admin,
        "addsDirectly": me.is_instance_admin,
        "me": me.user.id,
        "myRoleId": me.role_id,
        "myPermissions": me.permissions,
        "canManage": can_manage,
        "roles": organization_roles(&app.db, &me.org.id).await?,
        "projects": projects,
        "members": members,
        "invitations": invitations,
    })))
}

pub async fn roles(State(app): State<Shared>, me: Member) -> Answer {
    let members: Vec<(String, Option<String>)> = sqlx::query_as("select role, role_id from member where organization_id = $1").bind(&me.org.id).fetch_all(&app.db).await?;
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for (role, role_id) in &members {
        *counts.entry(permissions::effective_role_id(role, role_id.as_deref())).or_default() += 1;
    }
    let mut roles = Vec::new();
    for role in organization_roles(&app.db, &me.org.id).await? {
        let n = counts.get(role.id.as_str()).copied().unwrap_or(0);
        let mut shown = json!(role);
        shown["members"] = json!(n);
        roles.push(shown);
    }
    Ok(Json(json!({ "roles": roles, "canEdit": me.is_admin })))
}

pub async fn usage(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(Serialize)]
    struct At(#[serde(serialize_with = "iso_opt")] Option<DateTime<Utc>>);
    let (limits, _) = effective_limits(&app.db, &me.org.id).await?;
    let usage = organization_usage(&app.db, &me.org.id, &limits).await?;
    let measured: Option<Option<DateTime<Utc>>> =
        sqlx::query_scalar("select disk_measured_at from organization_limit where organization_id = $1").bind(&me.org.id).fetch_optional(&app.db).await?;
    Ok(Json(json!({ "limits": limits, "usage": usage, "diskMeasuredAt": At(measured.flatten()), "canManageLimits": me.is_instance_admin })))
}

/// The limits an organization has, and whether they are its own.
pub async fn effective_limits(db: &PgPool, organization_id: &str) -> Result<(Value, bool)> {
    let own: Option<(bool, Value)> = sqlx::query_as("select custom, limits from organization_limit where organization_id = $1").bind(organization_id).fetch_optional(db).await?;
    if let Some((true, limits)) = own {
        return Ok((limits, true));
    }
    // Else the instance's defaults; none for Root.
    if settings::root_organization(db).await?.as_deref() == Some(organization_id) {
        return Ok((json!({}), false));
    }
    Ok((settings::get(db, "defaultOrgLimits").await?.filter(Value::is_object).unwrap_or_else(|| json!({})), false))
}

/// What an organization uses of every limit.
pub async fn organization_usage(db: &PgPool, organization_id: &str, limits: &Value) -> Result<Value> {
    #[derive(FromRow)]
    struct Service {
        r#type: String,
        runtime: Value,
        distribution: Option<Value>,
        server_id: String,
    }
    #[derive(FromRow)]
    struct Counts {
        projects: i32,
        domains: i32,
        builds: i32,
        backup_bytes: f64,
        disk_bytes: f64,
        own_servers: i32,
    }
    let (services, counts) = tokio::try_join!(
        sqlx::query_as::<_, Service>("select s.type, s.runtime, s.distribution, s.server_id from service s join project p on p.id = s.project_id where p.organization_id = $1")
            .bind(organization_id)
            .fetch_all(db),
        sqlx::query_as::<_, Counts>(
            "with mine as (select s.id from service s join project p on p.id = s.project_id where p.organization_id = $1)
             select (select count(*)::int from project where organization_id = $1) as projects,
               (select count(*)::int from domain where service_id in (select id from mine)) as domains,
               (select count(*)::int from deployment where service_id in (select id from mine) and status in ('building', 'deploying')) as builds,
               (select coalesce(sum(size), 0)::float8 from backup where service_id in (select id from mine) and status = 'success') as backup_bytes,
               coalesce((select disk_bytes::float8 from organization_limit where organization_id = $1), 0) as disk_bytes,
               (select count(*)::int from server where owner_organization_id = $1) as own_servers",
        )
        .bind(organization_id)
        .fetch_one(db),
    )?;
    let (mut cpu, mut memory) = (0.0, 0.0);
    for s in &services {
        let (c, m) = reservation(&s.r#type, &s.runtime, s.distribution.as_ref(), limits);
        cpu += c;
        memory += m;
    }
    let of_type = |t: &str| services.iter().filter(|s| s.r#type == t).count();
    Ok(json!({
        "projects": counts.projects,
        "services": services.len(),
        "apps": of_type("app"),
        "compose": of_type("compose"),
        "databases": of_type("database"),
        "domains": counts.domains,
        "cpu": number((cpu * 100.0).round() / 100.0),
        "memory": number(memory),
        "disk": number(counts.disk_bytes / 1e9),
        "backupStorage": number(counts.backup_bytes / 1e9),
        "concurrentBuilds": counts.builds,
        "servers": services.iter().map(|s| &s.server_id).collect::<HashSet<_>>().len(),
        "ownServers": counts.own_servers,
    }))
}

/// CPU cores and memory (MB) a service counts as: its limits times its containers. Without its own
/// limit it counts as the default when that limit applies.
pub fn reservation(kind: &str, runtime: &Value, distribution: Option<&Value>, limits: &Value) -> (f64, f64) {
    let one = |own: &str, limit: &str, default: &str, fallback: f64| {
        let applies = !limits[limit].is_null();
        runtime[own].as_f64().unwrap_or_else(|| if applies { limits[default].as_f64().unwrap_or(fallback) } else { 0.0 })
    };
    let copies = if kind == "app" {
        let replicas = runtime["replicas"].as_f64().filter(|n| *n != 0.0).unwrap_or(1.0).clamp(1.0, 20.0);
        let extra = distribution.and_then(|d| d["extraServerIds"].as_array()).map_or(0, Vec::len);
        replicas * (1 + extra) as f64
    } else {
        1.0
    };
    (one("cpuLimit", "cpu", "defaultCpu", 0.5) * copies, one("memoryLimit", "memory", "defaultMemory", 512.0) * copies)
}

/// A number as JavaScript writes it: 2, not 2.0.
pub fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 { json!(n as i64) } else { json!(n) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_count_every_container() {
        let limits = json!({ "cpu": 8, "memory": 4096, "defaultCpu": 0.25 });
        let on = json!({ "extraServerIds": ["a", "b"] });
        assert_eq!(reservation("app", &json!({ "replicas": 2, "cpuLimit": 1 }), Some(&on), &limits), (6.0, 3072.0));
        assert_eq!(reservation("database", &json!({ "replicas": 5 }), None, &limits), (0.25, 512.0));
        assert_eq!(reservation("app", &json!({ "replicas": 0 }), None, &json!({})), (0.0, 0.0));
        assert_eq!(number(2.0), json!(2));
    }
}
