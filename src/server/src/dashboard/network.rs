//! Domains, certificates and private networks.

use std::collections::HashSet;

use axum::{Json, extract::State};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::servers;
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    api::{iso, iso_opt, org::by_name},
    common::{
        error::{Answer, Error, Result},
        settings,
    },
};

/// Whether one of a certificate's names (exact or `*.` for one level) covers a host.
pub fn covers(names: &[String], hostname: &str) -> bool {
    let host = hostname.to_lowercase();
    names.iter().any(|raw| {
        let name = raw.to_lowercase();
        name == host
            || name.strip_prefix("*.").is_some_and(|base| {
                let first = host.strip_suffix(base).and_then(|rest| rest.strip_suffix('.'));
                first.is_some_and(|label| !label.is_empty() && !label.contains('.'))
            })
    })
}

/// Every domain of the organization, or of one project, with the certificate its proxy serves.
pub async fn domain_list(db: &PgPool, me: &Member, project_id: Option<&str>) -> Result<Value> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        domain: Domain,
        certificate_id: Option<String>,
        service_id: String,
        service_name: String,
        service_status: String,
        server_id: String,
        project_id: String,
        project_name: String,
        environment_name: String,
        server_name: Option<String>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Domain {
        id: String,
        hostname: String,
        https: bool,
        port: Option<i32>,
        compose_service: Option<String>,
        path_prefix: String,
        redirect_to: Option<String>,
        tunnel_id: Option<String>,
        wants_tunnel: bool,
        cloudflare_zone_id: Option<String>,
        generated: bool,
    }
    #[derive(FromRow)]
    struct CertificateRow {
        id: String,
        server_id: String,
        domains: Vec<String>,
        #[sqlx(flatten)]
        shown: Certificate,
    }
    #[derive(FromRow, Serialize, Clone)]
    #[serde(rename_all = "camelCase")]
    struct Certificate {
        status: String,
        provider: String,
        #[serde(serialize_with = "iso_opt")]
        expires_at: Option<DateTime<Utc>>,
    }
    let (rows, certificates) = tokio::try_join!(
        sqlx::query_as::<_, Row>(
            "select d.id, d.hostname, d.https, d.port, d.compose_service, d.path_prefix, d.redirect_to, d.tunnel_id, d.wants_tunnel, d.cloudflare_zone_id, d.generated,
               d.certificate_id, s.id as service_id, s.name as service_name, s.status as service_status, s.server_id, p.id as project_id, p.name as project_name,
               e.name as environment_name, v.name as server_name
             from domain d join service s on s.id = d.service_id join project p on p.id = s.project_id join environment e on e.id = s.environment_id
             left join server v on v.id = s.server_id
             where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) and ($3::text is null or p.id = $3) order by d.hostname",
        )
        .bind(&me.org.id)
        .bind(&me.project_ids)
        .bind(project_id)
        .fetch_all(db),
        sqlx::query_as::<_, CertificateRow>("select id, server_id, domains, status, provider, expires_at from certificate where organization_id = $1")
            .bind(&me.org.id)
            .fetch_all(db),
    )?;
    let many_servers = rows.iter().map(|r| &r.server_id).collect::<HashSet<_>>().len() > 1;
    let rows: Vec<Value> = rows
        .iter()
        .map(|r| {
            // Only certificates on the service's own server can be served by its proxy.
            let here = || certificates.iter().filter(|c| r.domain.https && c.server_id == r.server_id);
            let certificate = here().find(|c| Some(&c.id) == r.certificate_id.as_ref()).or_else(|| here().find(|c| covers(&c.domains, &r.domain.hostname)));
            json!({
                "domain": r.domain,
                "service": { "id": r.service_id, "name": r.service_name, "status": r.service_status },
                "project": { "id": r.project_id, "name": r.project_name },
                "environmentName": r.environment_name,
                "serverName": r.server_name,
                "certificate": certificate.map(|c| &c.shown),
            })
        })
        .collect();
    Ok(json!({ "rows": rows, "manyServers": many_servers, "inProject": project_id.is_some() }))
}

pub async fn domains(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Verified {
        id: String,
        name: String,
        method: String,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
    }
    let list = domain_list(&app.db, &me, None).await?;
    // Other organizations than Root prove they own a domain first, unless that is switched off.
    let verified = if !me.is_root && settings::get(&app.db, "domainVerification").await? != Some(Value::Bool(false)) {
        let rows: Vec<Verified> =
            sqlx::query_as("select id, name, method, created_at from verified_domain where organization_id = $1 order by name").bind(&me.org.id).fetch_all(&app.db).await?;
        Some(rows)
    } else {
        None
    };
    Ok(Json(json!({ "list": list, "verified": verified })))
}

pub async fn certificates(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow)]
    struct Server {
        id: String,
        name: String,
        public_ip: Option<String>,
        proxy_kind: String,
    }
    #[derive(FromRow, Serialize)]
    struct Account {
        id: String,
        name: String,
        provider: String,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Certificate {
        id: String,
        server: Option<String>,
        server_ip: Option<String>,
        name: String,
        domains: Vec<String>,
        provider: String,
        status: String,
        issuer: Option<String>,
        #[serde(serialize_with = "iso_opt")]
        expires_at: Option<DateTime<Utc>>,
        auto_renew: bool,
        last_error: Option<String>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        cert_path: Option<String>,
        key_path: Option<String>,
        proxy_kind: String,
    }
    let keys = ["acmeEmail", "acmeStaging", "serverIp"].map(str::to_owned);
    let (certificates, accounts, all, s, usable) = tokio::try_join!(
        async {
            Ok(sqlx::query_as::<_, Certificate>(
                "select c.id, case when (select count(*) from server) > 1 then v.name end as server, v.public_ip as server_ip, c.name, c.domains, c.provider, c.status,
                   c.issuer, c.expires_at, c.auto_renew, c.last_error, c.created_at, c.cert_path, c.key_path, v.proxy_kind
                 from certificate c join server v on v.id = c.server_id where c.organization_id = $1 order by c.created_at desc",
            )
            .bind(&me.org.id)
            .fetch_all(&app.db)
            .await?)
        },
        async { Ok(sqlx::query_as::<_, Account>("select id, name, provider from cloudflare_account where organization_id = $1").bind(&me.org.id).fetch_all(&app.db).await?) },
        async { Ok(sqlx::query_as::<_, Server>("select id, name, public_ip, proxy_kind from server").fetch_all(&app.db).await?) },
        async { Ok(settings::many(&app.db, &keys).await?) },
        servers::for_organization(&app.db, &me.org.id),
    )?;
    let filled = |key: &str| s.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
    let local_ip = all.iter().find(|v| v.id == "local").and_then(|v| v.public_ip.as_deref());
    let managed: Vec<Value> = all
        .iter()
        .filter(|v| v.proxy_kind != "nginx" && usable.iter().any(|u| u.id == v.id))
        .map(|v| json!({ "name": v.name, "proxy": if v.proxy_kind == "caddy" { "Caddy" } else { "Traefik" } }))
        .collect();
    Ok(Json(json!({
        // The certificate actions check this permission, not the admin role.
        "isAdmin": me.can(Permission::IntegrationsManage),
        "hasAcme": filled("acmeEmail").is_some(),
        "staging": s.get("acmeStaging") == Some(&Value::Bool(true)),
        "proxyManaged": managed,
        "serverIp": local_ip.or(s.get("serverIp").and_then(Value::as_str)),
        "servers": usable,
        "accounts": accounts,
        "certificates": certificates,
    })))
}

/// The networks and servers an organization sees.
pub async fn private_networks(State(app): State<Shared>, me: Member) -> Answer {
    if !me.is_admin && !me.is_instance_admin {
        return Err(Error::go("/"));
    }
    mesh_view(&app, &me).await.map(Json)
}

/// The private networks and servers that an organization sees. In Root these are all; in another its own, and servers
/// shared with it once they take part.
pub async fn mesh_view(app: &crate::App, me: &Member) -> Result<Value> {
    #[derive(FromRow)]
    struct Server {
        id: String,
        name: String,
        mesh: Option<Value>,
        mesh_index: Option<i32>,
        owner_organization_id: Option<String>,
        organization_ids: Option<Vec<String>>,
    }
    #[derive(FromRow)]
    struct Network {
        id: String,
        name: String,
        organization_id: Option<String>,
    }
    impl Server {
        fn enabled(&self) -> bool {
            self.mesh.as_ref().is_some_and(|m| m["enabled"] == Value::Bool(true))
        }
        /// Takes part in the private network.
        fn joined(&self) -> bool {
            self.enabled() && self.mesh_index.is_some()
        }
    }
    let (mut networks, links, mut all, positions) = tokio::try_join!(
        sqlx::query_as::<_, Network>("select id, name, organization_id from private_network").fetch_all(&app.db),
        sqlx::query_as::<_, (String, String)>("select network_id, server_id from private_network_member").fetch_all(&app.db),
        sqlx::query_as::<_, Server>("select id, name, mesh, mesh_index, owner_organization_id, organization_ids from server order by name").fetch_all(&app.db),
        settings::get(&app.db, "networkCanvas"),
    )?;
    networks.sort_by(|a, b| by_name(&a.name, &b.name));
    let own = |s: &Server| s.owner_organization_id.as_deref() == Some(&me.org.id);
    let visible = |s: &Server| {
        if me.is_root {
            return me.is_instance_admin || (me.is_admin && own(s));
        }
        let allowed = own(s) || s.organization_ids.as_ref().is_none_or(|ids| ids.contains(&me.org.id));
        // A server shared with the organization shows once its owner joined it.
        own(s) || (allowed && s.joined())
    };
    all.retain(|s| visible(s) || (me.is_instance_admin && me.is_root));
    let mut by_label: Vec<&Server> = all.iter().collect();
    by_label.sort_by(|a, b| by_name(&a.name, &b.name));
    let networks: Vec<Value> = networks
        .iter()
        .filter(|n| (me.is_instance_admin && me.is_root) || n.organization_id.as_deref() == Some(&me.org.id))
        .map(|n| {
            let members: Vec<Value> = by_label
                .iter()
                .filter(|s| links.iter().any(|(network, server)| *network == n.id && *server == s.id))
                .map(|s| json!({ "id": s.id, "name": s.name, "joined": s.joined() }))
                .collect();
            json!({ "id": n.id, "name": n.name, "organizationId": n.organization_id, "servers": members })
        })
        .collect();
    let shown: Vec<Value> = all
        .iter()
        .map(|s| {
            let mesh = s.mesh.as_ref().filter(|_| s.enabled());
            json!({
                "id": s.id,
                "name": s.name,
                "joined": s.joined(),
                "state": mesh.map(|m| &m["state"]),
                "message": mesh.map(|m| &m["message"]),
                "address": mesh.and(s.mesh_index).map(|i| format!("10.241.{i}.1")),
                "nat": mesh.is_some_and(|m| m["endpoint"].as_str().is_none_or(str::is_empty)),
                "shared": !me.is_root && !own(s),
            })
        })
        .collect();
    Ok(json!({
        "positions": positions.unwrap_or_else(|| json!({})),
        "canArrange": me.is_instance_admin,
        "networks": networks,
        "servers": shown,
    }))
}

#[cfg(test)]
mod tests {
    use super::covers;

    #[test]
    fn wildcards_cover_one_level() {
        let names = ["*.Example.com".to_owned(), "other.test".to_owned()];
        assert!(covers(&names, "a.example.com") && covers(&names, "OTHER.test"));
        assert!(!covers(&names, "example.com") && !covers(&names, "a.b.example.com") && !covers(&names, ".example.com") && !covers(&names, "aexample.com"));
    }
}
