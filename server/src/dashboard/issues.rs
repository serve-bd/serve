//! Problems a service has right now that its status alone does not show.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::{
    common::{error::Result, settings},
    compose, images,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Tone {
    Bad,
    Warn,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    tone: Tone,
    text: String,
    /// The tab of the service that fixes it.
    tab: &'static str,
    /// The service's page shows it already, so its banner leaves it out.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    on_page: bool,
}

#[derive(FromRow)]
struct Service {
    id: String,
    status: String,
    r#type: String,
    source: Option<Value>,
    server_name: String,
    proxy_stopped: bool,
    proxy_error: Option<String>,
    image_check: Option<Value>,
    compose: Option<Value>,
    organization_id: String,
    has_domain: bool,
    last_deploy: Option<String>,
}

/// Worst first, by service. Services without problems have an empty list.
pub async fn of_services(db: &PgPool, ids: &[&str]) -> Result<HashMap<String, Vec<Issue>>> {
    #[derive(FromRow)]
    struct Domain {
        service_id: String,
        hostname: String,
        https: bool,
        wants_tunnel: bool,
        tunnel_id: Option<String>,
        tunnel_error: Option<String>,
        redirect_to: Option<String>,
        certificate: Option<String>,
    }
    #[derive(FromRow)]
    struct Incident {
        service_id: String,
        title: String,
        detail: Option<String>,
        severity: String,
    }
    let (services, domains, incidents, scans) = tokio::try_join!(
        sqlx::query_as::<_, Service>(
            "select s.id, s.status, s.type, s.source, v.name as server_name, v.proxy_stopped, v.proxy_error, s.image_check, s.compose, p.organization_id,
               exists (select from domain d where d.service_id = s.id) as has_domain,
               (select d.status from deployment d where d.service_id = s.id order by d.created_at desc limit 1) as last_deploy
             from service s join server v on v.id = s.server_id join project p on p.id = s.project_id where s.id = any($1)",
        )
        .bind(ids)
        .fetch_all(db),
        sqlx::query_as::<_, Domain>(
            "select d.service_id, d.hostname, d.https, d.wants_tunnel, d.tunnel_id, d.tunnel_error, d.redirect_to, c.status as certificate
             from domain d left join certificate c on c.id = d.certificate_id where d.service_id = any($1)",
        )
        .bind(ids)
        .fetch_all(db),
        sqlx::query_as::<_, Incident>("select service_id, title, detail, severity from incident where service_id = any($1) and resolved_at is null").bind(ids).fetch_all(db),
        sqlx::query_as::<_, (String, String, Option<Value>)>("select service_id, compose_service, counts from image_scan where service_id = any($1)").bind(ids).fetch_all(db),
    )?;
    let root = settings::root_organization(db).await?;
    let mut out: HashMap<String, Vec<Issue>> = ids.iter().map(|id| ((*id).to_owned(), Vec::new())).collect();
    let mut add = |id: &str, tone: Tone, tab: &'static str, text: String, on_page: bool| {
        if let Some(list) = out.get_mut(id) {
            list.push(Issue { tone, text, tab, on_page });
        }
    };
    // A compose file that breaks a rule made after it was saved: say so before the next deploy fails.
    for s in &services {
        let Some(content) = s.compose.as_ref().and_then(|c| c["content"].as_str()).filter(|c| !c.is_empty()) else { continue };
        let host_access = s.compose.as_ref().is_some_and(|c| c["hostAccess"] == Value::Bool(true));
        if host_access && root.as_ref() == Some(&s.organization_id) {
            continue;
        }
        let found = compose::security::issues(content);
        if !found.is_empty() {
            let named = found[..found.len().min(2)].join("; ");
            add(
                &s.id,
                Tone::Bad,
                "deployments",
                format!("The next deploy will fail: the compose file uses options only admins of the Root organization may set up ({named})"),
                false,
            );
        }
    }
    // A stopped proxy takes every domain of its server offline.
    for s in services.iter().filter(|s| s.has_domain) {
        let name = &s.server_name;
        if s.proxy_stopped {
            add(&s.id, Tone::Bad, "domains", format!("The proxy on {name} is stopped, so no domain answers. Start it in Servers → {name} → Proxy"), false);
        } else if let Some(error) = s.proxy_error.as_deref().filter(|e| !e.is_empty()) {
            // The server may be shared: a container named in the reason can be another organization's.
            let reason = if names_a_container(error) { "another container uses its port" } else { error };
            add(&s.id, Tone::Bad, "domains", format!("The proxy on {name} is not running, so no domain answers: {reason}"), false);
        }
    }
    // A newer build of a tag it runs: the same version with fixes, or for latest perhaps a new one.
    for s in &services {
        let newer: Vec<String> =
            checked(s).filter(|i| i["newerBuild"] == Value::Bool(true)).map(|i| format!("{} ({})", i["ref"].as_str().unwrap_or_default(), images::build_note(i))).collect();
        if !newer.is_empty() {
            add(&s.id, Tone::Warn, "overview", format!("A newer build is out: {}. Update the image on the Overview", newer.join(", ")), true);
        }
    }
    // Only critical holes the user can close now: the newest build of a public image can only wait for its maker.
    for s in &services {
        let open: Vec<(i64, bool)> = scans
            .iter()
            .filter(|(id, ..)| *id == s.id)
            .filter_map(|(_, part, counts)| {
                let urgent = counts.as_ref().and_then(|c| c["urgent"].as_i64()).filter(|n| *n != 0)?;
                Some((urgent, by_update(s, Some(part.as_str()).filter(|p| !p.is_empty()))?))
            })
            .collect();
        let urgent: i64 = open.iter().map(|(n, _)| n).sum();
        if urgent != 0 {
            let holes = if urgent == 1 { "hole has" } else { "holes have" };
            let how = if open.iter().all(|(_, update)| *update) { "Update the image" } else { "Update the packages or the base image, then deploy" };
            add(&s.id, Tone::Warn, "security", format!("{urgent} critical security {holes} a fix. {how}"), false);
        }
    }
    // With its reason: "is down" alone reads like the deploy broke it, when it may be the check that cannot reach it.
    for i in &incidents {
        let text = match i.detail.as_deref().filter(|d| !d.is_empty()) {
            Some(detail) => format!("{}: {detail}", i.title),
            None => i.title.clone(),
        };
        add(&i.service_id, if i.severity == "warning" { Tone::Warn } else { Tone::Bad }, "overview", text, false);
    }
    for d in &domains {
        let filled = |v: &Option<String>| v.as_ref().is_some_and(|v| !v.is_empty());
        if d.wants_tunnel && !filled(&d.tunnel_id) {
            add(&d.service_id, Tone::Bad, "domains", format!("{} is offline: it waits for a Cloudflare Tunnel", d.hostname), false);
        } else if let Some(error) = d.tunnel_error.as_deref().filter(|e| !e.is_empty()) {
            add(&d.service_id, Tone::Bad, "domains", format!("{}: {error}", d.hostname), false);
        } else if d.https && !filled(&d.redirect_to) && d.certificate.as_deref() == Some("failed") {
            add(&d.service_id, Tone::Warn, "domains", format!("The certificate for {} failed", d.hostname), false);
        }
    }
    for s in services.iter().filter(|s| s.last_deploy.as_deref() == Some("failed")) {
        let (tone, text) =
            if s.status == "running" { (Tone::Warn, "The last deployment failed; the previous version still runs") } else { (Tone::Bad, "The last deployment failed") };
        add(&s.id, tone, "deployments", text.into(), false);
    }
    for list in out.values_mut() {
        list.sort_by_key(|i| i.tone);
    }
    Ok(out)
}

fn checked(s: &Service) -> impl Iterator<Item = &Value> {
    s.image_check.as_ref().and_then(|c| c["images"].as_array()).into_iter().flatten()
}

/// How the user closes the holes of an image: by an update (true) or a rebuild (false). None: only its maker can.
fn by_update(s: &Service, part: Option<&str>) -> Option<bool> {
    if let Some(image) = checked(s).find(|i| i["composeService"].as_str() == part) {
        return (image["newerBuild"] == Value::Bool(true)).then_some(true);
    }
    let made_elsewhere = s.r#type == "database" || s.source.as_ref().is_some_and(|v| v["type"] == "image");
    (!made_elsewhere).then_some(false)
}

fn names_a_container(error: &str) -> bool {
    static NAMED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\bthe container\b").expect("a valid pattern"));
    NAMED.is_match(error)
}
