//! The domains of services.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;
use url::Url;

use super::{Call, Done, Result, certificates::may_use, given, told};
use crate::{
    access::{limits::require_room, permissions::Permission, session::Member},
    cloudflare::{
        self,
        tunnels::{self, Tunnel},
    },
    common::{activity::Entry, ids::new_id, settings},
    dashboard::Service,
    domains,
    domains::{
        certificates::{self, Certificate},
        dns::{self, Client, Expected, MARK, Moved, Zone},
    },
    proxy,
    services::leftovers::Leftovers,
};

#[derive(Debug, Clone, FromRow)]
struct Domain {
    id: String,
    service_id: String,
    hostname: String,
    redirect_to: Option<String>,
    cloudflare_account_id: Option<String>,
    cloudflare_zone_id: Option<String>,
    cloudflare_record_id: Option<String>,
    tunnel_id: Option<String>,
    wants_tunnel: bool,
    is_primary: bool,
}

/// The domain in the first argument, with its service.
async fn found(call: &Call, me: &Member) -> Result<(Domain, Service)> {
    let row: Option<Domain> = sqlx::query_as(
        "select id, service_id, hostname, redirect_to, cloudflare_account_id, cloudflare_zone_id, cloudflare_record_id, tunnel_id, wants_tunnel, is_primary from domain where id = $1",
    )
    .bind(call.text(0)?)
    .fetch_optional(call.db())
    .await?;
    let domain = row.ok_or_else(|| told("Domain not found."))?;
    let service = Service::find(call.db(), me, &domain.service_id).await?;
    Ok((domain, service))
}

async fn manager(call: &Call) -> Result<Member> {
    call.member_who_can(Permission::DomainsManage).await
}

async fn public_ip(call: &Call, server_id: &str) -> Result<Option<String>> {
    let ip: Option<Option<String>> = sqlx::query_scalar("select public_ip from server where id = $1").bind(server_id).fetch_optional(call.db()).await?;
    Ok(ip.flatten().filter(|ip| !ip.is_empty()))
}

fn default_on() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    account_id: String,
    zone_id: String,
    #[serde(default)]
    proxied: bool,
    /// When it is added.
    #[serde(default)]
    create_record: bool,
    /// When it is changed: whether there is one.
    #[serde(default)]
    record: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct New {
    hostname: String,
    port: Option<i32>,
    compose_service: Option<String>,
    #[serde(default = "default_on")]
    https: bool,
    #[serde(default = "default_on")]
    force_https: bool,
    redirect_to: Option<String>,
    certificate_id: Option<String>,
    cloudflare: Option<Record>,
    tunnel_id: Option<String>,
}

fn filled(v: Option<String>) -> Option<String> {
    v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Where a redirect leads, as a full address that is safe to write into a proxy's settings.
pub fn redirect(v: Option<String>) -> Result<Option<String>> {
    static SAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https?://[A-Za-z0-9._~:/?#@!&()*+,=%-]+$").expect("the pattern is valid"));
    let Some(v) = filled(v) else { return Ok(None) };
    let url = Url::parse(&v).map_err(|_| told("Enter a full URL like https://www.example.com"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(told("Redirects must use http or https."));
    }
    if SAFE.is_match(url.as_str()) { Ok(Some(url.into())) } else { Err(told("The redirect URL contains characters that are not allowed.")) }
}

fn check_port(port: Option<i32>) -> Result<()> {
    if port.is_some_and(|p| !(1..=65_535).contains(&p)) { Err(told("port: Use a port from 1 to 65535")) } else { Ok(()) }
}

/// A host name as people paste it: without a scheme or path.
pub fn hostname(text: &str) -> Result<String> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\*\.)?([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9-]{2,63}$").expect("the pattern is valid"));
    let text = text.trim().to_lowercase();
    let text = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")).unwrap_or(&text);
    let name = text.split('/').next().unwrap_or_default();
    // Longer ones do not fit in a certificate or a site's name everywhere.
    if name.len() > 100 {
        return Err(told("hostname: Use a domain of at most 100 characters."));
    }
    if NAME.is_match(name) { Ok(name.to_owned()) } else { Err(told("hostname: Enter a valid domain like app.example.com")) }
}

/// The certificate to use on a server: the proxy there only serves its own files. One on another server is
/// copied, once.
async fn certificate_on(call: &Call, me: &Member, id: &str, server_id: &str) -> Result<String> {
    let c = Certificate::of(&call.app, id, &me.org.id).await?.ok_or_else(|| told("Certificate not found."))?;
    if c.server_id == server_id {
        return Ok(c.id);
    }
    let copied: Option<String> = sqlx::query_scalar(
        "select id from certificate where organization_id = $1 and server_id = $2 and name = $3 and provider = $4 and status = 'active' and expires_at is not distinct from $5
           and domains @> $6 and domains <@ $6 limit 1",
    )
    .bind(&me.org.id)
    .bind(server_id)
    .bind(&c.name)
    .bind(&c.provider)
    .bind(c.expires_at)
    .bind(&c.domains)
    .fetch_optional(call.db())
    .await?;
    if let Some(id) = copied {
        return Ok(id);
    }
    if c.status != "active" || c.cert_path.is_none() {
        return Err(told("That certificate is not active, so it cannot be copied to this server."));
    }
    certificates::copy_to(&call.app, &c, server_id).await.map_err(|e| {
        let text = format!("{e:#}");
        told(if text.contains("No such file") {
            format!("The files of {} are missing on the server it is stored on, so it cannot be copied. Upload it again in Certificates.", c.name)
        } else {
            format!("Could not copy the certificate to this server: {text}")
        })
    })
}

/// The tunnel a service's domain may go through, and the zone of the name in its account.
async fn tunnel_for(call: &Call, me: &Member, service: &Service, id: &str, name: &str, wildcard: &str) -> Result<(Tunnel, Client, Zone)> {
    let t = Tunnel::find(&call.app, id).await?.filter(|t| t.organization_id == me.org.id && t.service_id.as_ref().is_none_or(|s| *s == service.id));
    let t = t.ok_or_else(|| told("Tunnel not found."))?;
    if t.server_id != service.server_id {
        return Err(told("That tunnel belongs to another server than this service."));
    }
    if name.starts_with("*.") {
        return Err(told(wildcard));
    }
    let client = Client::of_account(&call.app, &t.cloudflare_account_id).await?;
    let zone = client.zone_of(name).await.ok().flatten().ok_or_else(|| told(format!("{name} is not in a zone of the tunnel's Cloudflare account.")))?;
    Ok((t, client, zone))
}

/// The organization's account and its zone, which has to hold the name.
async fn zone_for(call: &Call, me: &Member, r: &Record, name: &str) -> Result<(Client, Zone)> {
    account_of(call, me, &r.account_id).await?;
    let client = Client::of_account(&call.app, &r.account_id).await?;
    let zone = client.zone(&r.zone_id).await.ok().flatten().filter(|z| name.strip_suffix(&z.name).is_some_and(|rest| rest.is_empty() || rest.ends_with('.')));
    zone.map(|z| (client, z)).ok_or_else(|| told("That domain is not part of the selected Cloudflare zone."))
}

async fn account_of(call: &Call, me: &Member, id: &str) -> Result<()> {
    let own = "select exists (select 1 from cloudflare_account where id = $1 and organization_id = $2)";
    if sqlx::query_scalar(own).bind(id).bind(&me.org.id).fetch_one(call.db()).await? { Ok(()) } else { Err(told("Cloudflare account not found.")) }
}

fn left_alone(name: &str, at: &str) -> String {
    format!("{name} already has an A record pointing at {at}. Serve left it as it is, including its Cloudflare proxy setting.")
}

/// Connects a name to a service: its id, and what did not work out.
async fn connect(call: &Call, me: &Member, service: &Service, new: New) -> Result<(String, Option<String>)> {
    if service.is_database() {
        return Err(told("Databases are reached over TCP, not domains. Enable a public port instead."));
    }
    let name = hostname(&new.hostname)?;
    check_port(new.port)?;
    let (redirect_to, compose_service) = (redirect(new.redirect_to)?, filled(new.compose_service));
    if service.r#type == "compose" && compose_service.is_none() && redirect_to.is_none() {
        return Err(told("Pick which compose service receives traffic."));
    }
    let taken: bool = sqlx::query_scalar(
        "select exists (select 1 from domain where hostname = $1) or exists (select 1 from service where type = 'database' and lower(database->>'domain') = $1)",
    )
    .bind(&name)
    .fetch_one(call.db())
    .await?;
    if taken {
        return Err(told("That domain is already connected to a service."));
    }
    if domains::is_of_status_page(&call.app, &name).await? {
        return Err(told("That domain belongs to a status page."));
    }
    may_use(call, me, &name).await?;
    require_room(&call.app, &me.org.id, &json!({ "domains": 1 })).await?;
    let certificate = match filled(new.certificate_id) {
        Some(id) => Some(certificate_on(call, me, &id, &service.server_id).await?),
        None => None,
    };
    let (mut https, mut force, mut warning) = (new.https, new.force_https, None);
    let (mut account, mut zone_id, mut record_id, mut tunnel) = (None, None, None, None);
    if let Some(id) = filled(new.tunnel_id) {
        if !me.is_admin {
            return Err(told("Only organization admins can route domains through a tunnel."));
        }
        let (t, client, zone) = tunnel_for(call, me, service, &id, &name, "Wildcard domains cannot route through a tunnel. Add each hostname.").await?;
        let record = client.point_at_tunnel(&zone, &name, &t.cf_tunnel_id, MARK).await.map_err(|e| told(format!("Could not point {name} at the tunnel: {e:#}")))?;
        (account, zone_id, record_id) = (Some(t.cloudflare_account_id.clone()), Some(zone.id), Some(record.id));
        // Cloudflare brings the certificate.
        (https, force) = (false, false);
        tunnel = Some(t.id);
    } else if let Some(r) = new.cloudflare {
        if r.create_record {
            if !me.is_admin {
                return Err(told("Only organization admins can create DNS records."));
            }
            let (client, zone) = zone_for(call, me, &r, &name).await?;
            let ip = public_ip(call, &service.server_id).await?.ok_or_else(|| told("Set the public IP of this service's server before creating DNS records."))?;
            match client.point(&zone, &name, &ip, r.proxied, MARK).await {
                Ok(Some(record)) => record_id = Some(record.id),
                Ok(None) => warning = Some(left_alone(&name, "this server")),
                Err(e) => warning = Some(format!("DNS record not created: {e:#}")),
            }
        } else {
            account_of(call, me, &r.account_id).await?;
        }
        (account, zone_id) = (Some(r.account_id), Some(r.zone_id));
    }
    let id = new_id();
    sqlx::query(
        "insert into domain (id, service_id, hostname, port, compose_service, https, force_https, redirect_to, certificate_id, cloudflare_account_id, cloudflare_zone_id, cloudflare_record_id,
           tunnel_id, wants_tunnel) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(&id)
    .bind(&service.id)
    .bind(&name)
    .bind(new.port)
    .bind(compose_service)
    .bind(https)
    .bind(https && force)
    .bind(redirect_to)
    .bind(&certificate)
    .bind(account)
    .bind(zone_id)
    .bind(record_id)
    .bind(&tunnel)
    .bind(tunnel.is_some())
    .execute(call.db())
    .await?;
    if let Some(t) = &tunnel
        && let Err(e) = tunnels::sync_routes(&call.app, t).await
    {
        warning = Some(format!("Tunnel route not updated: {e:#}"));
    }
    if certificate.is_none() {
        certificates::ensure_for(&call.app, &id, &me.org.id, false).await?;
    }
    if let Err(e) = proxy::sync_service(&call.app, &service.id, None).await {
        warning = Some(format!("Proxy not updated: {}", proxy::explain(&e)));
    }
    call.log_on(me, service, "domain.added", format!("Added {name} to {}", service.name)).await;
    Ok((id, warning))
}

pub async fn add(call: &Call) -> Done {
    let me = manager(call).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let (id, warning) = connect(call, &me, &service, call.arg(1)?).await?;
    Ok(json!({ "id": id, "warning": warning }))
}

/// Leads a name through a tunnel of its server, or to the server's own address (null).
pub async fn set_route(call: &Call) -> Done {
    let me = manager(call).await?;
    if !me.is_admin {
        return Err(told("Only organization admins can change how a domain is routed."));
    }
    let (d, service) = found(call, &me).await?;
    let next: Option<String> = call.arg(1)?;
    // To the public address also gives up on a tunnel that is gone.
    if d.tunnel_id == next && (next.is_some() || !d.wants_tunnel) {
        return Ok(Value::Null);
    }
    let mut warning = None;
    if let Some(id) = &next {
        let (t, client, zone) = tunnel_for(call, &me, &service, id, &d.hostname, "Wildcard domains cannot route through a tunnel.").await?;
        let record = client.point_at_tunnel(&zone, &d.hostname, &t.cf_tunnel_id, MARK).await.map_err(|e| told(format!("Could not point {} at the tunnel: {e:#}", d.hostname)))?;
        sqlx::query(
            "update domain set tunnel_id = $2, wants_tunnel = true, tunnel_error = null, https = false, force_https = false, cloudflare_account_id = $3, cloudflare_zone_id = $4,
               cloudflare_record_id = $5 where id = $1",
        )
        .bind(&d.id)
        .bind(id)
        .bind(&t.cloudflare_account_id)
        .bind(&zone.id)
        .bind(&record.id)
        .execute(call.db())
        .await?;
        if let Err(e) = tunnels::sync_routes(&call.app, id).await {
            warning = Some(format!("The tunnel's routes were not updated: {e:#}. Use Sync routes on the tunnel, or edit the domain again."));
        }
    } else {
        let ip = public_ip(call, &service.server_id).await?.ok_or_else(|| told("This server has no public IP set. Add it in the server's settings first."))?;
        let mut record_id = d.cloudflare_record_id.clone();
        if let (Some(account), Some(zone_id)) = (&d.cloudflare_account_id, &d.cloudflare_zone_id) {
            let client = Client::of_account(&call.app, account).await?;
            let zone = client.zone(zone_id).await?.ok_or_else(|| told("The DNS zone was not found."))?;
            if let Some(record) = &d.cloudflare_record_id {
                let _ = client.delete(&zone, record).await;
            }
            match client.point(&zone, &d.hostname, &ip, true, MARK).await {
                Ok(Some(record)) => record_id = Some(record.id),
                Ok(None) => {
                    record_id = None;
                    warning = Some(left_alone(&d.hostname, &ip));
                }
                Err(e) => {
                    // The name goes on leading to the tunnel.
                    if let Some(id) = &d.tunnel_id
                        && let Some(t) = Tunnel::find(&call.app, id).await?
                    {
                        let _ = client.point_at_tunnel(&zone, &d.hostname, &t.cf_tunnel_id, MARK).await;
                    }
                    return Err(told(format!("Could not point {} at {ip}: {e:#}", d.hostname)));
                }
            }
        }
        sqlx::query("update domain set tunnel_id = null, wants_tunnel = false, tunnel_error = null, https = true, force_https = true, cloudflare_record_id = $2 where id = $1")
            .bind(&d.id)
            .bind(record_id)
            .execute(call.db())
            .await?;
        certificates::ensure_for(&call.app, &d.id, &me.org.id, false).await?;
    }
    if let Some(old) = &d.tunnel_id {
        for (what, done) in [("routes", tunnels::sync_routes(&call.app, old).await), ("end", tunnels::end_shared_if_unused(&call.app, old, false).await)] {
            if let Err(e) = done {
                tracing::warn!("The {what} of tunnel {old} that {} left: {e:#}", d.hostname);
            }
        }
    }
    proxy::sync_service(&call.app, &d.service_id, None).await.map_err(|e| told(proxy::explain(&e)))?;
    Ok(json!({ "warning": warning }))
}

/// Leads a name that waits for a tunnel to one of its server, now.
pub async fn reconnect(call: &Call) -> Done {
    let me = manager(call).await?;
    if !me.is_admin {
        return Err(told("Only organization admins can change how a domain is routed."));
    }
    let (d, service) = found(call, &me).await?;
    if d.tunnel_id.is_some() {
        return Ok(Value::Null);
    }
    if !d.wants_tunnel {
        return Err(told("This domain does not use a tunnel. Choose Cloudflare Tunnel in Edit."));
    }
    sqlx::query("update domain set tunnel_error = null where id = $1").bind(&d.id).execute(call.db()).await?;
    let (done, count) = tunnels::reattach_on(&call.app, &service.server_id, Some(&d.id)).await?;
    if done.reconnected.contains(&d.hostname) {
        return Ok(Value::Null);
    }
    if let Some((_, why)) = done.failed.iter().find(|(h, _)| *h == d.hostname) {
        return Err(told(format!("Could not reconnect {}: {why}", d.hostname)));
    }
    if count == 0 {
        return Err(told("This server has no Cloudflare Tunnel. Create one in Integrations → Cloudflare; the domain reconnects by itself."));
    }
    Err(told(format!("{} is not in a zone of any Cloudflare account with a tunnel on this server.", d.hostname)))
}

async fn make_primary(call: &Call, d: &Domain) -> Result<()> {
    if d.redirect_to.as_ref().is_some_and(|r| !r.is_empty()) {
        return Err(told("A redirect domain cannot be the primary domain."));
    }
    // One statement: there is never more than one.
    let mut tx = call.db().begin().await?;
    sqlx::query("update domain set is_primary = false where service_id = $1 and is_primary").bind(&d.service_id).execute(&mut *tx).await?;
    sqlx::query("update domain set is_primary = true where id = $1").bind(&d.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn set_primary(call: &Call) -> Done {
    let me = manager(call).await?;
    let (d, _) = found(call, &me).await?;
    make_primary(call, &d).await?;
    Ok(Value::Null)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    #[serde(default, deserialize_with = "given")]
    port: Option<Option<i32>>,
    #[serde(default, deserialize_with = "given")]
    compose_service: Option<Option<String>>,
    https: Option<bool>,
    force_https: Option<bool>,
    #[serde(default, deserialize_with = "given")]
    redirect_to: Option<Option<String>>,
    #[serde(default, deserialize_with = "given")]
    certificate_id: Option<Option<String>>,
    dns: Option<Record>,
}

pub async fn update(call: &Call) -> Done {
    let me = manager(call).await?;
    let (d, service) = found(call, &me).await?;
    let c: Change = call.arg(1)?;
    check_port(c.port.flatten())?;
    let redirect_to = c.redirect_to.map(redirect).transpose()?;
    if d.is_primary && redirect_to.as_ref().is_some_and(Option::is_some) {
        return Err(told("The primary domain cannot become a redirect. Make another domain primary first."));
    }
    let certificate = match c.certificate_id {
        Some(Some(id)) if !id.is_empty() => Some(Some(certificate_on(call, &me, &id, &service.server_id).await?)),
        other => other,
    };
    let by_tunnel = d.tunnel_id.is_some();
    // Cloudflare does HTTPS for a tunnel.
    let (https, force) = if by_tunnel { (Some(false), Some(false)) } else { (c.https, c.force_https) };
    let mut warning = None;
    // The account, zone and record it has after this.
    let mut link: Option<(Option<String>, Option<String>, Option<String>)> = None;
    if let Some(r) = c.dns.filter(|_| !by_tunnel) {
        if !me.is_admin {
            return Err(told("Only organization admins can change DNS records."));
        }
        let (client, zone) = zone_for(call, &me, &r, &d.hostname).await?;
        if r.record {
            let ip = public_ip(call, &service.server_id).await?.ok_or_else(|| told("Set the public IP of this service's server before creating DNS records."))?;
            match client.point(&zone, &d.hostname, &ip, r.proxied, MARK).await {
                Ok(made) => {
                    if made.is_none() {
                        warning = Some(left_alone(&d.hostname, &ip));
                    }
                    link = Some((Some(r.account_id), Some(zone.id), made.map(|m| m.id)));
                }
                Err(e) => warning = Some(format!("DNS record not changed: {e:#}")),
            }
        } else if d.cloudflare_record_id.is_some() {
            match remove_record(call, &d).await {
                Ok(()) => link = Some((d.cloudflare_account_id.clone(), d.cloudflare_zone_id.clone(), None)),
                Err(e) => warning = Some(format!("DNS record not removed: {e:#}")),
            }
        }
    }
    // A flag beside each value: null is a value here.
    let (account, zone, record) = link.clone().unwrap_or_default();
    sqlx::query(
        "update domain set port = case when $2 then $3 else port end, compose_service = case when $4 then $5 else compose_service end, https = coalesce($6, https),
           force_https = coalesce($7, force_https), redirect_to = case when $8 then $9 else redirect_to end, certificate_id = case when $10 then $11 else certificate_id end,
           cloudflare_account_id = case when $12 then $13 else cloudflare_account_id end, cloudflare_zone_id = case when $12 then $14 else cloudflare_zone_id end,
           cloudflare_record_id = case when $12 then $15 else cloudflare_record_id end where id = $1",
    )
    .bind(&d.id)
    .bind(c.port.is_some())
    .bind(c.port.flatten())
    .bind(c.compose_service.is_some())
    .bind(c.compose_service.flatten())
    .bind(https)
    .bind(force)
    .bind(redirect_to.is_some())
    .bind(redirect_to.flatten())
    .bind(certificate.is_some())
    .bind(certificate.flatten())
    .bind(link.is_some())
    .bind(account)
    .bind(zone)
    .bind(record)
    .execute(call.db())
    .await?;
    let without: bool = sqlx::query_scalar("select certificate_id is null from domain where id = $1").bind(&d.id).fetch_one(call.db()).await?;
    if without {
        certificates::ensure_for(&call.app, &d.id, &me.org.id, false).await?;
    }
    proxy::sync_service(&call.app, &d.service_id, None).await.map_err(|e| told(proxy::explain(&e)))?;
    Ok(warning.map_or(Value::Null, |w| json!({ "warning": w })))
}

/// Removes the record Serve made for a domain.
async fn remove_record(call: &Call, d: &Domain) -> anyhow::Result<()> {
    let (Some(account), Some(zone), Some(record)) = (&d.cloudflare_account_id, &d.cloudflare_zone_id, &d.cloudflare_record_id) else { return Ok(()) };
    let client = Client::of_account(&call.app, account).await?;
    match client.zone(zone).await? {
        Some(zone) => client.remove(&zone, record).await,
        // The zone is gone, and the record with it.
        None => Ok(()),
    }
}

/// Whether Cloudflare stands in front of the record Serve made; null without one.
pub async fn record_state(call: &Call) -> Done {
    let me = manager(call).await?;
    let (d, _) = found(call, &me).await?;
    let (Some(account), Some(zone), Some(record), None) = (&d.cloudflare_account_id, &d.cloudflare_zone_id, &d.cloudflare_record_id, &d.tunnel_id) else { return Ok(Value::Null) };
    let client = Client::of_account(&call.app, account).await?;
    let Ok(Some(zone)) = client.zone(zone).await else { return Ok(Value::Null) };
    let all = client.records(&zone, Some(&d.hostname), None).await.unwrap_or_default();
    Ok(all.iter().find(|r| r.id == *record).map_or(Value::Null, |r| json!({ "proxied": r.proxied })))
}

/// Takes a name from a service. What stays behind comes back as text.
async fn disconnect(call: &Call, me: &Member, d: &Domain, service: &Service, with_record: bool) -> Result<Option<String>> {
    let mut left = Leftovers::default();
    if with_record {
        left.note(format!("DNS record of {}", d.hostname), remove_record(call, d).await);
    }
    sqlx::query("delete from domain where id = $1").bind(&d.id).execute(call.db()).await?;
    if let Some(id) = &d.tunnel_id {
        // Without its last name an app's shared tunnel is over.
        left.note("Cloudflare Tunnel of the closest server", tunnels::end_shared_if_unused(&call.app, id, true).await);
        left.note("Cloudflare Tunnel routes", tunnels::sync_routes(&call.app, id).await);
    }
    left.note(format!("Proxy site of {}", service.name), proxy::sync_service(&call.app, &service.id, None).await);
    left.note(format!("Certificate for {}", d.hostname), certificates::retire_for(&call.app, &d.hostname, &service.server_id, &me.org.id).await.map_err(Into::into));
    let at = Entry { user_id: Some(&me.user.id), organization_id: Some(&me.org.id), project_id: Some(&service.project_id), ..Entry::default() };
    Ok(left.record(call.db(), at).await)
}

pub async fn remove(call: &Call) -> Done {
    let me = manager(call).await?;
    let (d, service) = found(call, &me).await?;
    let warning = disconnect(call, &me, &d, &service, call.arg::<Option<bool>>(1)?.unwrap_or(false)).await?;
    Ok(warning.map_or(Value::Null, |w| json!({ "warning": w })))
}

/// Gives a domain another name: the new one is added just as any other, then the old one goes. Nothing
/// changes when the new one cannot be added.
pub async fn replace(call: &Call) -> Done {
    let me = manager(call).await?;
    let (old, service) = found(call, &me).await?;
    let new: New = call.arg(1)?;
    if old.is_primary && filled(new.redirect_to.clone()).is_some() {
        return Err(told("The primary domain cannot become a redirect. Make another domain primary first."));
    }
    let (id, warning) = connect(call, &me, &service, new).await?;
    let mut warnings: Vec<String> = warning.into_iter().collect();
    if old.is_primary {
        make_primary(call, &Domain { id: id.clone(), redirect_to: None, ..old.clone() }).await?;
    }
    warnings.extend(disconnect(call, &me, &old, &service, old.cloudflare_record_id.is_some()).await?);
    let warning = Some(warnings.join(" ")).filter(|w| !w.is_empty());
    Ok(json!({ "id": id, "warning": warning }))
}

/// Gives a service the name Serve makes for it.
pub async fn generate(call: &Call) -> Done {
    let me = manager(call).await?;
    let service = Service::find(call.db(), &me, &call.text(0)?).await?;
    let Some((name, _)) = domains::automatic(&call.app, &service.slug, &service.server_id).await? else {
        return Err(told("Set a wildcard domain or the public IP of this service's server first."));
    };
    let taken: bool = sqlx::query_scalar("select exists (select 1 from domain where hostname = $1)").bind(name).fetch_one(call.db()).await?;
    if taken {
        return Err(told("The generated domain is already in use."));
    }
    let first = (service.r#type == "compose").then(|| service.compose_services().into_iter().next()).flatten();
    add_generated(call, &service.id, &service.slug, &me.org.id, first.as_deref(), &service.server_id).await?;
    if let Err(e) = proxy::sync_service(&call.app, &service.id, None).await {
        tracing::warn!("The site of {}: {e:#}", service.id);
    }
    Ok(Value::Null)
}

/// Adds the name Serve makes for a service, when there is one and the organization has room for it.
pub async fn add_generated(call: &Call, service_id: &str, slug: &str, organization_id: &str, compose_service: Option<&str>, server_id: &str) -> Result<()> {
    let Some((name, https)) = domains::automatic(&call.app, slug, server_id).await? else { return Ok(()) };
    match require_room(&call.app, organization_id, &json!({ "domains": 1 })).await {
        Err(super::Failure::Told(_)) => return Ok(()),
        room => room?,
    }
    let id = new_id();
    let add = "insert into domain (id, service_id, hostname, https, force_https, generated, compose_service) values ($1, $2, $3, $4, $4, true, $5) on conflict do nothing";
    let done = sqlx::query(add).bind(&id).bind(service_id).bind(name).bind(https).bind(compose_service).execute(call.db()).await?;
    if done.rows_affected() > 0 {
        certificates::ensure_for(&call.app, &id, organization_id, false).await?;
    }
    Ok(())
}

/// The other servers an app runs on: name and public address.
async fn others(call: &Call, service: &Service) -> Result<Vec<(String, String)>> {
    let ids: Vec<String> = service.servers().into_iter().skip(1).collect();
    Ok(sqlx::query_as("select name, public_ip from server where id = any($1) and coalesce(public_ip, '') <> ''").bind(ids).fetch_all(call.db()).await?)
}

pub async fn check_dns(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let (d, service) = found(call, &me).await?;
    let others = others(call, &service).await?;
    let main: Option<String> = sqlx::query_scalar("select name from server where id = $1").bind(&service.server_id).fetch_optional(call.db()).await?;
    let ip = public_ip(call, &service.server_id).await?;
    let expected = Expected { tunnel: d.tunnel_id.is_some(), organization_id: Some(&me.org.id), others: &others };
    let mut out = dns::status(&call.app, &d.hostname, ip.as_deref(), expected).await;
    out["expected"] = json!(ip);
    out["main"] = json!(main);
    Ok(out)
}

/// Leads a name to the app's main server when it leads to another one of the app. Only through the connected
/// account of its zone.
pub async fn point_at_main(call: &Call) -> Done {
    let me = manager(call).await?;
    let (d, service) = found(call, &me).await?;
    if d.tunnel_id.is_some() {
        return Err(told("This domain goes through a Cloudflare Tunnel: it has no record to point at a server."));
    }
    let Some((account, zone)) = cloudflare::of_domain(&call.app, &d.id, &me.org.id).await? else {
        return Err(told(format!("None of your connected Cloudflare accounts holds the zone of {}. Connect it in Cloudflare, or change the record yourself.", d.hostname)));
    };
    let ip = public_ip(call, &service.server_id).await?.ok_or_else(|| told("The main server has no public IP to point the domain at."))?;
    let client = Client::of_account(&call.app, &account).await?;
    let zone = client.zone(&zone).await?.ok_or_else(|| told("The DNS zone was not found."))?;
    let mut moved = false;
    for (_, from) in others(call, &service).await?.iter().filter(|(_, from)| *from != ip) {
        moved |= client.move_to(&zone, &d.hostname, from, &ip, MARK).await.map_err(|e| told(format!("{e:#}")))? != Moved::Untouched;
    }
    if !moved {
        return Err(told(format!("{} does not point at another server of this app. Change its record in Cloudflare yourself.", d.hostname)));
    }
    call.log_on(&me, &service, "domain.dns", format!("Pointed {} at {ip} in Cloudflare", d.hostname)).await;
    Ok(Value::Null)
}

pub async fn retry_certificate(call: &Call) -> Done {
    let me = manager(call).await?;
    let (d, _) = found(call, &me).await?;
    if settings::text(call.db(), "acmeEmail").await?.is_none() {
        return Err(told("Set a Let's Encrypt email in Server settings first."));
    }
    if let Some(id) = certificates::ensure_for(&call.app, &d.id, &me.org.id, true).await?
        && Certificate::find(&call.app, &id).await?.is_some_and(|c| c.status != "active")
    {
        certificates::ask(&call.app, &id, 1).await?;
    }
    Ok(Value::Null)
}
