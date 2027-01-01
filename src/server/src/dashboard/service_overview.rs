//! A service's first page.

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgPool};

use super::{
    monitoring,
    network::covers,
    organization::number,
    service::{Server, Service, preview_rows, published_ports},
};
use crate::{
    App, Shared,
    access::{permissions::Permission, session::Member},
    api::{iso, iso_opt},
    common::error::{Answer, Error, Result},
    compose,
    databases::engines::engine,
    variables::vars::{self, Domain, INFLUX_ORG, Login, Reach, compose_alias, database_url},
};

pub async fn overview(State(app): State<Shared>, me: Member, Path((project_id, id)): Path<(String, String)>) -> Answer {
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    Ok(Json(match &s.database {
        Some(cfg) if s.is_database() => json!({ "database": of_database(&app, &me, &s, cfg).await?, "imageCheck": s.image_check }),
        _ => {
            let shows_previews = s.can_have_previews() && s.previews_enabled;
            let mut data = of_app(&app, &me, &s).await?;
            data["previews"] = if shows_previews { preview_rows(&app.db, &s.id).await?.into() } else { Value::Null };
            data
        }
    }))
}

#[derive(FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Deployment {
    id: String,
    status: String,
    trigger: String,
    commit_sha: Option<String>,
    commit_message: Option<String>,
    commit_author: Option<String>,
    branch: Option<String>,
    image: Option<String>,
    error: Option<String>,
    #[serde(serialize_with = "iso")]
    created_at: DateTime<Utc>,
    #[serde(serialize_with = "iso_opt")]
    started_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "iso_opt")]
    finished_at: Option<DateTime<Utc>>,
    user_name: Option<String>,
    #[sqlx(skip)]
    commit_url: Option<String>,
}

const DEPLOYMENTS: &str =
    "select d.id, d.status, d.trigger, d.commit_sha, d.commit_message, d.commit_author, d.branch, d.image, d.error, d.created_at, d.started_at, d.finished_at,
   u.name as user_name from deployment d left join \"user\" u on u.id = d.created_by";

/// The domains of some services, the oldest first.
pub async fn domains_of(db: &PgPool, service_ids: &[&str]) -> Result<Vec<Domain>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!("select {} from domain d where d.service_id = any($1) order by d.created_at, d.id", Domain::COLUMNS)))
        .bind(service_ids)
        .fetch_all(db)
        .await?)
}

async fn of_app(app: &App, me: &Member, s: &Service) -> Result<Value> {
    let db = &app.db;
    let (recent, counts, stats) = tokio::try_join!(
        sqlx::query_as::<_, Deployment>(AssertSqlSafe(format!("{DEPLOYMENTS} where d.service_id = $1 order by d.created_at desc limit 6"))).bind(&s.id).fetch_all(db),
        sqlx::query_as::<_, (i32, i32, i32)>(
            "select (select count(*)::int from env_var where service_id = $1), (select count(*)::int from scheduled_task where service_id = $1),
               (select count(*)::int from shared_var where environment_id = $2)",
        )
        .bind(&s.id)
        .bind(&s.environment_id)
        .fetch_one(db),
        sqlx::query_as::<_, (i32, i32, i32)>(
            "select count(*)::int, count(*) filter (where status = 'success')::int, count(*) filter (where status in ('success', 'failed'))::int from deployment where service_id = $1",
        )
        .bind(&s.id)
        .fetch_one(db),
    )?;
    let domains = domains_of(db, &[&s.id]).await?;
    let server = Server::of(db, &s.server_id).await?;
    let main = vars::primary(&domains);
    // The current deployment can be older than the newest few (failed ones after it).
    let current = match recent.iter().find(|d| Some(&d.id) == s.current_deployment_id.as_ref()) {
        Some(d) => Some(d.clone()),
        None => sqlx::query_as(AssertSqlSafe(format!("{DEPLOYMENTS} where d.id = $1"))).bind(&s.current_deployment_id).fetch_optional(db).await?,
    };
    let source = s.source();
    let repository = source["repository"].as_str().filter(|_| source["type"] == "git").unwrap_or_default();
    let shape = |mut d: Deployment| {
        d.commit_url = d.commit_sha.as_deref().filter(|sha| !sha.is_empty()).and_then(|sha| commit_url(repository, sha));
        d
    };
    let content = s.compose.as_ref().and_then(|c| c["content"].as_str());
    let services = s.compose_services();
    let runtime = |key: &str| &s.runtime[key];
    let from = match (source["type"].as_str(), &s.compose) {
        (Some("git"), _) => json!({ "kind": "git", "repository": source["repository"], "branch": source["branch"] }),
        (Some("image"), _) => json!({ "kind": "image", "image": source["image"] }),
        (Some("dockerfile"), _) => json!({ "kind": "dockerfile", "base": source["content"].as_str().and_then(dockerfile_base) }),
        (Some("upload"), _) => json!({ "kind": "upload" }),
        (_, Some(c)) => {
            let template = match c["template"].as_str().filter(|t| !t.is_empty()) {
                Some(id) => app.templates.get(id).await.map(|t| t.name),
                None => None,
            };
            let mut from = json!({ "kind": "compose", "template": template, "mode": c["mode"], "services": services });
            if let Some(path) = c.get("path") {
                from["path"] = path.clone();
            }
            from
        }
        _ => Value::Null,
    };
    let volumes = content.map_or_else(|| runtime("volumes").as_array().map_or(0, Vec::len), compose::mount_count);
    let (total, succeeded, finished) = stats;
    let visible = domains.iter().filter(|d| !d.is_redirect());
    let is_main = |d: &&Domain| main.is_some_and(|m| m.id == d.id);
    let shown: Vec<Value> = visible
        .clone()
        .filter(is_main)
        .chain(visible.clone().filter(|d| !is_main(d)))
        .map(|d| {
            json!({
                "id": d.id,
                "hostname": d.hostname,
                "secure": d.is_secure(),
                "tunnel": d.tunnel_id.is_some(),
                "generated": d.generated,
                "primary": is_main(&d),
                "port": d.port,
                "composeService": d.compose_service,
            })
        })
        .collect();
    let latest = recent.first().filter(|d| current.as_ref().is_none_or(|c| c.id != d.id)).cloned().map(shape);
    #[derive(Serialize)]
    struct At(#[serde(serialize_with = "iso")] DateTime<Utc>);
    let mut data = json!({
        "monitoring": monitoring::summary(db, &s.id).await?,
        // Its server records CPU and memory (the Resources charts).
        "metrics": server.metrics_enabled,
        "projectId": s.project_id,
        "orgId": me.org.id,
        "service": {
            "id": s.id,
            "name": s.name,
            "slug": s.private_host(),
            "type": s.r#type,
            "status": s.status,
            "autoDeploy": s.auto_deploy,
            "previewsEnabled": s.previews_enabled,
            "isPreview": s.preview_pr.is_some(),
            "createdAt": At(s.created_at),
            "serverCount": s.servers().len(),
            "cpuLimit": runtime("cpuLimit"),
            "memoryLimit": runtime("memoryLimit"),
            "composeServiceCount": services.len(),
            "privateAddresses": private_addresses(s, main),
            "imageCheck": s.image_check,
            "volumes": volumes,
            "healthcheckPath": runtime("healthcheckPath"),
            "builder": s.build.as_ref().map(|b| &b["builder"]),
            "rootDir": s.build.as_ref().map(|b| &b["rootDir"]),
            "source": from,
        },
        "server": { "id": s.server_id, "name": server.name, "isLocal": server.is_local },
        "environment": s.environment_name,
        "latest": latest,
        "current": current.map(shape),
        "recent": recent.into_iter().take(5).map(shape).collect::<Vec<_>>(),
        "successRate": (finished > 0).then(|| number(f64::from(succeeded) / f64::from(finished))),
        "deploymentCount": total,
        "redirects": domains.iter().filter(|d| d.is_redirect()).count(),
        // The login wall: who gets past it, for the line under the domains.
        "wall": (!shown.is_empty()).then(|| wall(s.proxy.as_ref()?)).flatten(),
        "domains": shown,
        "published": published_ports(s, &server),
        "counts": { "variables": counts.0, "tasks": counts.1, "shared": counts.2 },
    });
    for key in ["port", "replicas", "restartPolicy"] {
        if let Some(value) = s.runtime.get(key) {
            data["service"][key] = value.clone();
        }
    }
    Ok(data)
}

/// What other services of the environment connect to: a stack answers per service (none when isolated).
fn private_addresses(s: &Service, main: Option<&Domain>) -> Vec<Value> {
    let host = s.private_host();
    let with_port = |host: &str, port: Option<i64>| port.filter(|p| *p != 0).map_or_else(|| host.to_owned(), |p| format!("{host}:{p}"));
    if s.r#type != "compose" {
        return vec![json!({ "name": null, "address": with_port(host, s.runtime["port"].as_i64()) })];
    }
    let Some(content) = s.compose.as_ref().filter(|c| c["isolated"] != true).and_then(|c| c["content"].as_str()) else { return Vec::new() };
    let names = compose::service_names(content);
    let ports = compose::service_ports(content);
    // The one with the stack's main domain, else the first, answers to the stack's own name too.
    let chosen = main.and_then(|d| d.compose_service.as_ref()).filter(|name| names.contains(name)).or(names.first());
    names
        .iter()
        .map(|name| {
            let host = if Some(name) == chosen { host.to_owned() } else { compose_alias(&s.slug, name) };
            json!({ "name": (names.len() > 1).then_some(name), "address": with_port(&host, ports.get(name).and_then(|p| p[0].as_i64())) })
        })
        .collect()
}

/// Who gets past the login wall, in a few words; None when it is off.
pub fn wall(proxy: &Value) -> Option<String> {
    let login = !proxy["login"].is_null() && proxy["login"] != false;
    let guests = proxy["guests"].as_array().map_or(0, Vec::len);
    let people = format!("{guests} guest{}", if guests == 1 { "" } else { "s" });
    match (login, guests) {
        (true, 0) => Some("Team only".into()),
        (true, _) => Some(format!("Team and {people}")),
        (false, 0) => None,
        (false, _) => Some(people),
    }
}

/// The base image of a Dockerfile's last stage (`FROM node:22 AS app` is node:22).
fn dockerfile_base(content: &str) -> Option<String> {
    let from = |line: &&str| line.split_whitespace().next().is_some_and(|word| word.eq_ignore_ascii_case("from")) && line.trim().contains(char::is_whitespace);
    content.lines().rfind(from)?.split_whitespace().skip(1).find(|part| !part.starts_with("--")).map(str::to_owned)
}

/// The web page of a commit, for the address styles of the git servers Serve knows.
fn commit_url(repository: &str, sha: &str) -> Option<String> {
    let web = match repository.strip_prefix("git@").and_then(|rest| rest.split_once(':')) {
        Some((host, path)) if !host.is_empty() => format!("https://{host}/{path}"),
        _ => repository.to_owned(),
    };
    let web = web.strip_suffix(".git").unwrap_or(&web);
    let web = web.strip_suffix('/').unwrap_or(web);
    if !web.starts_with("https://") && !web.starts_with("http://") {
        return None;
    }
    // Bitbucket Data Center clones from /scm/project/repo.
    if let Some((base, path)) = web.rsplit_once("/scm/")
        && let Some((project, repo)) = path.split_once('/').filter(|(p, r)| !p.is_empty() && !r.is_empty() && !r.contains('/'))
    {
        return Some(format!("{base}/projects/{project}/repos/{repo}/commits/{sha}"));
    }
    Some(match web {
        w if w.starts_with("https://bitbucket.org/") => format!("{w}/commits/{sha}"),
        w if w.contains("gitlab") => format!("{w}/-/commit/{sha}"),
        w => format!("{w}/commit/{sha}"),
    })
}

async fn of_database(app: &App, me: &Member, s: &Service, cfg: &Value) -> Result<Value> {
    #[derive(FromRow)]
    struct Certificate {
        status: String,
        last_error: Option<String>,
        domains: Vec<String>,
    }
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Branch {
        id: String,
        name: String,
        status: String,
        size_bytes: Option<i64>,
    }
    let db = &app.db;
    let text = |key: &str| cfg[key].as_str().unwrap_or_default();
    let kind = text("engine");
    let engine = engine(kind).ok_or_else(|| Error::not_found("Service"))?;
    let server = Server::of(db, &s.server_id).await?;
    let published = published_ports(s, &server).into_iter().next();
    // Roles without secret access get the shape of the address, never the password.
    let hide = !me.can(Permission::VariablesViewSecrets);
    let password = if hide { "********".to_owned() } else { app.cipher.decrypt(text("password")).unwrap_or_default() };
    let login = Login { username: text("username"), password: &password, database: text("database") };
    let host = s.private_host();
    let address = |host: &str, port: i64, reach: Reach| database_url(cfg, login, host, port, reach);
    let is_on = |key: &str| cfg[key]["enabled"] == true;
    let monitoring = monitoring::summary(db, &s.id).await?;
    let port = cfg["publicPort"].as_i64().filter(|p| *p != 0);
    let (certificates, tunnels, branches) = tokio::try_join!(
        sqlx::query_as::<_, Certificate>("select status, last_error, domains from certificate where organization_id = $1 and server_id = $2 order by status = 'active' desc")
            .bind(&me.org.id)
            .bind(&s.server_id)
            .fetch_all(db),
        // Tunnels of this server: a domain can go through one instead of a public port (no public IP needed).
        sqlx::query_as::<_, (String, String)>(
            "select t.id, a.name from cloudflare_tunnel t join cloudflare_account a on a.id = t.cloudflare_account_id
             where t.server_id = $1 and a.organization_id = $2 and t.service_id is null order by t.created_at",
        )
        .bind(&s.server_id)
        .bind(&me.org.id)
        .fetch_all(db),
        sqlx::query_as::<_, Branch>("select id, name, status, size_bytes from database_branch where service_id = $1 order by created_at").bind(&s.id).fetch_all(db),
    )?;
    let is_preview = s.parent_service_id.is_some();
    // The database's own domain, with the certificate it serves for it.
    let hostname = cfg["domain"].as_str().filter(|h| !h.is_empty());
    let certificate = hostname.and_then(|h| certificates.iter().find(|c| covers(&c.domains, h)));
    let in_tunnel = cfg["domainTunnelId"].as_str().is_some_and(|t| !t.is_empty());
    let direct = hostname.is_some() && !in_tunnel;
    let verified = certificate.is_some_and(|c| c.status == "active") && is_on("tls");
    let allow = if cfg["publicAllow"].is_array() { cfg["publicAllow"].clone() } else { json!([]) };
    let mut data = json!({
        "serviceId": s.id,
        "projectId": s.project_id,
        "engine": { "label": engine.label, "port": engine.port, "hasUser": engine.has_user, "hasDatabase": engine.has_database },
        "creds": { "username": login.username, "password": login.password, "database": login.database },
        "token": (kind == "influxdb").then(|| {
            let value = if hide { String::new() } else { app.cipher.decrypt(text("token")).unwrap_or_default() };
            json!({ "value": value, "organization": INFLUX_ORG })
        }),
        "internalUrl": address(host, engine.port, Reach::default()),
        // The pooler's and the read replicas' addresses, while they are on.
        "poolerUrl": is_on("pooler").then(|| address(&format!("{host}-pooler"), engine.port, Reach::default())),
        "replicaUrl": is_on("replica").then(|| address(&format!("{host}-replica"), engine.port, Reach { replica: true, ..Reach::default() })),
        "publicUrl": published.as_ref().map(|p| address(p["address"].as_str().unwrap_or_default(), p["host"].as_i64().unwrap_or_default(), Reach { public: true, ..Reach::default() })),
        "host": host,
        "publicPort": cfg["publicPort"],
        "publicBind": cfg["publicBind"].as_str().unwrap_or("0.0.0.0"),
        "publicAllow": allow,
        "publicAddress": published.as_ref().map(|p| &p["label"]),
        "name": s.name,
        "hideSecrets": hide,
        // Public access is saved and then applied with a restart, which needs deploy rights too.
        "canManage": me.can(Permission::ServicesManage) && me.can(Permission::ServicesDeploy),
        "canManageDomain": me.can(Permission::DomainsManage),
        "uptime": monitoring,
        "branches": if is_preview { Vec::new() } else { branches },
    });
    if !is_preview {
        data["domain"] = json!({
            "supported": engine.tls || !tunnels.is_empty(),
            "directSupported": engine.tls,
            // With a public IP, a domain on its own port needs nothing on the computers that connect.
            "publicIp": server.public_ip,
            "allow": allow,
            "via": if in_tunnel { "tunnel" } else { "direct" },
            "tunnels": tunnels.iter().map(|(id, account)| json!({ "id": id, "label": format!("Tunnel of {account}") })).collect::<Vec<_>>(),
            "tunnelCommand": hostname.map(|h| format!("cloudflared access tcp --hostname {h} --url localhost:{}", engine.port)),
            "localUrl": address("localhost", engine.port, Reach::default()),
            "hostname": hostname,
            "port": port.filter(|_| direct),
            "url": hostname.filter(|_| direct).zip(port).map(|(h, port)| address(h, port, Reach { public: true, verified, ..Reach::default() })),
            // Public access or TLS turned off after the domain was set: the domain does not answer.
            "unreachable": direct && (port.is_none() || cfg["publicBind"] == "127.0.0.1" || !is_on("tls")),
            "certificate": certificate.map(|c| json!({ "status": c.status, "error": c.last_error })),
            "engine": kind,
            "engineLabel": engine.label,
        });
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commits_and_base_images() {
        for (repository, url) in [
            ("git@github.com:a/b.git", Some("https://github.com/a/b/commit/x")),
            ("https://gitlab.a.test/a/b/", Some("https://gitlab.a.test/a/b/-/commit/x")),
            ("https://bitbucket.org/a/b.git", Some("https://bitbucket.org/a/b/commits/x")),
            ("https://git.a.test/scm/p/r.git", Some("https://git.a.test/projects/p/repos/r/commits/x")),
            ("ssh://git@a/b", None),
        ] {
            assert_eq!(commit_url(repository, "x").as_deref(), url, "{repository}");
        }
        assert_eq!(dockerfile_base("FROM a AS b\nRUN x\n from --platform=y node:22 AS c\nCMD x").as_deref(), Some("node:22"));
        assert_eq!(dockerfile_base("# FROM a\nFROMAGE x"), None);
    }

    #[test]
    fn who_gets_past_the_wall() {
        assert_eq!(wall(&json!({ "login": true })).as_deref(), Some("Team only"));
        assert_eq!(wall(&json!({ "login": { "roles": [] }, "guests": [1] })).as_deref(), Some("Team and 1 guest"));
        assert_eq!(wall(&json!({ "guests": [1, 2] })).as_deref(), Some("2 guests"));
        assert_eq!(wall(&json!({ "guests": [] })), None);
    }
}
