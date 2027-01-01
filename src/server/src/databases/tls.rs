//! Databases on a domain. The database speaks TLS itself with the domain's certificate, so clients can check it
//! (sslmode=verify-full). Nothing sits in between.

use std::collections::HashMap;

use bollard::query_parameters::{ListContainersOptionsBuilder, RestartContainerOptionsBuilder};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use sqlx::FromRow;

use crate::{
    App, Shared,
    common::settings,
    dashboard::Service,
    databases::addons,
    deploy::{
        Run,
        queue::{self as deploys, New},
    },
    docker::label,
    domains::{certificates, dns},
    machine::Machine,
    proxy::{covers, paths},
};

/// Where the files are inside the database's container.
const MOUNT: &str = "/etc/serve-domain-cert";

#[derive(Debug, Clone, FromRow)]
pub struct Row {
    pub id: String,
    provider: String,
    domains: Vec<String>,
    pub status: String,
    cert_path: Option<String>,
    key_path: Option<String>,
    issuer: Option<String>,
    expires_at: Option<DateTime<Utc>>,
}

impl Row {
    /// Whether a client of a database can check it. Only Cloudflare's proxy trusts an origin certificate, and
    /// what someone can upload from Cloudflare is always one. No public authority issues for longer than 398
    /// days, so one that lasts longer is from a private one.
    fn is_trusted(&self) -> bool {
        self.provider != "cloudflare-origin"
            && !(self.provider == "custom" && self.issuer.as_ref().is_some_and(|i| i.to_lowercase().contains("cloudflare")))
            && self.expires_at.is_none_or(|t| t - Utc::now() <= TimeDelta::days(400))
    }
}

async fn covering(app: &App, organization_id: &str, server_id: &str, name: &str) -> sqlx::Result<Vec<Row>> {
    let all: Vec<Row> = sqlx::query_as(
        "select id, provider, domains, status, cert_path, key_path, issuer, expires_at from certificate where organization_id = $1 and server_id = $2 order by created_at, id",
    )
    .bind(organization_id)
    .bind(server_id)
    .fetch_all(&app.db)
    .await?;
    Ok(all.into_iter().filter(|c| c.is_trusted() && covers(&c.domains, name)).collect())
}

/// The certificate for a database's name: one that covers it on the server, or a new one is asked for. Err:
/// what the person has to do first.
pub async fn ensure(app: &App, name: &str, server_id: &str, organization_id: &str) -> anyhow::Result<Result<String, String>> {
    if let Some(c) = covering(app, organization_id, server_id, name).await?.into_iter().next() {
        if c.status == "failed" && c.provider != "custom" {
            certificates::ask(app, &c.id, 1).await?;
        }
        return Ok(Ok(c.id));
    }
    if settings::text(&app.db, "acmeEmail").await?.is_none() {
        return Ok(Err("Set the Let's Encrypt email in Settings, or upload a certificate for this domain.".into()));
    }
    let names = [name.to_owned()];
    let account = dns::account_for(app, &names, organization_id, None).await?;
    let kind: Option<String> = sqlx::query_scalar("select proxy_kind from server where id = $1").bind(server_id).fetch_optional(&app.db).await?;
    if account.is_none() && kind.as_deref() != Some("nginx") {
        return Ok(Err(
            "This server's proxy is not nginx, so Let's Encrypt cannot check the domain over HTTP. Connect the domain's Cloudflare account, or upload a certificate.".into()
        ));
    }
    let provider = if account.is_some() { "letsencrypt-cloudflare" } else { "letsencrypt-http" };
    Ok(Ok(certificates::request(app, organization_id, server_id, name, &names, provider, account.as_deref(), 2).await?))
}

/// A certificate's files as a container gets them.
#[derive(Debug, Clone, PartialEq)]
pub struct Mounted {
    pub binds: Vec<String>,
    pub cert: String,
    pub key: String,
}

/// Mounts one certificate's files and no other's. Let's Encrypt keeps links in live/<id> to files in
/// archive/<id>: both are mounted beside each other, so the links lead somewhere.
fn mounted(m: &Machine, c: &Row) -> Option<Mounted> {
    let (cert, key) = (c.cert_path.as_deref()?, c.key_path.as_deref()?);
    let id = &c.id;
    let under = |dir: &str| Some((cert.strip_prefix(dir)?, key.strip_prefix(dir)?));
    if let Some((cert, key)) = under(&format!("{}/live/{id}/", paths::LETSENCRYPT)) {
        let bind = |part: &str| format!("{}:{MOUNT}/{part}/{id}:ro", m.path(&format!("letsencrypt/{part}/{id}")));
        return Some(Mounted { binds: vec![bind("live"), bind("archive")], cert: format!("{MOUNT}/live/{id}/{cert}"), key: format!("{MOUNT}/live/{id}/{key}") });
    }
    let (cert, key) = under(&format!("{}/{id}/", paths::CERTS))?;
    let bind = format!("{}:{MOUNT}/{id}:ro", m.path(&format!("certs/{id}")));
    Some(Mounted { binds: vec![bind], cert: format!("{MOUNT}/{id}/{cert}"), key: format!("{MOUNT}/{id}/{key}") })
}

/// The active certificate on a server for a name, for a container there.
pub async fn active(app: &App, m: &Machine, organization_id: &str, name: &str) -> sqlx::Result<Option<Mounted>> {
    let all = covering(app, organization_id, &m.row.id, name).await?;
    Ok(all.iter().find(|c| c.status == "active").and_then(|c| mounted(m, c)))
}

/// Whether a name has a certificate on a server that clients can check.
pub async fn is_active(app: &App, organization_id: &str, server_id: &str, name: &str) -> sqlx::Result<bool> {
    Ok(covering(app, organization_id, server_id, name).await?.iter().any(|c| c.status == "active"))
}

/// The name a database serves TLS for itself.
fn own_domain(cfg: &Value) -> Option<&str> {
    let direct = cfg["domainTunnelId"].as_str().is_none_or(str::is_empty) && cfg["tls"]["enabled"] == true;
    cfg["domain"].as_str().filter(|d| direct && !d.is_empty())
}

pub async fn of_database(app: &App, m: &Machine, organization_id: &str, cfg: &Value) -> sqlx::Result<Option<Mounted>> {
    match own_domain(cfg) {
        Some(name) => active(app, m, organization_id, name).await,
        None => Ok(None),
    }
}

/// After a certificate was issued: databases on its server that serve one of its names load it. One that has
/// it mounted starts again (its first step copies the files); another is deployed again to mount it.
pub async fn refresh(app: &Shared, server_id: &str, names: &[String], organization_id: &str) -> anyhow::Result<()> {
    let addons = refresh_addons(app, server_id, names, organization_id).await;
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "select s.id, s.status, s.database from service s join project p on p.id = s.project_id
         where p.organization_id = $1 and s.server_id = $2 and s.type = 'database' and s.parent_service_id is null and coalesce(s.database->>'domain', '') <> ''",
    )
    .bind(organization_id)
    .bind(server_id)
    .fetch_all(&app.db)
    .await?;
    let affected: Vec<_> = rows.into_iter().filter(|(_, _, cfg)| own_domain(cfg).is_some_and(|d| covers(names, d))).collect();
    if affected.is_empty() {
        return addons;
    }
    let m = app.machine(server_id).await?;
    for (id, status, cfg) in affected {
        // Its own container: a pooler or a replica names the same service.
        let filters = HashMap::from([("label", vec![format!("{}={id}", label::SERVICE), format!("{}=database", label::KIND)])]);
        let running = m.docker.list_containers(Some(ListContainersOptionsBuilder::default().filters(&filters).build())).await?.into_iter().next();
        let has: Vec<String> = running.iter().filter_map(|c| c.mounts.as_ref()).flatten().filter_map(|m| m.destination.clone()).filter(|d| d.starts_with(MOUNT)).collect();
        // Another certificate may cover the name now: starting again would go on with the old one.
        let want = of_database(app, &m, organization_id, &cfg).await?;
        let current = want.is_none_or(|w| w.binds.iter().all(|b| b.split(':').nth(1).is_some_and(|d| has.iter().any(|h| h == d))));
        if let Some(container) = running.and_then(|c| c.id).filter(|_| !has.is_empty() && current) {
            m.docker.restart_container(&container, Some(RestartContainerOptionsBuilder::default().t(10).build())).await?;
        } else if !matches!(status.as_str(), "stopped" | "idle") {
            deploys::queue(app, &id, "redeploy", New::default()).await?;
        }
    }
    addons
}

/// Poolers and replicas that serve one of the names on the server: started again, which loads the certificate.
/// The others still get it when one fails.
async fn refresh_addons(app: &Shared, server_id: &str, names: &[String], organization_id: &str) -> anyhow::Result<()> {
    let ids: Vec<String> = sqlx::query_scalar(
        "select s.id from service s join project p on p.id = s.project_id where p.organization_id = $1 and s.type = 'database' and s.status = 'running'
           and (coalesce(s.database#>>'{pooler,public,domain}', '') <> '' or coalesce(s.database#>>'{replica,public,domain}', '') <> '')",
    )
    .bind(organization_id)
    .fetch_all(&app.db)
    .await?;
    let run = Run::quiet(app);
    let serves = |public: &Value| public["domain"].as_str().is_some_and(|d| !d.is_empty() && covers(names, d));
    let mut failed = Vec::new();
    for id in ids {
        let Some(mut s) = Service::load(&app.db, &id).await? else { continue };
        let pooler = &s.database()["pooler"];
        if pooler["enabled"] == true
            && s.server_id == server_id
            && serves(&pooler["public"])
            && pooler["public"]["tunnelId"].as_str().is_none_or(str::is_empty)
            && let Err(e) = Box::pin(addons::ensure_pooler(&run, &mut s)).await
        {
            failed.push(format!("the pooler of {}: {e:#}", s.name));
        }
        if serves(&s.database()["replica"]["public"])
            && addons::instances(&s).iter().any(|r| r.server_id == server_id)
            && let Err(e) = Box::pin(addons::ensure_replicas(&run, &mut s)).await
        {
            failed.push(format!("the replicas of {}: {e:#}", s.name));
        }
    }
    anyhow::ensure!(failed.is_empty(), failed.join("; "));
    Ok(())
}
