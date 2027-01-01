//! What the dashboard shows of status pages.

use axum::{
    Json as Answered,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::{FromRow, types::Json};

use super::{
    Page, iso, offers, powered_by,
    subscribers::{self, email_is_ready, masked},
    view::{Component, NOTICE, Notice, Update, check, view},
};
use crate::{
    App, Shared,
    access::{permissions::Permission, session::Member},
    common::{
        error::{Error, Result},
        settings,
    },
    machine::LOCAL,
    proxy::{best_certificate, covers},
};

/// A page covers services of any project: who sees only some does not manage it.
fn may_manage(me: &Member) -> bool {
    me.can(Permission::StatusPagesManage) && me.project_ids.is_none()
}

/// GET /api/app/page/status-pages.
pub async fn list(State(app): State<Shared>, me: Member) -> Result<Answered<Value>> {
    let mut out = Vec::new();
    for p in Page::of_organization(&app, &me.org.id).await? {
        let mut design = p.design();
        for (k, v) in [("autoIncidents", json!(true)), ("historyDays", json!(0)), ("days", json!(30))] {
            design[k] = v;
        }
        let v = view(&app, &p, &p.path(), &design).await?;
        let (components, open): (i64, i64) = sqlx::query_as(
            "select (select count(*) from status_component where page_id = $1), (select count(*) from status_notice where page_id = $1 and kind = 'incident' and resolved_at is null)",
        )
        .bind(&p.id)
        .fetch_one(&app.db)
        .await?;
        out.push(json!({
            "id": p.id, "name": p.name, "slug": p.slug, "domain": p.domain, "visibility": p.visibility, "url": p.url(&app).await?, "components": components, "openIncidents": open,
            "overall": v.overall,
        }));
    }
    let list = if out.is_empty() { Value::Null } else { json!({ "pages": out, "canManage": may_manage(&me) }) };
    Ok(Answered(json!({ "list": list, "add": may_manage(&me).then(|| json!({})) })))
}

/// GET /api/app/page/status-page/{id}.
pub async fn editor(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Result<Answered<Value>> {
    let page = Page::find(&app, &id).await?.filter(|p| p.organization_id == me.org.id).ok_or_else(|| Error::not_found("Status page"))?;
    let data = data(&app, &page).await?;
    Ok(Answered(json!({ "view": { "data": data, "canManage": may_manage(&me), "poweredBy": powered_by(&app).await } })))
}

#[derive(FromRow)]
struct Cert {
    id: String,
    name: String,
    provider: String,
    status: String,
    last_error: Option<String>,
    domains: Vec<String>,
    expires_at: Option<DateTime<Utc>>,
}

async fn data(app: &App, page: &Page) -> Result<Value> {
    let (db, base) = (&app.db, page.path());
    let design = page.design();
    let services: Vec<(String, String, String, Option<String>, Option<bool>)> = sqlx::query_as(
        "select s.id, s.name, p.name, m.status, m.enabled from service s join project p on p.id = s.project_id left join monitor m on m.service_id = s.id where p.organization_id = $1
         order by p.name, s.name, s.id",
    )
    .bind(&page.organization_id)
    .fetch_all(db)
    .await?;
    let notices: Vec<Notice> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{NOTICE} where page_id = $1 order by created_at desc, id limit 100"))).bind(&page.id).fetch_all(db).await?;
    let updates = Update::of(app, &notices).await?;
    let certificates: Vec<Cert> =
        sqlx::query_as("select id, name, provider, status, last_error, domains, expires_at from certificate where organization_id = $1 and server_id = $2 order by created_at, id")
            .bind(&page.organization_id)
            .bind(LOCAL)
            .fetch_all(db)
            .await?;
    let tunnels: Vec<(String, String, String, String)> = sqlx::query_as(
        "select t.id, t.name, t.status, a.name from cloudflare_tunnel t join cloudflare_account a on a.id = t.cloudflare_account_id
         where t.organization_id = $1 and t.server_id = $2 and t.service_id is null order by t.created_at, t.id",
    )
    .bind(&page.organization_id)
    .bind(LOCAL)
    .fetch_all(db)
    .await?;
    let certificate = match &page.domain {
        Some(domain) => {
            let best = best_certificate(app, &page.organization_id, LOCAL, domain, page.certificate_id.as_deref()).await?;
            let chosen = certificates.iter().find(|c| page.certificate_id.as_ref() == Some(&c.id));
            chosen.or_else(|| certificates.iter().find(|c| best.as_ref().is_some_and(|(id, _)| *id == c.id))).or_else(|| certificates.iter().find(|c| covers(&c.domains, domain)))
        }
        None => None,
    };
    let (templates, proxy, server_ip): (Value, String, Option<String>) =
        sqlx::query_as("select p.templates, s.proxy_kind, s.public_ip from status_page p join server s on s.id = $2 where p.id = $1")
            .bind(&page.id)
            .bind(LOCAL)
            .fetch_one(db)
            .await?;
    let channels: Vec<(String, String, String, bool)> =
        sqlx::query_as("select id, name, kind, enabled from notification_channel where organization_id = $1 order by name, id").bind(&page.organization_id).fetch_all(db).await?;
    // Always with the times: the preview has its chart as soon as the switch is on.
    let mut shown = design.clone();
    shown["showLatency"] = true.into();
    Ok(json!({
        "page": {
            "id": page.id, "name": page.name, "slug": page.slug, "domain": page.domain, "https": page.https, "tunnelId": page.tunnel_id, "certificateId": page.certificate_id,
            "visibility": page.visibility, "hasPassword": page.password_hash.is_some(), "url": page.url(app).await?,
            "dashboardUrl": format!("{}{base}", settings::public_base_url(db).await?),
        },
        "design": design,
        "logos": {
            "logo": page.logo_url(&base, false), "logoDark": page.logo_url(&base, true), "favicon": page.pictures["favicon"].as_str().map(|h| format!("{base}/icon?v={h}")),
        },
        "components": Component::of(app, &page.id).await?.into_iter()
            .map(|c| json!({ "id": c.id, "serviceId": c.service_id, "name": c.name, "description": c.description, "group": c.group_name })).collect::<Vec<_>>(),
        "services": services.into_iter()
            .map(|(id, name, project, status, enabled)| json!({ "id": id, "name": name, "project": project, "check": status.as_deref().map(|s| check(enabled == Some(true), s)) })).collect::<Vec<_>>(),
        "notices": notices.iter().map(|n| json!({
            "id": n.id, "kind": n.kind, "title": n.title, "impact": n.impact, "state": n.state, "componentIds": n.component_ids.0, "startsAt": n.starts_at.map(iso), "endsAt": n.ends_at.map(iso),
            "resolvedAt": n.resolved_at.map(iso), "postmortem": n.postmortem, "createdAt": iso(n.created_at),
            "updates": updates.iter().filter(|u| u.notice_id == n.id).map(|u| json!({ "id": u.id, "state": u.state, "body": u.body, "at": iso(u.created_at) })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "view": view(app, page, &base, &shown).await?,
        "templates": templates,
        "subscribers": rows(app, &page.id, None, None, 0).await?,
        "subscriberCounts": counts(app, &page.id).await?,
        "channels": channels.into_iter().map(|(id, name, kind, enabled)| json!({ "id": id, "name": name, "kind": kind, "enabled": enabled })).collect::<Vec<_>>(),
        "emailReady": email_is_ready(app).await?,
        "subscribe": offers(&page.subscribe),
        "subscribeOptions": subscribers::options(app, page).await?,
        "teamChannelIds": page.team_channel_ids.0,
        "domain": {
            "serverIp": server_ip, "proxy": proxy, "acme": settings::text(db, "acmeEmail").await?.is_some(),
            "certificate": certificate.map(|c| json!({ "name": c.name, "status": c.status, "error": c.last_error })),
            "certificates": certificates.iter().map(|c| json!({
                "id": c.id, "name": c.name, "provider": c.provider, "status": c.status, "domains": c.domains, "expiresAt": c.expires_at.map(iso),
            })).collect::<Vec<_>>(),
            "tunnels": tunnels.into_iter().map(|(id, name, status, account)| json!({ "id": id, "name": name, "status": status, "account": account })).collect::<Vec<_>>(),
        },
    }))
}

const AT_ONCE: i64 = 25;

/// Subscribers, the newest first. A search looks at email addresses: those of webhooks are sealed.
pub async fn rows(app: &App, page_id: &str, search: Option<&str>, kind: Option<&str>, offset: i64) -> sqlx::Result<Value> {
    #[derive(FromRow)]
    struct Row {
        id: String,
        kind: String,
        target: String,
        component_ids: Json<Vec<String>>,
        confirmed: bool,
        failures: i32,
        last_error: Option<String>,
        last_sent_at: Option<DateTime<Utc>>,
        created_at: DateTime<Utc>,
    }
    let like = search.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty()).map(|q| format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    let mut all: Vec<Row> = sqlx::query_as(
        "select id, kind, target, component_ids, confirmed, failures, last_error, last_sent_at, created_at from status_subscriber
         where page_id = $1 and ($2::text is null or kind = $2) and ($3::text is null or (kind = 'email' and target ilike $3)) order by created_at desc, id limit $4 offset $5",
    )
    .bind(page_id)
    .bind(kind)
    .bind(like)
    .bind(AT_ONCE + 1)
    .bind(offset)
    .fetch_all(&app.db)
    .await?;
    let has_more = all.len() > AT_ONCE as usize;
    all.truncate(AT_ONCE as usize);
    let rows: Vec<Value> = all
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id, "kind": r.kind, "target": masked(app, &r.kind, &r.target), "componentIds": r.component_ids.0, "confirmed": r.confirmed, "failures": r.failures, "lastError": r.last_error,
                "lastSentAt": r.last_sent_at.map(iso), "createdAt": iso(r.created_at),
            })
        })
        .collect();
    Ok(json!({ "offset": offset, "hasMore": has_more, "rows": rows }))
}

async fn counts(app: &App, page_id: &str) -> sqlx::Result<Value> {
    let all: Vec<(String, bool, i64)> =
        sqlx::query_as("select kind, confirmed, count(*) from status_subscriber where page_id = $1 group by kind, confirmed").bind(page_id).fetch_all(&app.db).await?;
    let sum = |confirmed: bool| all.iter().filter(|(_, c, _)| *c == confirmed).map(|(.., n)| n).sum::<i64>();
    let by_kind: Map<String, Value> = all.iter().filter(|(_, c, _)| *c).map(|(k, _, n)| (k.clone(), json!(n))).collect();
    Ok(json!({ "confirmed": sum(true), "pending": sum(false), "byKind": by_kind }))
}
