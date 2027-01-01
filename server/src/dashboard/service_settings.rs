//! The settings sections of a service.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::{
    distribution, log_drains, monitoring,
    network::covers,
    servers,
    service::{Server, Service, published_ports, request_log_config},
    service_domains::proxy_form,
    service_overview::domains_of,
    templates::is_installed,
};
use crate::{
    App, Shared,
    access::{permissions::Permission, session::Member},
    api::org::by_name,
    common::{
        error::{Answer, Error, Result},
        settings,
    },
    databases::engines::{engine, health_command},
    instance,
    mesh::Mesh,
    variables::{
        refs::reference_name,
        vars::{self, INFLUX_ORG, Login, Reach, database_url},
    },
};

/// Whether a service has a section. As settings-nav.tsx of the dashboard, which the menu is made from.
fn has_section(s: &Service, section: &str) -> bool {
    let kind = s.r#type.as_str();
    let source = s.source()["type"].as_str();
    let engine = s.database()["engine"].as_str().and_then(engine);
    let is_one_of = |list: &[&str]| engine.is_some_and(|e| list.contains(&e.engine.as_str()));
    match section {
        "general" | "server" | "monitoring" | "log-drains" | "danger" => true,
        "servers" | "deploy" | "runtime" => kind == "app",
        "source" => s.source.is_some(),
        "previews" => s.can_have_previews(),
        "build" => s.build.is_some() && matches!(source, Some("git" | "upload")),
        "compose" | "networking" => s.compose.is_some(),
        "health" => kind == "app" || engine.is_some(),
        "details" | "credentials" | "configuration" | "network" | "public-access" => engine.is_some(),
        "initialization" => engine.is_some_and(|e| e.init_scripts) || is_one_of(&["postgres", "mysql", "mariadb"]),
        "tls" => engine.is_some_and(|e| e.tls),
        "pooling" => is_one_of(&["postgres"]),
        "replica" => is_one_of(REPLICABLE),
        "storage" => kind == "app" || kind == "compose" || engine.is_some(),
        "resources" | "advanced" => kind != "compose",
        "access" => kind == "app" || kind == "compose",
        "webhooks" | "maintenance" => kind != "database",
        _ => false,
    }
}

/// Engines that can have read replicas.
const REPLICABLE: &[&str] = &["postgres", "mysql", "mariadb", "mongodb", "redis", "valkey"];

pub async fn section(State(app): State<Shared>, me: Member, Path((project_id, id, section)): Path<(String, String, String)>) -> Answer {
    #[derive(FromRow, Serialize)]
    struct Credential {
        id: String,
        name: String,
        provider: String,
    }
    #[derive(FromRow, Serialize)]
    struct Registry {
        id: String,
        name: String,
        host: String,
    }
    #[derive(FromRow, Serialize)]
    struct Tag {
        name: String,
        color: String,
    }
    let db = &app.db;
    let s = Service::open(db, &me, &project_id, &id).await?;
    me.need(Permission::ServicesManage)?;
    let section = section.as_str();
    if !has_section(&s, section) {
        return Err(Error::not_found("Page"));
    }
    let server = Server::of(db, &s.server_id).await?;
    if section == "public-access"
        && let Some(cfg) = s.database.as_ref().filter(|_| s.is_database())
    {
        return Ok(Json(json!({ "access": {
            "serviceId": s.id,
            "view": public_access(&app, &me, &s, cfg, &server).await?,
            "canManage": me.can(Permission::ServicesManage) && me.can(Permission::ServicesDeploy),
            "canManageDomain": me.can(Permission::DomainsManage),
        } })));
    }
    // The same card as in Domains: who may reach the app (login wall, guests, password, IPs).
    if section == "access" {
        let dashboard = settings::get(db, "dashboardDomain").await?;
        return Ok(Json(json!({ "options": {
            "serviceId": s.id,
            "initial": proxy_form(s.proxy.as_ref()),
            "isAdmin": me.is_admin,
            "isInstanceAdmin": me.is_instance_admin,
            "hasTls": false,
            "proxyKind": server.proxy_kind,
            "behindProxy": server.is_behind_proxy(),
            "dashboardDomain": dashboard.is_some_and(|d| d.as_str().is_some_and(|d| !d.is_empty())),
        } })));
    }
    // Maintenance mode changes what visitors get, so saving it needs deploy rights.
    if section == "maintenance" {
        me.need(Permission::ServicesDeploy)?;
    }
    let source = s.source();
    let is_image = source["type"] == "image";
    let (credentials, registries) = tokio::try_join!(
        sqlx::query_as::<_, Credential>("select id, name, provider from git_credential where organization_id = $1 order by created_at, id").bind(&me.org.id).fetch_all(db),
        sqlx::query_as::<_, Registry>("select id, name, host from container_registry where organization_id = $1 and $2 order by created_at, id")
            .bind(&me.org.id)
            .bind(is_image)
            .fetch_all(db),
    )?;
    let servers = servers::for_organization(db, &me.org.id).await?;
    let base = prefer_https(settings::public_base_url(db).await?).await;
    let provider = credentials.iter().find(|c| source["type"] == "git" && source["credentialId"] == c.id.as_str()).map(|c| c.provider.as_str());
    let hide = !me.can(Permission::VariablesViewSecrets);
    let secret = s.webhook_secret.as_deref().unwrap_or_default();
    let is_preview = s.parent_service_id.is_some();
    let is_database = s.is_database();
    let mut data = json!({
        "projectId": s.project_id,
        "environmentName": s.environment_name,
        "service": {
            "id": s.id,
            "name": s.name,
            "slug": s.slug,
            "hostname": s.hostname,
            "type": s.r#type,
            "autoDeploy": s.auto_deploy,
            "previewsEnabled": s.previews_enabled,
            "previewDomain": s.preview_domain,
            "isPreview": is_preview,
            "source": if is_image {
                let password = source["registryPassword"].as_str().is_some_and(|p| !p.is_empty());
                json!({ "type": "image", "image": source["image"], "registryId": source["registryId"], "registryUsername": source["registryUsername"], "hasPassword": password })
            } else {
                source.clone()
            },
            "build": s.build,
            "runtime": s.runtime,
            "compose": s.compose.as_ref().map(|c| {
                let mut out = json!({ "mode": c["mode"], "content": c["content"], "isolated": c["isolated"] == true });
                if let Some(path) = c.get("path") {
                    out["path"] = path.clone();
                }
                out
            }),
            "database": s.database.as_ref().map(|d| json!({ "engine": d["engine"], "version": d["version"] })),
            "status": s.status,
            "configFile": s.config_file,
        },
        "db": match &s.database {
            Some(cfg) => of_database(&app, &me, &s, cfg, hide, &servers).await?,
            None => Value::Null,
        },
        "section": section,
        "versions": s.database()["engine"].as_str().and_then(engine).map_or(&[][..], |e| &e.versions),
        "credentials": credentials,
        "imageRegistries": registries,
        "nixpacks": is_installed("nixpacks"),
        "webhookUrl": format!("{base}/api/webhooks/git/{}", s.id),
        "viaGithubApp": provider == Some("github-app"),
        "managedWebhook": matches!(provider, Some("github" | "gitlab" | "gitea" | "bitbucket" | "bitbucket-dc")) && !is_preview,
        "webhookSecret": if hide { "" } else { secret },
        "deployHookUrl": format!("{base}/api/deploy-hooks/{}?token={}", s.id, if hide { "********" } else { secret }),
        "hideSecrets": hide,
        "server": { "id": s.server_id, "name": server.name, "host": server.host, "isLocal": server.is_local },
        // Host paths and privileges: Root admins, for services of the Root organization.
        "isRootAdmin": me.is_instance_admin && me.is_root,
        "commitStatusProblem": null,
        "githubDeploymentsProblem": null,
    });
    match section {
        "maintenance" => {
            let hostnames: Vec<String> = domains_of(db, &[&s.id]).await?.into_iter().map(|d| d.hostname).collect();
            // Its lists match the address of the proxy in front, not the visitor's.
            data["maintenance"] = json!({ "config": s.maintenance, "domains": hostnames, "traefikBehindProxy": server.proxy_kind == "traefik" && server.is_behind_proxy() });
        }
        "previews" => {
            let databases: Vec<(String, String, Option<String>)> = sqlx::query_as(
                "select id, name, database->>'engine' from service
                 where environment_id = $1 and type = 'database' and parent_service_id is null and database->>'engine' is distinct from 'influxdb' order by created_at, id",
            )
            .bind(&s.environment_id)
            .fetch_all(db)
            .await?;
            let shown = |(id, name, kind): &(String, String, Option<String>)| {
                let kind = kind.as_deref().unwrap_or_default();
                json!({ "id": id, "name": name, "engine": kind, "label": engine(kind).map_or("", |e| &e.label) })
            };
            data["previewDatabase"] = json!({
                "config": s.preview_database,
                "previewVars": s.preview_vars.as_ref().and_then(Value::as_object).map(|v| v.keys().collect::<Vec<_>>()).unwrap_or_default(),
                "databases": databases.iter().map(shown).collect::<Vec<_>>(),
            });
        }
        "monitoring" => {
            let domains = domains_of(db, &[&s.id]).await?;
            if !is_database && !is_preview {
                let kept: i32 = sqlx::query_scalar("select count(*)::int from request_log where service_id = $1").bind(&s.id).fetch_one(db).await?;
                data["requestLog"] = json!({ "config": request_log_config(s.request_log.as_ref().unwrap_or(&Value::Null)), "kept": kept, "hasDomains": !domains.is_empty() });
            }
            let url = vars::primary(&domains).map(|d| format!("{}://{}/", if d.is_secure() { "https" } else { "http" }, d.hostname));
            data["monitoring"] = json!({ "monitor": monitoring::summary(db, &s.id).await?["monitor"], "defaultUrl": url });
        }
        "log-drains" => data["logDrains"] = log_drains::view(db, &app.cipher, &me.org.id, me.can(Permission::IntegrationsManage) && me.project_ids.is_none()).await?,
        "general" if !is_preview => {
            let (names, all) = tokio::try_join!(
                sqlx::query_scalar::<_, String>("select t.name from service_tag st join tag t on t.id = st.tag_id where st.service_id = $1 order by t.name")
                    .bind(&s.id)
                    .fetch_all(db),
                sqlx::query_as::<_, Tag>("select name, color from tag where organization_id = $1 order by name").bind(&me.org.id).fetch_all(db),
            )?;
            data["tags"] = json!({ "names": names, "all": all, "canEdit": true });
        }
        "servers" => data["distribution"] = distribution::section(db, &s, &me.org.id, me.is_admin, &servers).await?,
        "source" if source["type"] == "git" => {
            if let Some(id) = source["credentialId"].as_str().filter(|id| !id.is_empty()) {
                data["commitStatusProblem"] = blocked(db, id).await?;
                data["githubDeploymentsProblem"] = blocked(db, &format!("{id}:deployments")).await?;
            }
        }
        _ => {}
    }
    if matches!(section, "deploy" | "compose") && !is_database && !is_preview {
        let rules: Option<Value> = sqlx::query_scalar("select deploy_rules->'approval' from project where id = $1").bind(&s.project_id).fetch_one(db).await?;
        let waits = rules.is_some_and(|r| r["enabled"] == true && r["environmentIds"].as_array().is_none_or(|ids| ids.is_empty() || ids.contains(&json!(s.environment_id))));
        data["approval"] = json!({ "mode": s.deploy_approval, "projectWaits": waits, "canChange": me.can(Permission::DeploysApprove) });
    }
    if section == "deploy" {
        let mut databases: Vec<(String, String)> =
            sqlx::query_as("select id, name from service where environment_id = $1 and type = 'database' order by created_at, id").bind(&s.environment_id).fetch_all(db).await?;
        databases.sort_by(|a, b| by_name(&a.1, &b.1));
        data["deployDatabases"] = databases.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect();
    }
    data["servers"] = json!(servers);
    Ok(Json(json!({ "settings": data })))
}

/// Why a git provider refused what Serve last wrote with these credentials, while it waits to try again.
async fn blocked(db: &PgPool, what: &str) -> Result<Value> {
    let block = settings::get(db, &format!("commitStatusBlock:{what}")).await?.unwrap_or_default();
    Ok(if block["until"].as_i64().is_some_and(|until| until > Utc::now().timestamp_millis()) { block["message"].clone() } else { Value::Null })
}

/// The dashboard's address with https when it answers there too: other services want secure webhooks.
pub async fn prefer_https(base: String) -> String {
    /// What the last try said, for ten minutes.
    static ANSWERS: LazyLock<Mutex<HashMap<String, (bool, Instant)>>> = LazyLock::new(Mutex::default);
    let Some(host) = base.strip_prefix("http://") else { return base };
    let secure = format!("https://{host}");
    let known = ANSWERS.lock().expect("nothing panics while it is held").get(&base).copied();
    let ok = match known.filter(|(_, at)| at.elapsed() < Duration::from_secs(600)) {
        Some((ok, _)) => ok,
        None => {
            let ask = async {
                let answer = instance::http_direct().get(format!("{secure}/api/health")).timeout(Duration::from_secs(5)).send().await?.error_for_status()?;
                reqwest::Result::Ok(serde_json::from_slice::<Value>(&answer.bytes().await?).is_ok_and(|a| a["ok"] == true))
            };
            let ok = ask.await.unwrap_or(false);
            ANSWERS.lock().expect("nothing panics while it is held").insert(base.clone(), (ok, Instant::now()));
            ok
        }
    };
    if ok { secure } else { base }
}

async fn of_database(app: &App, me: &Member, s: &Service, cfg: &Value, hide: bool, servers: &[servers::ServerChoice]) -> Result<Value> {
    let text = |key: &str| cfg[key].as_str().unwrap_or_default();
    let engine = engine(text("engine")).ok_or_else(|| Error::not_found("Service"))?;
    let password = app.cipher.decrypt(text("password")).unwrap_or_default();
    // The address carries the password: masked for roles that may not see secrets.
    let login = Login { username: text("username"), password: if hide { "********" } else { &password }, database: text("database") };
    let host = s.private_host();
    let address = |host: &str, replica: bool| database_url(cfg, login, host, engine.port, Reach { replica, ..Reach::default() });
    // A replica runs on the database's server or one linked to it privately. The others are listed too,
    // unavailable, so it is clear what to do to use them.
    let replica_servers: Vec<Value> = if REPLICABLE.contains(&engine.engine.as_str()) {
        let mesh = Mesh::load(&app.db).await?;
        servers.iter().map(|x| json!({ "id": x.id, "name": x.name, "home": x.id == s.server_id, "linked": mesh.connected(&s.server_id, &x.id) })).collect()
    } else {
        Vec::new()
    };
    let replica = &cfg["replica"];
    let instances = match replica["instances"].as_array().filter(|a| !a.is_empty()) {
        _ if s.values().replicas().is_empty() => json!([]),
        Some(all) => json!(all),
        None => json!([{ "id": "1", "serverId": s.server_id }]),
    };
    let or = |key: &str, default: Value| if cfg[key].is_null() { default } else { cfg[key].clone() };
    let pooler = &cfg["pooler"];
    let mut health = health_command(cfg, &password);
    if !password.is_empty() {
        health = health.replace(&password, "••••••");
    }
    Ok(json!({
        "config": {
            "engine": cfg["engine"],
            "version": cfg["version"],
            "username": cfg["username"],
            "database": cfg["database"],
            "description": cfg["description"],
            "image": cfg["image"],
            "initdbArgs": cfg["initdbArgs"],
            "hostAuthMethod": cfg["hostAuthMethod"],
            "charset": cfg["charset"],
            "collation": cfg["collation"],
            "initScripts": or("initScripts", json!([])),
            "customConfig": cfg["customConfig"],
            "extraArgs": cfg["extraArgs"],
            "tls": cfg["tls"],
            "healthcheck": cfg["healthcheck"],
            "publicPort": cfg["publicPort"],
            "publicBind": or("publicBind", json!("0.0.0.0")),
            "pooler": (!pooler.is_null()).then(|| only(pooler, &["enabled", "mode", "poolSize", "maxClients"])),
            "replica": (!replica.is_null()).then(|| json!({ "enabled": replica["enabled"], "instances": instances, "primed": replica["primed"] == true })),
        },
        "password": if hide { "" } else { &password },
        "token": (engine.engine == "influxdb").then(|| {
            let token = if hide { None } else { app.cipher.decrypt(text("token")) };
            json!({ "value": token.unwrap_or_default(), "organization": INFLUX_ORG })
        }),
        "hideSecrets": hide,
        "isAdmin": me.is_admin,
        "canManage": true,
        "engine": {
            "label": engine.label,
            "image": engine.image,
            "versions": engine.versions,
            "port": engine.port,
            "hasUser": engine.has_user,
            "hasDatabase": engine.has_database,
            "initScripts": engine.init_scripts,
            "config": engine.config,
            "tls": engine.tls,
            "healthcheck": health,
        },
        "internalUrl": address(host, false),
        "refName": reference_name(&s.name),
        "replicaServers": replica_servers,
        "poolerUrl": address(&format!("{host}-pooler"), false),
        "replicaUrl": address(&format!("{host}-replica"), true),
        "dataPath": cfg["dataMountPath"].as_str().filter(|p| !p.is_empty()).unwrap_or(&engine.data_path),
        "defaultDataPath": engine.data_path,
    }))
}

/// These fields of an object, those it has.
fn only(value: &Value, keys: &[&str]) -> Value {
    keys.iter().filter_map(|k| Some(((*k).to_owned(), value.get(k)?.clone()))).collect::<serde_json::Map<_, _>>().into()
}

/// Every way into a database from outside: its own public port and domain, its pooler's and its read replicas'.
/// Addresses are masked for roles that may not see secrets.
async fn public_access(app: &App, me: &Member, s: &Service, cfg: &Value, server: &Server) -> Result<Value> {
    #[derive(FromRow)]
    struct Certificate {
        status: String,
        last_error: Option<String>,
        domains: Vec<String>,
        server_id: String,
        provider: String,
        expires_at: Option<DateTime<Utc>>,
        issuer: Option<String>,
    }
    impl Certificate {
        /// Whether clients accept it. Cloudflare's public certificates stay on its edge: one that can be
        /// uploaded is from its origin authority, whatever its lifetime.
        fn is_trusted(&self) -> bool {
            let of_cloudflare =
                self.provider == "cloudflare-origin" || (self.provider == "custom" && self.issuer.as_ref().is_some_and(|i| i.to_lowercase().contains("cloudflare")));
            // Public certificates live 400 days at most.
            !of_cloudflare && self.expires_at.is_none_or(|at| at - Utc::now() <= chrono::Duration::days(400))
        }
    }
    let db = &app.db;
    let text = |key: &str| cfg[key].as_str().unwrap_or_default();
    let engine = engine(text("engine")).ok_or_else(|| Error::not_found("Service"))?;
    let hide = !me.can(Permission::VariablesViewSecrets);
    let password = if hide { "********".to_owned() } else { app.cipher.decrypt(text("password")).unwrap_or_default() };
    let login = Login { username: text("username"), password: &password, database: text("database") };
    let address = |host: &str, port: i64, reach: Reach| database_url(cfg, login, host, port, reach);
    let mut instances: Vec<(String, String)> = Vec::new();
    if !s.values().replicas().is_empty() {
        match cfg["replica"]["instances"].as_array().filter(|a| !a.is_empty()) {
            Some(all) => instances.extend(all.iter().filter_map(|r| Some((r["id"].as_str()?.to_owned(), r["serverId"].as_str()?.to_owned())))),
            None => instances.push(("1".into(), s.server_id.clone())),
        }
    }
    let mut replica_servers: Vec<&str> = Vec::new();
    for (_, id) in &instances {
        if !replica_servers.contains(&id.as_str()) {
            replica_servers.push(id);
        }
    }
    let ids: Vec<&str> = replica_servers.iter().copied().chain([s.server_id.as_str()]).collect();
    let (mut certificates, tunnels, names) = tokio::try_join!(
        sqlx::query_as::<_, Certificate>(
            "select status, last_error, domains, server_id, provider, expires_at, issuer from certificate where organization_id = $1 order by status = 'active' desc, created_at, id",
        )
        .bind(&me.org.id)
        .fetch_all(db),
        sqlx::query_as::<_, (String, String)>(
            "select t.id, a.name from cloudflare_tunnel t join cloudflare_account a on a.id = t.cloudflare_account_id
             where t.server_id = $1 and a.organization_id = $2 and t.service_id is null order by t.created_at",
        )
        .bind(&s.server_id)
        .bind(&me.org.id)
        .fetch_all(db),
        sqlx::query_as::<_, (String, String, Option<String>)>("select id, name, public_ip from server where id = any($1)").bind(&ids).fetch_all(db),
    )?;
    certificates.retain(Certificate::is_trusted);
    let certificate = |hostname: &str, server: &str| certificates.iter().find(|c| c.server_id == server && covers(&c.domains, hostname));
    let tunnels: Vec<Value> = tunnels.iter().map(|(id, account)| json!({ "id": id, "label": format!("Tunnel of {account}") })).collect();
    let name_of = |id: &str| names.iter().find(|(x, ..)| x == id).map_or("a server", |(_, name, _)| name);
    let has_ip = |id: &str| names.iter().any(|(x, _, ip)| x == id && ip.as_ref().is_some_and(|ip| !ip.is_empty()));
    let is_on = |key: &str| cfg[key]["enabled"] == true;
    let list = |v: &Value| if v.is_array() { v.clone() } else { json!([]) };
    let filled = |v: &Value| v.as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    let port_of = |v: &Value| v.as_i64().filter(|p| *p != 0);
    let published = published_ports(s, server).into_iter().next();
    let public = Reach { public: true, ..Reach::default() };
    let mut view = json!({
        "hideSecrets": hide,
        "engine": { "label": engine.label, "port": engine.port },
        "database": {
            "publicPort": cfg["publicPort"],
            "publicBind": filled(&cfg["publicBind"]).as_deref().unwrap_or("0.0.0.0"),
            "publicAllow": list(&cfg["publicAllow"]),
            "publicUrl": published.as_ref().map(|p| address(p["address"].as_str().unwrap_or_default(), p["host"].as_i64().unwrap_or_default(), public)),
            "publicAddress": published.as_ref().map(|p| &p["label"]),
        },
        "tunnels": tunnels,
        "pooler": null,
        "replicas": null,
        "privateHost": s.private_host(),
    });
    if s.parent_service_id.is_some() {
        return Ok(view);
    }
    let hostname = filled(&cfg["domain"]);
    let in_tunnel = filled(&cfg["domainTunnelId"]).is_some();
    let direct = hostname.as_deref().filter(|_| !in_tunnel);
    let own = hostname.as_deref().and_then(|h| certificate(h, &s.server_id));
    let port = port_of(&cfg["publicPort"]);
    let verified = own.is_some_and(|c| c.status == "active") && is_on("tls");
    view["domain"] = json!({
        "supported": engine.tls,
        "directSupported": engine.tls,
        // With a public IP, a domain on its own port needs nothing on the computers that connect.
        "publicIp": server.public_ip,
        "allow": list(&cfg["publicAllow"]),
        "via": if in_tunnel { "tunnel" } else { "direct" },
        "tunnels": tunnels,
        "tunnelCommand": hostname.as_ref().map(|h| format!("cloudflared access tcp --hostname {h} --url localhost:{}", engine.port)),
        "localUrl": address("localhost", engine.port, Reach::default()),
        "hostname": hostname,
        "port": port.filter(|_| direct.is_some()),
        "url": direct.zip(port).map(|(h, port)| address(h, port, Reach { verified, ..public })),
        // Public access or TLS turned off after the domain was set: the domain does not answer.
        "unreachable": direct.is_some() && (port.is_none() || cfg["publicBind"] == "127.0.0.1" || !is_on("tls")),
        "certificate": own.map(|c| json!({ "status": c.status, "error": c.last_error })),
        "engine": engine.engine,
        "engineLabel": engine.label,
    });
    // The public side of the pooler or of the replicas: (its settings, its containers with their servers).
    let addon = |public_side: &Value, on: &[(String, String)], replica: bool| {
        let mut servers: Vec<&str> = Vec::new();
        for (_, id) in on {
            if !servers.contains(&id.as_str()) {
                servers.push(id);
            }
        }
        let domain = filled(&public_side["domain"]);
        let port = port_of(&public_side["port"]);
        let tunnel = filled(&public_side["tunnelId"]).is_some();
        // PostgreSQL's pooler and replicas speak TLS on their public port themselves; other engines'
        // replicas when the database has TLS on, with the domain's certificate when there is one.
        let tls = engine.engine == "postgres" || is_on("tls");
        let blocked = |id: &str| public_side["unreachable"].as_array().is_some_and(|u| u.contains(&json!(id)));
        let host = domain.clone().or_else(|| server.public_ip.clone().filter(|ip| !ip.is_empty()));
        let url = port.zip(host).filter(|_| !tunnel).map(|(port, host)| address(&host, port, Reach { public: true, verified: domain.is_some() && tls, replica }));
        json!({
            "open": !public_side.is_null(),
            "port": public_side["port"],
            "bind": filled(&public_side["bind"]).as_deref().unwrap_or("0.0.0.0"),
            "allow": list(&public_side["allow"]),
            "domain": public_side["domain"],
            "via": if tunnel { "tunnel" } else { "direct" },
            "tunnelCommand": domain.as_ref().filter(|_| tunnel).map(|d| format!("cloudflared access tcp --hostname {d} --url localhost:5432")),
            "url": url,
            // Only servers the domain leads to (those with a public IP) count for its certificate.
            "certificates": domain.iter().filter(|_| !tunnel).flat_map(|d| {
                servers.iter().filter(|id| has_ip(id) && !blocked(id)).map(move |id| json!({ "serverId": id, "status": certificate(d, id).map_or("missing", |c| &c.status) }))
            }).collect::<Vec<_>>(),
            // What the domain cannot reach: a server with no public IP, or whose port did not answer from
            // outside (a router or firewall in front of it).
            "unreachable": on.iter().filter(|(_, id)| domain.is_some() && (!has_ip(id) || blocked(id))).map(|(replica, id)| {
                json!({ "id": replica, "server": name_of(id), "reason": if has_ip(id) { "blocked" } else { "no-ip" } })
            }).collect::<Vec<_>>(),
            "servers": servers.len(),
            // A domain works through TLS: other engines need it on for the database first.
            "domainNeedsTls": !tls,
            "engine": engine.label,
        })
    };
    if engine.engine == "postgres" && is_on("pooler") {
        view["pooler"] = addon(&cfg["pooler"]["public"], &[(String::new(), s.server_id.clone())], false);
    }
    if !instances.is_empty() {
        view["replicas"] = addon(&cfg["replica"]["public"], &instances, true);
    }
    Ok(view)
}
