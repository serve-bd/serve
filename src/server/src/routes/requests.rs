//! Requests to a service's domains: counts, single ones, and those that come in now.

use std::{collections::HashMap, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, Uri},
    response::{Response, sse::Event},
};
use chrono::{TimeDelta, Utc};
use futures_util::{StreamExt, future::join_all, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;
use tokio::{sync::mpsc, time::Instant};
use url::form_urlencoded;

use super::{Query, service};
use crate::{
    Shared,
    access::{
        permissions::Permission,
        session::{self, Member},
    },
    common::{error::Result, sse},
    dashboard::{Service, request_log_config},
    docker::exec::{self, How},
    monitoring::request_log::{self, Access, Filter, Keeper, Keepers, Kept},
    proxy::paths,
};

/* Counts */

#[derive(Deserialize)]
pub struct Hours {
    hours: Option<String>,
}

const BUCKETS: i64 = 96;

pub async fn series(State(app): State<Shared>, me: Member, Path(id): Path<String>, Query(q): Query<Hours>) -> Result<Json<Value>> {
    #[derive(FromRow)]
    struct Row {
        t: i64,
        requests: i64,
        s2xx: i64,
        s3xx: i64,
        s4xx: i64,
        s5xx: i64,
        bytes: i64,
        ms: f64,
        max_ms: i64,
    }
    let s = service(&app, &me, &id, Some(Permission::LogsView)).await?;
    let hours = q.hours.and_then(|h| h.parse::<f64>().ok()).filter(|h| h.is_finite()).unwrap_or(24.0).clamp(1.0, 720.0);
    let step = ((hours * 3600.0) as i64 / BUCKETS).max(60);
    let rows: Vec<Row> = sqlx::query_as(
        "select (floor(extract(epoch from r.minute) / $2) * $2)::bigint as t, sum(r.requests)::bigint as requests, sum(r.s2xx)::bigint as s2xx, sum(r.s3xx)::bigint as s3xx,
           sum(r.s4xx)::bigint as s4xx, sum(r.s5xx)::bigint as s5xx, sum(r.bytes)::bigint as bytes, sum(r.duration_ms)::float8 as ms, max(r.max_ms)::bigint as max_ms
         from request_metric r where r.hostname in (select hostname from domain where service_id = $1) and r.minute >= $3 group by 1 order by 1",
    )
    .bind(&s.id)
    .bind(step)
    .bind(Utc::now() - TimeDelta::seconds((hours * 3600.0) as i64))
    .fetch_all(&app.db)
    .await?;
    let has_domains: bool = sqlx::query_scalar("select exists (select 1 from domain where service_id = $1)").bind(&s.id).fetch_one(&app.db).await?;
    let (all, bad, bytes, ms) = rows.iter().fold((0, 0, 0, 0.0), |(a, b, c, d), r| (a + r.requests, b + r.s5xx, c + r.bytes, d + r.ms));
    let found: HashMap<i64, Row> = rows.into_iter().map(|r| (r.t, r)).collect();
    let end = Utc::now().timestamp().div_euclid(step) * step;
    let count = ((hours * 3600.0) / step as f64).ceil() as i64;
    // Each bucket, also an empty one, so that charts have an even time line.
    let series: Vec<Value> = (0..count)
        .filter(|_| has_domains)
        .map(|i| end - (count - 1 - i) * step)
        .map(|t| match found.get(&t) {
            Some(r) => {
                let avg = if r.requests > 0 { r.ms / r.requests as f64 } else { 0.0 };
                json!({ "t": t * 1000, "requests": r.requests, "s2xx": r.s2xx, "s3xx": r.s3xx, "s4xx": r.s4xx, "s5xx": r.s5xx, "bytes": r.bytes, "avgMs": avg, "maxMs": r.max_ms })
            }
            None => json!({ "t": t * 1000, "requests": 0, "s2xx": 0, "s3xx": 0, "s4xx": 0, "s5xx": 0, "bytes": 0, "avgMs": 0, "maxMs": 0 }),
        })
        .collect();
    let avg = if all > 0 { ms / all as f64 } else { 0.0 };
    Ok(Json(json!({ "series": series, "totals": { "requests": all, "errors": bad, "bytes": bytes, "ms": ms, "avgMs": avg } })))
}

/* Single ones */

pub async fn page(State(app): State<Shared>, me: Member, Path(id): Path<String>, uri: Uri) -> Result<Json<Value>> {
    let s = service(&app, &me, &id, Some(Permission::LogsView)).await?;
    let q: HashMap<String, String> = form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).into_owned().collect();
    Ok(Json(request_log::page(&app, &s.id, &Filter::read(|k| q.get(k).map(String::as_str))).await?))
}

/// Those that the proxies write now. The worker saves them a few seconds later, and the page then drops these.
pub async fn stream(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let quiet = |why: &str| sse::problem(why, Duration::from_secs(60));
    let Ok(me) = session::member(&app, &headers).await else { return quiet("Signed out.") };
    if let Err(e) = me.need(Permission::LogsView) {
        return quiet(&e.to_string());
    }
    let Ok(s) = Service::find(&app.db, &me, &id).await else { return quiet("This service no longer exists.") };
    let config = match &s.parent_service_id {
        Some(owner) => sqlx::query_scalar::<_, Option<Value>>("select request_log from service where id = $1").bind(owner).fetch_optional(&app.db).await.ok().flatten().flatten(),
        None => s.request_log.clone(),
    };
    if request_log_config(config.as_ref().unwrap_or(&Value::Null))["enabled"] != true {
        return quiet("The request log is off.");
    }
    let hosts: Vec<(String, String)> = sqlx::query_as("select lower(hostname), service_id from domain").fetch_all(&app.db).await.unwrap_or_default();
    let keeper = Keeper::of(&s.id, &s.project_id, &s.organization_id, config.as_ref());
    let keepers = Keepers(hosts.into_iter().map(|(host, of)| (host, if of == s.id { keeper.clone() } else { None })).collect());
    let (to, from) = mpsc::channel::<Event>(64);
    let work = async move {
        let (found, mut rows) = mpsc::channel::<(usize, Kept)>(1000);
        let servers = s.servers();
        let machines = join_all(servers.iter().map(|id| app.machine(id))).await;
        // A server without a running proxy adds nothing.
        let machines: Vec<_> = machines.into_iter().flatten().collect();
        let follow = join_all(machines.iter().enumerate().map(|(i, m)| {
            let (found, keepers) = (found.clone(), &keepers);
            async move {
                let (lines, mut read) = mpsc::channel(1000);
                let command = format!("exec tail -n 0 -F {}/access.log", paths::LOGS);
                // Its output is not kept: it goes on for as long as the page is open.
                let how = How { limit: Some(Duration::from_secs(24 * 3600)), lines: Some(lines), keep: 1, ..How::default() };
                let proxy = m.proxy_container();
                let run = exec::run_with(&m.docker, &proxy, &command, how);
                let hand_on = async {
                    while let Some(line) = read.recv().await {
                        let Some(a) = Access::read(&line) else { continue };
                        if let Some(k) = keepers.of(&a.host).and_then(|k| request_log::kept(&a, k, &m.row.id)) {
                            let _ = found.send((i, k)).await;
                        }
                    }
                };
                let _ = tokio::join!(run, hand_on);
            }
        }));
        let tell = async {
            let _ = to.send(Event::default().event("ready").data("{}")).await;
            let mut number = 0;
            while let Some(first) = rows.recv().await {
                // Many at once go as one.
                let (mut some, end) = (vec![first], Instant::now() + Duration::from_millis(500));
                while let Ok(Some(more)) = tokio::time::timeout_at(end, rows.recv()).await {
                    some.push(more);
                }
                let mut all = Vec::new();
                for (i, m) in machines.iter().enumerate() {
                    let mut own: Vec<Kept> = some.iter().filter(|(of, _)| *of == i).map(|(_, r)| r.clone()).collect();
                    let _ = request_log::name_upstreams(m, &mut own).await;
                    all.append(&mut own);
                }
                for r in &mut all {
                    // Below zero: never the id of a saved one.
                    number -= 1;
                    r.id = number;
                }
                let Ok(shown) = request_log::shown(&app, all).await else { continue };
                if to.send(Event::default().event("requests").data(json!(shown).to_string())).await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            () = tell => {}
            _ = follow => {
                // No proxy to follow: the page has the saved ones.
                std::future::pending::<()>().await;
            }
        }
    };
    let work = stream::once(work).filter_map(async |()| None);
    sse::events(stream::select(work, sse::receiver(from)), sse::loud_ping())
}
