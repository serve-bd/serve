//! The overview: the member's own page of widgets, and the project pages made of the same widgets.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{TimeDelta, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::{
    data,
    layout::{Kind, Layout, Widget},
    metrics,
    project::{Project, recent_deployments},
    widgets,
};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    common::error::{Answer, Error, Result},
};

pub async fn overview(State(app): State<Shared>, me: Member) -> Answer {
    let saved: Option<Value> =
        sqlx::query_scalar("select layout from dashboard_layout where user_id = $1 and organization_id = $2").bind(&me.user.id).bind(&me.org.id).fetch_optional(&app.db).await?;
    let layout = Layout::from_saved(saved);
    let shown: Vec<&Widget> = layout.widgets().collect();
    let deploys = shown.iter().filter(|w| w.r#type == Kind::Deploys).map(|w| w.limit()).max();
    // Days of deploy history the widgets need: the calendar's period, or 30 days for the success rate.
    let days = shown.iter().filter_map(|w| match w.r#type {
        Kind::Activity => Some(w.options.weeks.unwrap_or(26) * 7 + 7),
        Kind::Glance => Some(30),
        _ => None,
    });
    let projects = data::summaries(&app.db, &me.org.id, me.project_ids.as_deref()).await?;
    let more = widgets::load(&app.db, &me, &shown, &projects).await?;
    let deployments = match deploys {
        Some(n) => recent_deployments(&app.db, &me, None, n).await?,
        None => Vec::new(),
    };
    let buckets = match days.max() {
        Some(days) => deploy_buckets(&app.db, &me, days).await?,
        None => Vec::new(),
    };
    Ok(Json(json!({
        "layout": layout,
        "data": {
            "userName": me.user.name,
            "canCreate": me.can(Permission::ProjectsManage),
            "projects": projects,
            "servers": server_cards(&app.db, &me).await?,
            "deployments": deployments,
            "buckets": buckets,
            "more": more,
        },
    })))
}

/// Deployments per hour over the last `days`: the browser puts each hour on its own local day.
async fn deploy_buckets(db: &PgPool, me: &Member, days: i64) -> Result<Vec<Value>> {
    let rows: Vec<(i64, i32, i32)> = sqlx::query_as(
        "select extract(epoch from date_trunc('hour', d.created_at))::int8 * 1000 as t, count(*)::int, (count(*) filter (where d.status = 'failed'))::int
         from deployment d join service s on s.id = d.service_id join project p on p.id = s.project_id
         where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) and d.created_at >= $3 group by 1 order by 1",
    )
    .bind(&me.org.id)
    .bind(&me.project_ids)
    .bind(Utc::now() - TimeDelta::days(days))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(|(t, n, failed)| json!({ "t": t, "n": n, "failed": failed })).collect())
}

/// The servers a member manages, and those every member sees: owned by or shared with the
/// organization, with only its services and no address.
async fn server_cards(db: &PgPool, me: &Member) -> Result<Vec<Value>> {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Server {
        id: String,
        name: String,
        host: String,
        is_local: bool,
        status: String,
        metrics_enabled: bool,
        services: i32,
        running: i32,
        #[serde(skip)]
        own_services: i32,
        #[serde(skip)]
        own_running: i32,
        #[serde(skip)]
        owned: bool,
        /// Its own, or shared with it.
        #[serde(skip)]
        allowed: bool,
    }
    let servers: Vec<Server> = sqlx::query_as(
        "select v.id, v.name, v.host, v.is_local, v.status, v.metrics_enabled, coalesce(v.owner_organization_id = $1, false) as owned,
           coalesce(v.owner_organization_id = $1, false) or v.organization_ids is null or $1 = any(v.organization_ids) as allowed,
           count(s.id)::int as services, (count(s.id) filter (where s.status = 'running' or s.up_during_deploy))::int as running,
           (count(s.id) filter (where p.organization_id = $1))::int as own_services,
           (count(s.id) filter (where p.organization_id = $1 and (s.status = 'running' or s.up_during_deploy)))::int as own_running
         from server v left join service s on s.server_id = v.id left join project p on p.id = s.project_id
         group by v.id order by v.is_local desc, v.created_at",
    )
    .bind(&me.org.id)
    .fetch_all(db)
    .await?;
    let mut out = Vec::new();
    for mut s in servers {
        let managed = if me.is_root {
            me.is_instance_admin || (me.is_admin && s.owned)
        } else if s.owned {
            me.is_admin || me.is_instance_admin
        } else {
            me.is_instance_admin && s.allowed
        };
        if !managed && !s.allowed {
            continue;
        }
        if !managed {
            s.host = "Shared with this organization".into();
            s.services = s.own_services;
            s.running = s.own_running;
        }
        let series = if s.metrics_enabled { metrics::series(db, &metrics::server_scope(&s.id), 6, 48).await? } else { Vec::new() };
        let mut card = json!(s);
        card["series"] = json!(series);
        out.push(card);
    }
    Ok(out)
}

/// A project's page of widgets about it alone.
pub async fn project_widgets(State(app): State<Shared>, me: Member, Path((id, page)): Path<(String, String)>) -> Answer {
    let project = Project::open(&app.db, &me, &id).await?;
    let kinds: &[(Kind, &str)] = match page.as_str() {
        "tasks" => &[(Kind::Tasks, "tasks")],
        "backups" => {
            me.need(Permission::DatabasesBackups)?;
            &[(Kind::Backups, "backups")]
        }
        "usage" => &[(Kind::Traffic, "traffic"), (Kind::Busiest, "busiest"), (Kind::Storage, "storage"), (Kind::Builds, "builds")],
        _ => return Err(Error::not_found("Page")),
    };
    let mut summaries = data::summaries(&app.db, &me.org.id, Some(std::slice::from_ref(&project.id))).await?;
    let environments: Vec<(String, String)> =
        sqlx::query_as("select s.id, e.name from service s join environment e on e.id = s.environment_id where s.project_id = $1").bind(&project.id).fetch_all(&app.db).await?;
    // The same service in two environments has the same name: then each says where it is.
    let of_service: HashMap<&str, &str> = environments.iter().map(|(id, name)| (id.as_str(), name.as_str())).collect();
    if of_service.values().collect::<std::collections::HashSet<_>>().len() > 1 {
        for s in summaries.iter_mut().flat_map(|p| &mut p.services) {
            s.name = format!("{} ({})", s.name, of_service.get(s.id.as_str()).copied().unwrap_or_default());
        }
    }
    let shown: Vec<Widget> = kinds.iter().map(|(kind, id)| Widget::new(*kind, id)).collect();
    let data = widgets::load(&app.db, &me, &shown.iter().collect::<Vec<_>>(), &summaries).await?;
    Ok(Json(json!({ "project": { "id": project.id, "name": project.name }, "data": data })))
}
