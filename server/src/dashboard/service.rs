//! The pages of one service: the frame around them and its simple tabs.

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use super::{issues, servers};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member},
    api::{iso, iso_opt},
    common::error::{Answer, Error, Result},
    compose,
    databases::engines::engine,
    variables::vars,
};

#[derive(Clone, FromRow)]
pub struct Service {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    pub organization_id: String,
    pub environment_id: String,
    pub environment_name: String,
    pub name: String,
    pub slug: String,
    pub hostname: Option<String>,
    pub r#type: String,
    pub icon: Option<String>,
    pub status: String,
    pub server_id: String,
    pub parent_service_id: Option<String>,
    pub preview_pr: Option<i32>,
    pub previews_enabled: bool,
    pub preview_domain: Option<String>,
    pub stack_name: Option<String>,
    pub current_deployment_id: Option<String>,
    pub source: Option<Value>,
    pub build: Option<Value>,
    pub runtime: Value,
    pub database: Option<Value>,
    pub compose: Option<Value>,
    pub distribution: Option<Value>,
    pub maintenance: Option<Value>,
    pub request_log: Option<Value>,
    pub proxy: Option<Value>,
    pub image_check: Option<Value>,
    pub auto_deploy: bool,
    pub config_file: Option<Value>,
    pub replica_vars: Option<Value>,
    pub preview_vars: Option<Value>,
    pub preview_database: Option<Value>,
    pub compose_backups: Option<Value>,
    pub proxy_custom: Option<Value>,
    pub deploy_approval: Option<String>,
    pub webhook_secret: Option<String>,
    pub up_during_deploy: bool,
    pub created_at: DateTime<Utc>,
}

const NOTHING: &Value = &Value::Null;

const SELECT: &str =
    "select s.id, s.project_id, p.name as project_name, p.organization_id, s.environment_id, e.name as environment_name, s.name, s.slug, s.hostname, s.type, s.icon, s.status,
  s.server_id, s.parent_service_id, s.preview_pr, s.previews_enabled, s.preview_domain, s.stack_name, s.current_deployment_id, s.source, s.build, s.runtime, s.database,
  s.compose, s.distribution, s.maintenance, s.request_log, s.proxy, s.image_check, s.auto_deploy, s.config_file, s.replica_vars, s.preview_vars, s.preview_database,
  s.compose_backups, s.proxy_custom, s.deploy_approval, s.webhook_secret, s.up_during_deploy, s.created_at
 from service s join project p on p.id = s.project_id join environment e on e.id = s.environment_id";

impl Service {
    /// A service the member may open; anything else is "not found".
    pub async fn open(db: &PgPool, me: &Member, project_id: &str, id: &str) -> Result<Self> {
        let service = Self::find(db, me, id).await?;
        if service.project_id == project_id { Ok(service) } else { Err(Error::not_found("Service")) }
    }

    /// The same without its project in the address.
    pub async fn find(db: &PgPool, me: &Member, id: &str) -> Result<Self> {
        let service = Self::load(db, id).await?.filter(|s| s.organization_id == me.org.id && me.can_access_project(&s.project_id));
        service.ok_or_else(|| Error::not_found("Service"))
    }

    /// For work no member asked for: a deploy, a schedule.
    pub async fn load(db: &PgPool, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} where s.id = $1"))).bind(id).fetch_optional(db).await
    }

    /// All whose own server this is, previews too.
    pub async fn on_server(db: &PgPool, id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} where s.server_id = $1"))).bind(id).fetch_all(db).await
    }

    pub fn href(&self) -> String {
        format!("/projects/{}/services/{}", self.project_id, self.id)
    }

    pub fn source(&self) -> &Value {
        self.source.as_ref().unwrap_or(NOTHING)
    }

    pub fn database(&self) -> &Value {
        self.database.as_ref().unwrap_or(NOTHING)
    }

    pub fn is_database(&self) -> bool {
        self.r#type == "database"
    }

    pub fn into_database(self) -> Result<Self> {
        if self.is_database() { Ok(self) } else { Err(Error::Status(axum::http::StatusCode::BAD_REQUEST, "Not a database.".into())) }
    }

    /// An app that can have a preview per pull request.
    pub fn can_have_previews(&self) -> bool {
        self.r#type == "app" && self.parent_service_id.is_none() && matches!(self.source()["type"].as_str(), Some("git" | "image"))
    }

    pub fn compose_services(&self) -> Vec<String> {
        self.compose.as_ref().and_then(|c| c["content"].as_str()).map(compose::service_names).unwrap_or_default()
    }

    /// The servers it runs on, its own first.
    pub fn servers(&self) -> Vec<String> {
        run_on(&self.server_id, self.distribution.as_ref().filter(|_| self.r#type == "app"))
    }

    /// What the variables it offers are made from.
    pub fn values(&self) -> vars::Source<'_> {
        vars::Source {
            name: &self.name,
            slug: &self.slug,
            hostname: self.hostname.as_deref(),
            kind: &self.r#type,
            runtime: &self.runtime,
            database: self.database.as_ref(),
            compose: self.compose.as_ref(),
        }
    }

    pub fn private_host(&self) -> &str {
        self.hostname.as_deref().filter(|h| !h.is_empty()).unwrap_or(&self.slug)
    }

    /// Where it comes from, for the header.
    fn source_label(&self) -> String {
        let source = self.source();
        let text = |key: &str| source[key].as_str().unwrap_or_default();
        match text("type") {
            "git" => format!("{} · {}", repository_path(text("repository")), text("branch")),
            "image" => text("image").into(),
            "dockerfile" => "Dockerfile".into(),
            "upload" => "Deployed from the CLI".into(),
            // Compose stacks: the icon and name already say what it is.
            _ => self.database.as_ref().map(|d| format!("{} {}", d["engine"].as_str().unwrap_or_default(), d["version"].as_str().unwrap_or_default())).unwrap_or_default(),
        }
    }
}

/// A service's own server and an app's others.
pub fn run_on(own: &str, distribution: Option<&Value>) -> Vec<String> {
    let mut out = vec![own.to_owned()];
    for id in distribution.and_then(|d| d["extraServerIds"].as_array()).into_iter().flatten().filter_map(Value::as_str) {
        if !id.is_empty() && !out.iter().any(|x| x == id) {
            out.push(id.into());
        }
    }
    out
}

/// owner/repo of a git address (https or ssh): the host adds nothing in the header.
fn repository_path(url: &str) -> &str {
    let path = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or(url, |(_, path)| path),
        None => url.split_once('@').filter(|(user, _)| !user.contains(char::is_whitespace)).and_then(|(_, rest)| rest.split_once(':')).map_or(url, |(_, path)| path),
    };
    let path = path.strip_suffix(".git").unwrap_or(path);
    path.strip_suffix('/').unwrap_or(path)
}

#[derive(FromRow)]
pub struct Server {
    pub name: String,
    pub host: String,
    pub public_ip: Option<String>,
    pub is_local: bool,
    pub metrics_enabled: bool,
    pub image_scan: bool,
    pub proxy_kind: String,
    pub proxy_config: Option<Value>,
    pub trusted_proxies: Option<Value>,
    pub wildcard_domain: Option<String>,
    pub sslip_fallback: bool,
}

impl Server {
    /// A proxy or load balancer in front of it is trusted for visitors' addresses.
    pub fn is_behind_proxy(&self) -> bool {
        self.trusted_proxies.as_ref().is_some_and(|t| t["ranges"].as_array().is_some_and(|r| !r.is_empty()) || t["cloudflare"] == true || t["machine"] == true)
    }

    pub async fn of(db: &PgPool, id: &str) -> Result<Self> {
        Ok(sqlx::query_as("select name, host, public_ip, is_local, metrics_enabled, image_scan, proxy_kind, proxy_config, trusted_proxies, wildcard_domain, sslip_fallback from server where id = $1").bind(id).fetch_one(db).await?)
    }
}

/// Host ports a service publishes, with the address to reach each.
pub fn published_ports(s: &Service, server: &Server) -> Vec<Value> {
    let of_database = [json!({
        "host": s.database()["publicPort"],
        "container": s.database()["engine"].as_str().and_then(engine).map(|e| e.port),
        "protocol": "tcp",
        "bindAddress": s.database()["publicBind"],
    })];
    let mappings: &[Value] = match s.r#type.as_str() {
        "database" if s.database()["publicPort"].as_i64().is_some_and(|p| p != 0) => &of_database,
        "app" => s.runtime["ports"].as_array().map_or(&[], Vec::as_slice),
        "compose" => s.compose.as_ref().and_then(|c| c["ports"].as_array()).map_or(&[], Vec::as_slice),
        _ => &[],
    };
    let public = server.public_ip.as_deref().unwrap_or(if server.is_local { "localhost" } else { &server.host });
    mappings
        .iter()
        .map(|p| {
            let bind = p["bindAddress"].as_str().unwrap_or("0.0.0.0");
            let address = if bind == "127.0.0.1" { "localhost" } else { public };
            let label = format!("{address}:{}", p["host"]);
            json!({
                "host": p["host"],
                "container": p["container"],
                "protocol": p["protocol"],
                "bindAddress": bind,
                "address": address,
                "url": (p["protocol"] == "tcp").then(|| format!("http://{label}")),
                "label": label,
            })
        })
        .collect()
}

/// What the header, the menu and the simple tabs of a service need. Its live state is GET /api/services/{id}/live.
pub async fn frame(State(app): State<Shared>, me: Member, Path((project_id, id)): Path<(String, String)>) -> Answer {
    #[derive(FromRow, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Sibling {
        id: String,
        name: String,
        r#type: String,
        icon: Option<String>,
        status: String,
        engine: Option<String>,
        source_type: Option<String>,
    }
    #[derive(FromRow, Serialize)]
    struct Tag {
        id: String,
        name: String,
        color: String,
    }
    let db = &app.db;
    let s = Service::open(db, &me, &project_id, &id).await?;
    let server = Server::of(db, &s.server_id).await?;
    let (siblings, tags, previews, parent) = tokio::try_join!(
        // For the switcher in the breadcrumb; previews stay out.
        sqlx::query_as::<_, Sibling>(
            "select id, name, type, icon, status, database->>'engine' as engine, source->>'type' as source_type from service
             where environment_id = $1 and parent_service_id is null order by name",
        )
        .bind(&s.environment_id)
        .fetch_all(db),
        sqlx::query_as::<_, Tag>("select t.id, t.name, t.color from service_tag st join tag t on t.id = st.tag_id where st.service_id = $1 order by t.name")
            .bind(&s.id)
            .fetch_all(db),
        sqlx::query_scalar::<_, i32>("select count(*)::int from service where parent_service_id = $1 and type = 'app' and preview_pr is not null").bind(&s.id).fetch_one(db),
        sqlx::query_as::<_, (String, String)>("select id, name from service where id = $1")
            .bind(s.parent_service_id.as_ref().filter(|_| s.preview_pr.is_some()))
            .fetch_optional(db),
    )?;
    let problems = issues::of_services(db, &[&s.id]).await?.remove(&s.id).unwrap_or_default();
    let can_choose_server = servers::for_organization(db, &me.org.id).await?.len() > 1;
    let e = s.database.as_ref().and_then(|d| engine(d["engine"].as_str()?));
    let maintenance = s.maintenance.as_ref().unwrap_or(NOTHING);
    Ok(Json(json!({
        "project": { "id": s.project_id, "name": s.project_name },
        "environment": s.environment_name,
        "service": {
            "id": s.id,
            "name": s.name,
            "type": s.r#type,
            "environmentId": s.environment_id,
            "isPreview": s.parent_service_id.is_some(),
            "previews": (s.can_have_previews() && (s.previews_enabled || previews > 0)).then_some(previews),
            "metrics": server.metrics_enabled,
            "security": server.image_scan && s.parent_service_id.is_none(),
            "tags": tags,
            "parent": parent.map(|(id, name)| json!({ "id": id, "name": name, "pr": s.preview_pr })),
            "icon": s.icon,
            "stack": s.stack_name,
            "engine": s.database.as_ref().map(|d| &d["engine"]),
            "sourceType": s.source.as_ref().map(|v| &v["type"]),
            "sourceLabel": s.source_label(),
        },
        // Only worth showing when the organization can deploy to more than one.
        "server": can_choose_server.then(|| json!({ "id": s.server_id, "name": server.name })),
        "ports": published_ports(&s, &server).iter().map(|p| json!({ "label": p["label"], "url": p["url"], "protocol": p["protocol"] })).collect::<Vec<_>>(),
        "issues": problems,
        "siblings": siblings,
        "maintenance": (!s.is_database()).then(|| json!({ "enabled": maintenance["enabled"] == Value::Bool(true), "since": maintenance["since"] })),
        // What its menu and simple tabs go by.
        "menu": {
            "settings": {
                "type": s.r#type,
                "hasSource": s.source.is_some(),
                "gitSource": matches!(s.source()["type"].as_str(), Some("git" | "upload")),
                "hasBuild": s.build.is_some(),
                "hasCompose": s.compose.is_some(),
                "previews": s.can_have_previews(),
                "db": e.map(|e| json!({ "engine": e.engine, "initScripts": e.init_scripts, "tls": e.tls })),
            },
            "composeServices": s.compose_services(),
            "proxy": server.proxy_kind != "none",
        },
        "ownServer": server.name,
    })))
}

pub async fn deployment(State(app): State<Shared>, me: Member, Path((project_id, id, deployment_id)): Path<(String, String, String)>) -> Answer {
    #[derive(FromRow, Serialize)]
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
        /// A compose deployment recorded what it ran: it can be rolled back to.
        snapshot: bool,
        upload: Option<Value>,
        #[serde(serialize_with = "iso")]
        created_at: DateTime<Utc>,
        user_name: Option<String>,
    }
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    let mut d: Deployment = sqlx::query_as(
        "select d.id, d.status, d.trigger, d.commit_sha, d.commit_message, d.commit_author, d.branch, d.image, d.compose_snapshot is not null as snapshot, d.upload, d.created_at,
           u.name as user_name
         from deployment d left join \"user\" u on u.id = d.created_by where d.id = $1 and d.service_id = $2",
    )
    .bind(&deployment_id)
    .bind(&s.id)
    .fetch_optional(&app.db)
    .await?
    .ok_or_else(|| Error::not_found("Deployment"))?;
    d.upload = d.upload.filter(|u| !u.is_null()).map(|u| json!({ "files": u["files"], "size": u["size"], "dirty": u["dirty"] }));
    let repository = s.source()["repository"].as_str().filter(|_| s.source()["type"] == "git").map(|r| r.strip_suffix(".git").unwrap_or(r));
    Ok(Json(json!({
        "backHref": format!("{}/deployments", s.href()),
        "serviceType": s.r#type,
        "isCurrent": s.current_deployment_id.as_ref() == Some(&d.id),
        "repoUrl": repository,
        "deployment": d,
    })))
}

/// The open pull request previews of an app, newest pull request first: loadPreviews() of the previews tab.
pub async fn preview_rows(db: &PgPool, service_id: &str) -> Result<Vec<Value>> {
    #[derive(FromRow)]
    struct Row {
        id: String,
        pr: i32,
        status: String,
        branch: Option<String>,
        url: Option<String>,
        created_at: DateTime<Utc>,
        database: bool,
        deployment_id: Option<String>,
        deployment_status: Option<String>,
        title: Option<String>,
        sha: Option<String>,
        deployed_at: Option<DateTime<Utc>>,
    }
    #[derive(Serialize)]
    struct At(#[serde(serialize_with = "iso_opt")] Option<DateTime<Utc>>);
    let rows: Vec<Row> = sqlx::query_as(
        "select s.id, s.preview_pr as pr, s.status, case when s.source->>'type' = 'git' then s.source->>'branch' end as branch, s.created_at,
           exists (select from service c where c.parent_service_id = s.id) as database,
           (select case when d.https then 'https://' else 'http://' end || d.hostname from domain d where d.service_id = s.id and coalesce(d.redirect_to, '') = ''
             order by d.is_primary desc, d.generated, d.created_at limit 1) as url,
           l.id as deployment_id, l.status as deployment_status, l.commit_message as title, l.commit_sha as sha, l.created_at as deployed_at
         from service s left join lateral (select * from deployment d where d.service_id = s.id order by d.created_at desc limit 1) l on true
         where s.parent_service_id = $1 and s.type = 'app' and s.preview_pr is not null order by s.preview_pr desc",
    )
    .bind(service_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "pr": r.pr,
                "status": r.status,
                "branch": r.branch,
                "url": r.url,
                "createdAt": At(Some(r.created_at)),
                "database": r.database,
                "deployment": r.deployment_id.map(|id| json!({ "id": id, "status": r.deployment_status, "title": r.title, "sha": r.sha, "createdAt": At(r.deployed_at) })),
            })
        })
        .collect())
}

pub async fn previews(State(app): State<Shared>, me: Member, Path((project_id, id)): Path<(String, String)>) -> Answer {
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    if !s.can_have_previews() {
        return Err(Error::go(s.href()));
    }
    Ok(Json(json!({
        "projectId": s.project_id,
        "serviceId": s.id,
        "enabled": s.previews_enabled,
        "image": s.source()["image"].as_str().filter(|_| s.source()["type"] == "image"),
        "previewDomain": s.preview_domain,
        "canManage": me.can(Permission::ServicesManage),
        "canDeploy": me.can(Permission::ServicesDeploy),
        "previews": preview_rows(&app.db, &s.id).await?,
    })))
}

/// What the request log of a service keeps.
pub fn request_log_config(saved: &Value) -> Value {
    let mut statuses: Vec<i64> = match saved["statuses"].as_array() {
        Some(all) => all.iter().filter_map(Value::as_i64).filter(|n| (2..=5).contains(n)).collect(),
        None => vec![4, 5],
    };
    statuses.sort_unstable();
    statuses.dedup();
    let days = saved["days"].as_i64().filter(|d| *d >= 1).unwrap_or(7);
    let ips = if saved["ips"].is_null() { Value::Bool(true) } else { saved["ips"].clone() };
    json!({ "enabled": saved["enabled"] == true, "days": days, "statuses": statuses, "ips": ips })
}

/// What the request log keeps and where to set it up; None without a domain, as nothing reaches the proxy then.
async fn request_log(db: &PgPool, s: &Service) -> Result<Option<Value>> {
    let has_domain: bool = sqlx::query_scalar("select exists (select from domain where service_id = $1)").bind(&s.id).fetch_one(db).await?;
    if s.is_database() || !has_domain {
        return Ok(None);
    }
    // A preview keeps requests as the app it belongs to is set up to.
    let (owner, saved): (&str, Option<Value>) = match &s.parent_service_id {
        Some(parent) => (parent, sqlx::query_scalar::<_, Option<Value>>("select request_log from service where id = $1").bind(parent).fetch_optional(db).await?.flatten()),
        None => (&s.id, s.request_log.clone()),
    };
    let saved = saved.unwrap_or_default();
    let config = request_log_config(&saved);
    Ok(Some(json!({
        "enabled": config["enabled"],
        "statuses": config["statuses"],
        "settingsHref": format!("/projects/{}/services/{owner}/settings/monitoring#request-log", s.project_id),
    })))
}

pub async fn metrics(State(app): State<Shared>, me: Member, Path((project_id, id)): Path<(String, String)>) -> Answer {
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    let resources = Server::of(&app.db, &s.server_id).await?.metrics_enabled;
    let log = request_log(&app.db, &s).await?;
    // Nothing to show: no metrics and no request counts (the tab is hidden too).
    if !resources && log.is_none() {
        return Err(Error::not_found("Page"));
    }
    Ok(Json(json!({ "serviceId": s.id, "hasDomains": log.is_some(), "resources": resources, "requestLog": log })))
}

pub async fn logs(State(app): State<Shared>, me: Member, Path((project_id, id)): Path<(String, String)>) -> Answer {
    me.need(Permission::LogsView)?;
    let s = Service::open(&app.db, &me, &project_id, &id).await?;
    let replicas = s.runtime["replicas"].as_i64().filter(|n| *n != 0).unwrap_or(1).clamp(1, 20);
    let pooler = s.database()["engine"] == "postgres" && s.database()["pooler"]["enabled"] == true;
    let values = s.values();
    let copies = values.replicas();
    // A tab per container: (what it is asked for by, its label).
    let mut tabs: Vec<(String, Option<String>)> = Vec::new();
    let on_servers = s.servers();
    if s.is_database() && (pooler || !copies.is_empty()) {
        tabs.push(("database".into(), Some("Database".into())));
        if pooler {
            tabs.push(("pooler".into(), Some("Pooler".into())));
        }
        tabs.extend(copies.iter().map(|id| (format!("replica-{id}"), Some(format!("Replica {id}")))));
    } else if on_servers.len() > 1 {
        let names: Vec<(String, String)> = sqlx::query_as("select id, name from server where id = any($1)").bind(&on_servers).fetch_all(&app.db).await?;
        if names.len() > 1 {
            for id in &on_servers {
                let name = names.iter().find(|(x, _)| x == id).map_or(id, |(_, name)| name);
                tabs.extend((1..=replicas).map(|n| (format!("{id}:{n}"), Some(format!("{name} · Replica {n}")))));
            }
        }
    }
    if tabs.is_empty() {
        tabs = match s.r#type.as_str() {
            "compose" => s.compose_services().into_iter().map(|name| (name, None)).collect(),
            // Replicas on this server, numbered like their containers.
            kind => (1..=if kind == "app" { replicas } else { 1 }).map(|n| (n.to_string(), None)).collect(),
        };
    }
    let labels: serde_json::Map<String, Value> = tabs.iter().filter_map(|(id, label)| Some((id.clone(), json!(label.as_ref()?)))).collect();
    let mut out = json!({
        "serviceId": s.id,
        "name": s.slug,
        "containers": tabs.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        "replicas": s.r#type == "app",
        "requestLog": request_log(&app.db, &s).await?,
    });
    if !labels.is_empty() {
        out["labels"] = Value::Object(labels);
    }
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::repository_path;

    #[test]
    fn repositories_without_their_host() {
        for (url, path) in [
            ("https://github.com/a/b.git", "a/b"),
            ("https://token@git.test:8443/group/sub/b", "group/sub/b"),
            ("git@github.com:a/b.git", "a/b"),
            ("ssh://git@host/a/b/", "a/b"),
            ("a/b", "a/b"),
        ] {
            assert_eq!(repository_path(url), path);
        }
    }
}
