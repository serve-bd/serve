//! The API's routes of status pages: incidents and maintenance from scripts, and the pages themselves. The rules are
//! the dashboard's.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use super::over;
use crate::{
    api::router::{Done, Req, bad, status},
    common::error::{Error, Result},
    status::{Page, design},
};

/* Pages */

async fn page(c: &Req) -> Result<Page> {
    Page::find(&c.app, c.param("pageId")).await?.filter(|p| p.organization_id == c.auth.organization_id).ok_or_else(|| Error::not_found("Status page"))
}

/// A page shows services of any project: who sees only some does not manage it.
async fn managed(c: &Req) -> Result<Page> {
    all_projects(c)?;
    page(c).await
}

fn all_projects(c: &Req) -> Result<()> {
    if c.auth.project_ids.is_none() { Ok(()) } else { Err(status(403, "Status pages span every project: only tokens with access to all projects manage them.")) }
}

/// With its settings, and never the mark of its password nor the pictures.
async fn view(c: &Req, id: &str) -> Result<Value> {
    let p = Page::find(&c.app, id).await?.filter(|p| p.organization_id == c.auth.organization_id).ok_or_else(|| Error::not_found("Status page"))?;
    let more = c.row("select images, created_at as \"createdAt\", updated_at as \"updatedAt\" from status_page where id = $1", &[id], "Status page").await?;
    let images: Map<String, Value> = more["images"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), if v.is_object() { json!({ "hash": v["hash"], "mime": v["mime"] }) } else { Value::Null }))
        .collect();
    Ok(json!({
        "id": p.id, "name": p.name, "slug": p.slug, "url": p.url(&c.app).await?, "domain": p.domain, "https": p.https, "tunnelId": p.tunnel_id, "certificateId": p.certificate_id,
        "visibility": p.visibility, "hasPassword": p.password_hash.as_ref().is_some_and(|h| !h.is_empty()), "design": without_logos(p.design()), "images": images, "subscribe": p.subscribe,
        "teamChannelIds": p.team_channel_ids, "createdAt": more["createdAt"], "updatedAt": more["updatedAt"],
    }))
}

/// The dashboard uploads those.
fn without_logos(mut design: Value) -> Value {
    if let Some(o) = design.as_object_mut() {
        o.shift_remove("logo");
        o.shift_remove("logoDark");
    }
    design
}

async fn answer(c: &Req, id: &str) -> Done {
    Ok(json!({ "statusPage": view(c, id).await? }).into())
}

pub async fn list(c: &Req) -> Done {
    let mut out = Vec::new();
    for p in Page::of_organization(&c.app, &c.auth.organization_id).await? {
        out.push(json!({ "id": p.id, "name": p.name, "slug": p.slug, "domain": p.domain, "visibility": p.visibility, "url": p.url(&c.app).await? }));
    }
    Ok(json!({ "statusPages": out }).into())
}

pub async fn create(c: &Req) -> Done {
    all_projects(c)?;
    let made = c.act("status-pages/createStatusPage", vec![c.body.clone()]).await?;
    answer(c, made["id"].as_str().unwrap_or_default()).await
}

pub async fn one(c: &Req) -> Done {
    answer(c, &managed(c).await?.id).await
}

pub async fn update(c: &Req) -> Done {
    let p = managed(c).await?;
    let usual = without_logos(design(&Value::Null));
    let known = usual.as_object().cloned().unwrap_or_default();
    if c.body["design"].as_object().into_iter().flatten().any(|(k, _)| !known.contains_key(k)) {
        return Err(bad(format!("body.design: Unknown field. design takes: {}", known.keys().cloned().collect::<Vec<_>>().join(", "))));
    }
    let pick = |k: &str, now: &str| c.body[k].as_str().unwrap_or(now).to_owned();
    let next = json!({ "name": pick("name", &p.name), "slug": pick("slug", &p.slug), "design": over(without_logos(p.design()), &c.body["design"]) });
    c.act("status-pages/saveStatusPage", vec![json!(p.id), next]).await?;
    answer(c, &p.id).await
}

pub async fn delete(c: &Req) -> Done {
    let p = managed(c).await?;
    c.act("status-pages/deleteStatusPage", vec![json!(p.id)]).await?;
    Ok(json!({ "deleted": true }).into())
}

pub async fn set_domain(c: &Req) -> Done {
    let (p, b) = (managed(c).await?, &c.body);
    let next = json!({ "domain": b["domain"].as_str().unwrap_or_default(), "https": b["https"], "tunnelId": b["tunnelId"], "certificateId": b["certificateId"] });
    // A DNS record that could not be made is said, and not hidden.
    let done = c.act("status-pages/setStatusDomain", vec![json!(p.id), next]).await?;
    Ok(over(json!({ "statusPage": view(c, &p.id).await? }), &done).into())
}

pub async fn set_visibility(c: &Req) -> Done {
    let p = managed(c).await?;
    c.act("status-pages/setStatusVisibility", vec![json!(p.id), c.body.clone()]).await?;
    answer(c, &p.id).await
}

pub async fn set_subscriptions(c: &Req) -> Done {
    let p = managed(c).await?;
    c.act("status-pages/saveStatusSubscriptions", vec![json!(p.id), c.body.clone()]).await?;
    answer(c, &p.id).await
}

/* Components */

async fn component(c: &Req, id: &str) -> Result<Value> {
    let sql = "select id, name, description, group_name as \"group\", service_id as \"serviceId\", position from status_component where id = $1 and page_id = $2";
    c.row(sql, &[id, c.param("pageId")], "Component").await
}

pub async fn components(c: &Req) -> Done {
    let p = page(c).await?;
    let sql = "select id, name, group_name as \"group\", service_id as \"serviceId\" from status_component where page_id = $1 order by position";
    Ok(json!({ "components": c.rows(sql, &[&p.id]).await? }).into())
}

pub async fn add_component(c: &Req) -> Done {
    let p = managed(c).await?;
    let made = c.act("status-pages/addStatusComponent", vec![json!(p.id), c.body.clone()]).await?;
    Ok(json!({ "component": component(c, made["id"].as_str().unwrap_or_default()).await? }).into())
}

pub async fn order_components(c: &Req) -> Done {
    let p = managed(c).await?;
    c.act("status-pages/reorderStatusComponents", vec![json!(p.id), c.body["ids"].clone()]).await?;
    Ok(json!({ "ok": true }).into())
}

pub async fn change_component(c: &Req) -> Done {
    managed(c).await?;
    let id = c.param("componentId");
    let now = component(c, id).await?;
    let saved = json!({ "name": now["name"], "serviceId": now["serviceId"], "description": now["description"], "group": now["group"] });
    c.act("status-pages/updateStatusComponent", vec![id.into(), over(saved, &c.body)]).await?;
    Ok(json!({ "component": component(c, id).await? }).into())
}

pub async fn remove_component(c: &Req) -> Done {
    managed(c).await?;
    let id = c.param("componentId");
    component(c, id).await?;
    c.act("status-pages/removeStatusComponent", vec![id.into()]).await?;
    Ok(json!({ "deleted": true }).into())
}

/* Incidents and maintenance */

/// Those of a page, newest first, each with its updates. `id`: only this one.
async fn all_notices(c: &Req, page_id: &str, id: Option<&str>, limit: i64) -> Result<Vec<Value>> {
    let sql = "select n.id, n.kind, n.title, n.impact, case when n.kind = 'incident' then n.state end as state, n.component_ids as \"componentIds\", n.starts_at as \"startsAt\", n.ends_at as \"endsAt\",
         n.resolved_at as \"resolvedAt\", n.postmortem, n.created_at as \"createdAt\",
         (select coalesce(json_agg(json_build_object('state', u.state, 'body', u.body, 'createdAt', to_char(u.created_at at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')) order by u.created_at), '[]')
          from status_notice_update u where u.notice_id = n.id) as updates
       from status_notice n where n.page_id = $1 and ($2 = '' or n.id = $2) order by n.created_at desc limit $3::bigint";
    c.rows(sql, &[page_id, id.unwrap_or_default(), &limit.to_string()]).await
}

async fn notice(c: &Req, id: &str) -> Result<Value> {
    all_notices(c, c.param("pageId"), Some(id), 1).await?.pop().ok_or_else(|| Error::not_found("Incident"))
}

pub async fn notices(c: &Req) -> Done {
    let p = page(c).await?;
    let mut all = all_notices(c, &p.id, None, c.query["limit"].as_i64().unwrap_or(50).clamp(1, 200)).await?;
    if c.query["open"] == "true" {
        let is_ahead = |v: &Value| v.as_str().is_none_or(|t| t.parse::<DateTime<Utc>>().is_ok_and(|t| t > Utc::now()));
        all.retain(|n| n["resolvedAt"].is_null() && (n["kind"] == "incident" || is_ahead(&n["endsAt"])));
    }
    Ok(json!({ "incidents": all }).into())
}

/// Whom to tell, as the action takes it.
fn with_readers(c: &Req, keys: &[&str]) -> Value {
    let mut out: Map<String, Value> = keys.iter().map(|k| ((*k).to_owned(), c.body[*k].clone())).collect();
    for (k, from) in [("notify", "notify"), ("kinds", "subscriberTypes"), ("channels", "channels")] {
        out.insert(k.into(), c.body[from].clone());
    }
    out.into()
}

pub async fn create_notice(c: &Req) -> Done {
    let p = page(c).await?;
    let input = with_readers(c, &["kind", "title", "body", "impact", "state", "componentIds", "startsAt", "endsAt"]);
    let made = c.act("status-pages/createStatusNotice", vec![json!(p.id), input]).await?;
    Ok(notice(c, made["id"].as_str().unwrap_or_default()).await?.into())
}

/// A notice of the page that the path names: one of another page is not found here.
async fn own_notice(c: &Req) -> Result<Value> {
    page(c).await?;
    notice(c, c.param("incidentId")).await
}

pub async fn add_update(c: &Req) -> Done {
    own_notice(c).await?;
    let id = c.param("incidentId");
    c.act("status-pages/addStatusUpdate", vec![id.into(), with_readers(c, &["state", "body"])]).await?;
    Ok(notice(c, id).await?.into())
}

pub async fn change_notice(c: &Req) -> Done {
    let now = own_notice(c).await?;
    let id = c.param("incidentId");
    let saved = json!({ "title": now["title"], "impact": now["impact"], "componentIds": now["componentIds"], "startsAt": now["startsAt"], "endsAt": now["endsAt"] });
    c.act("status-pages/editStatusNotice", vec![id.into(), over(saved, &c.body)]).await?;
    Ok(notice(c, id).await?.into())
}

pub async fn delete_notice(c: &Req) -> Done {
    own_notice(c).await?;
    c.act("status-pages/deleteStatusNotice", vec![c.param("incidentId").into()]).await?;
    Ok(json!({ "deleted": true }).into())
}

/* Subscribers */

pub async fn subscribers(c: &Req) -> Done {
    let p = managed(c).await?;
    let mut found = c.act("status-pages/listStatusSubscribers", vec![json!(p.id), c.query.clone()]).await?;
    let rows = found.as_object_mut().and_then(|o| o.shift_remove("rows")).unwrap_or_default();
    Ok(over(json!({ "subscribers": rows }), &found).into())
}

pub async fn remove_subscriber(c: &Req) -> Done {
    let (p, id) = (managed(c).await?, c.param("subscriberId"));
    c.row("select id from status_subscriber where id = $1 and page_id = $2", &[id, &p.id], "Subscriber").await?;
    c.act("status-pages/removeStatusSubscriber", vec![id.into()]).await?;
    Ok(json!({ "deleted": true }).into())
}
