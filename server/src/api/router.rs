//! One way in for every route of /api/v1. data/api/openapi.json says which routes there are, what each needs and
//! takes; it was made from the routes of the Node server and is what GET /openapi.json answers. A route runs as its
//! token: the actions of the dashboard it calls check its rights again, as they do for a person.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, SecondsFormat};
use serde_json::{Map, Value, json};
use sqlx::FromRow;
use tower::ServiceExt;
use url::form_urlencoded;

use super::{custom, table};
use crate::{
    App, Shared,
    access::{
        auth::{Auth, is_instance_admin, token_auth},
        permissions::Permission,
        session::{self, Member},
    },
    actions::{self, Call, Failure},
    common::{
        error::{Error, Result},
        schema::Schema,
        settings,
    },
    dashboard::Service,
    instance,
};

const SPEC: &str = include_str!("../../data/api/openapi.json");
/// The largest JSON body. Files have no limit here.
const MAX_BODY: usize = 10 * 1024 * 1024;

/* The table */

pub struct Route {
    /// "POST /services/{serviceId}/deploy".
    pub key: String,
    needs: Vec<String>,
    status: StatusCode,
    body: Option<(Value, OnceLock<Schema>)>,
    /// The rules of the query, as an object.
    query: Option<(Value, OnceLock<Schema>)>,
    /// A file, read by the route itself.
    takes_file: bool,
}

struct Table {
    paths: matchit::Router<BTreeMap<String, Route>>,
}

static TABLE: LazyLock<Table> = LazyLock::new(|| {
    let spec: Value = serde_json::from_str(SPEC).expect("the file is JSON");
    let mut paths = matchit::Router::new();
    for (path, methods) in spec["paths"].as_object().into_iter().flatten() {
        let mut of_path = BTreeMap::new();
        for (method, o) in methods.as_object().into_iter().flatten() {
            let method = method.to_uppercase();
            let content = o["requestBody"]["content"].as_object();
            let json = content.and_then(|c| c.get("application/json")).map(|c| c["schema"].clone());
            let (mut properties, mut required) = (Map::new(), Vec::new());
            for p in o["parameters"].as_array().into_iter().flatten().filter(|p| p["in"] == "query") {
                let name = p["name"].as_str().unwrap_or_default();
                properties.insert(name.into(), p["schema"].clone());
                if p["required"] == true {
                    required.push(name.to_owned());
                }
            }
            let good = o["responses"].as_object().into_iter().flatten().find_map(|(s, _)| s.parse::<u16>().ok().filter(|s| *s < 300));
            of_path.insert(
                method.clone(),
                Route {
                    key: format!("{method} {path}"),
                    needs: o["x-permissions"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect(),
                    status: good.and_then(|s| StatusCode::from_u16(s).ok()).unwrap_or(StatusCode::OK),
                    takes_file: content.is_some() && json.is_none(),
                    body: json.map(|j| (j, OnceLock::new())),
                    query: (!properties.is_empty()).then(|| (json!({ "type": "object", "properties": properties, "required": required }), OnceLock::new())),
                },
            );
        }
        paths.insert(path.clone(), of_path).expect("two paths are not the same");
    }
    Table { paths }
});

/// An operation as the AI tools read about it.
pub struct Operation {
    pub method: String,
    pub path: String,
    pub group: String,
    pub summary: String,
    pub description: String,
    pub needs: Vec<String>,
    /// Their rules, as JSON Schema.
    pub query: Option<Value>,
    pub body: Option<Value>,
    /// It takes or gives a file.
    pub is_file: bool,
}

/// All of them, as they stand in the document.
pub fn operations() -> &'static [Operation] {
    static ALL: LazyLock<Vec<Operation>> = LazyLock::new(|| {
        let spec: Value = serde_json::from_str(SPEC).expect("the file is JSON");
        let mut out = Vec::new();
        for (path, methods) in spec["paths"].as_object().into_iter().flatten() {
            for (method, o) in methods.as_object().into_iter().flatten() {
                let method = method.to_uppercase();
                let route = TABLE.paths.at(path).ok().and_then(|f| f.value.get(&method));
                let gives = o["responses"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(_, r)| r["content"].as_object())
                    .flatten()
                    .any(|(kind, _)| !kind.starts_with("text/") && kind != "application/json");
                let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
                // The last line of a description says what it needs: that is told on its own.
                let description = text(&o["description"]);
                let description = description.rsplit_once("\n\nNeeds: ").map_or(if description.starts_with("Needs: ") { "" } else { description.as_str() }, |(d, _)| d).to_owned();
                out.push(Operation {
                    path: path.clone(),
                    group: text(&o["tags"][0]),
                    summary: text(&o["summary"]),
                    description,
                    needs: route.map(|r| r.needs.clone()).unwrap_or_default(),
                    query: route.and_then(|r| r.query.as_ref()).map(|q| q.0.clone()),
                    body: route.and_then(|r| r.body.as_ref()).map(|b| b.0.clone()),
                    is_file: gives || route.is_some_and(|r| r.takes_file),
                    method,
                });
            }
        }
        out
    });
    &ALL
}

/// The one that a request runs.
pub fn operation(method: &str, path: &str) -> Option<&'static Operation> {
    let path = format!("/{}", path.trim_matches('/'));
    let key = &TABLE.paths.at(&path).ok()?.value.get(method)?.key;
    operations().iter().find(|o| key.strip_prefix(&o.method).is_some_and(|k| k[1..] == o.path))
}

fn document(base: &str) -> Value {
    let mut spec: Value = serde_json::from_str(SPEC).expect("the file is JSON");
    spec["info"]["version"] = instance::version().into();
    spec["servers"] = json!([{ "url": format!("{}/api/v1", base.trim_end_matches('/')) }]);
    spec
}

/// Values that the rules have for what is left out.
fn fill(rule: &Value, value: &mut Value) {
    for form in [&rule["anyOf"], &rule["oneOf"]].into_iter().flat_map(|f| f.as_array().into_iter().flatten()) {
        // The one it is meant to be: its fixed fields are the same.
        let fixed = form["properties"].as_object().into_iter().flatten().filter_map(|(k, r)| r.get("const").map(|c| (k, c)));
        let is_kind = form["type"].as_str().is_none_or(|t| (t == "object") == value.is_object() && (t == "array") == value.is_array());
        if is_kind && fixed.into_iter().all(|(k, c)| value.get(k) == Some(c)) {
            fill(form, value);
            break;
        }
    }
    match value {
        Value::Object(o) => {
            for (k, r) in rule["properties"].as_object().into_iter().flatten() {
                match o.get_mut(k) {
                    Some(v) => fill(r, v),
                    None => {
                        if let Some(d) = r.get("default") {
                            o.insert(k.clone(), d.clone());
                        }
                    }
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| fill(&rule["items"], v)),
        _ => {}
    }
}

/// The one of several forms that a body is meant to be: its fixed fields are the same. So an error names the field that is
/// wrong, and not all the forms.
fn meant<'a>(rules: &'a Value, value: &Value) -> Option<&'a Value> {
    let forms = [&rules["oneOf"], &rules["anyOf"]].into_iter().find_map(Value::as_array)?;
    let fixed = |f: &Value| f["properties"].as_object().into_iter().flatten().filter_map(|(k, r)| Some((k.clone(), r.get("const")?.clone()))).collect::<Vec<_>>();
    forms.iter().find(|f| {
        let all = fixed(f);
        !all.is_empty() && all.iter().all(|(k, c)| value.get(k) == Some(c))
    })
}

fn checked((rules, schema): &(Value, OnceLock<Schema>), mut value: Value, place: &str) -> Result<Value> {
    if let Some(form) = meant(rules, &value) {
        return checked(&(form.clone(), OnceLock::new()), value, place);
    }
    let schema = schema.get_or_init(|| Schema::of(rules.clone()));
    if let Some(why) = schema.problems(&value).into_iter().next() {
        // "name: it is…" stands under the body, "it is…" is the body.
        let (at, why) = match why.split_once(": ") {
            Some((at, rest)) if !at.contains(' ') => (format!("{place}.{at}"), rest.to_owned()),
            _ => (place.to_owned(), why),
        };
        return Err(bad(format!("{at}: {why}")));
    }
    fill(rules, &mut value);
    Ok(value)
}

/// A query's values are text: numbers are read as such.
fn query_of(route: &Route, uri: &Uri) -> Result<Value> {
    let Some(rules) = &route.query else { return Ok(Value::Null) };
    let mut out = Map::new();
    for (k, v) in form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        let v = match rules.0["properties"][k.as_ref()]["type"].as_str() {
            Some("integer" | "number") => v.trim().parse::<i64>().map_or_else(|_| json!(v), Value::from),
            _ => json!(v),
        };
        match out.get_mut(k.as_ref()) {
            // Given twice.
            Some(Value::Array(a)) => a.push(v),
            Some(one) => *one = json!([one.clone(), v]),
            None => {
                out.insert(k.into_owned(), v);
            }
        }
    }
    checked(rules, Value::Object(out), "query")
}

/* A request */

pub fn bad(message: impl Into<String>) -> Error {
    Error::Status(StatusCode::BAD_REQUEST, message.into())
}

pub fn status(code: u16, message: impl Into<String>) -> Error {
    Error::Status(StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST), message.into())
}

/// A request for a route, with its input checked.
pub struct Req {
    pub app: Shared,
    pub auth: Auth,
    pub me: Member,
    params: HashMap<String, String>,
    pub body: Value,
    pub query: Value,
    pub headers: HeaderMap,
    /// What a route that takes a file reads.
    file: Mutex<Option<Body>>,
}

pub enum Out {
    Json(Value),
    Raw(Box<Response>),
}

impl From<Value> for Out {
    fn from(v: Value) -> Self {
        Self::Json(v)
    }
}

impl From<Response> for Out {
    fn from(r: Response) -> Self {
        Self::Raw(Box::new(r))
    }
}

pub type Done = Result<Out>;

/// How an action's refusal reads as a status.
fn status_for(message: &str) -> StatusCode {
    let m = message.to_lowercase();
    let has = |all: &[&str]| all.iter().any(|w| m.contains(w));
    let starts = |all: &[&str]| all.iter().any(|w| m.starts_with(w));
    if has(&["not found", "no longer exists"]) {
        StatusCode::NOT_FOUND
    } else if starts(&["your role cannot", "only admins", "only organization admins", "only instance admins"]) || has(&["need to be an admin", "not allowed", "permission"]) {
        StatusCode::FORBIDDEN
    } else if has(&["already exists", "already in use", "is defined twice", "already running", "in progress"]) {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    }
}

impl Req {
    pub fn param(&self, name: &str) -> &str {
        self.params.get(name).map(String::as_str).unwrap_or_default()
    }

    /// A query parameter that means yes.
    pub fn asks(&self, name: &str) -> bool {
        matches!(self.query[name].as_str(), Some("1" | "true"))
    }

    pub fn take_file(&self) -> Body {
        self.file.lock().expect("nothing panics while it is held").take().unwrap_or_default()
    }

    /// Runs an action of the dashboard as the token.
    pub async fn act(&self, name: &str, args: Vec<Value>) -> Result<Value> {
        let call = Call::new(self.app.clone(), self.headers.clone(), args);
        match actions::run(name, &call).await.ok_or_else(|| Error::not_found("The action"))? {
            Ok(data) => Ok(data),
            Err(Failure::Told(message)) => Err(Error::Status(status_for(&message), message)),
            Err(Failure::Go(_)) => Err(status(403, "This token cannot do this.")),
            Err(Failure::Internal(e)) => {
                tracing::error!("[api] {name}: {e:#}");
                Err(status(500, "Something went wrong. Check the server logs for details."))
            }
        }
    }

    /// For an option that needs more than its route: refused before anything is saved.
    pub fn need(&self, p: Permission) -> Result<()> {
        if self.auth.can(p) { Ok(()) } else { Err(status(403, format!("This token cannot do this. It needs: {}.", label(p.id())))) }
    }

    /// What an SQL query gives, as JSON. Columns that end with "At" are times.
    pub async fn rows(&self, sql: &str, binds: &[&str]) -> Result<Vec<Value>> {
        let text = format!("select to_json(t) from ({sql}) t");
        let mut q = sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(text));
        for b in binds {
            q = q.bind(*b);
        }
        let mut rows = q.fetch_all(&self.app.db).await?;
        for o in rows.iter_mut().filter_map(Value::as_object_mut) {
            for (_, v) in o.iter_mut().filter(|(k, _)| k.ends_with("At")) {
                if let Some(t) = v.as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()) {
                    *v = t.to_utc().to_rfc3339_opts(SecondsFormat::Millis, true).into();
                }
            }
        }
        Ok(rows)
    }

    pub async fn row(&self, sql: &str, binds: &[&str], what: &str) -> Result<Value> {
        self.rows(sql, binds).await?.pop().ok_or_else(|| Error::not_found(what))
    }

    /// What GET answers for a path, as one of the first routes.
    pub async fn read(&self, path: &str) -> Result<Value> {
        let res = self.older(path).await?;
        let (parts, body) = res.into_parts();
        let bytes = to_bytes(body, usize::MAX).await.map_err(|e| anyhow::anyhow!(e))?;
        let value: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if parts.status.is_success() { Ok(value) } else { Err(Error::Status(parts.status, value["error"].as_str().unwrap_or("It cannot be read.").into())) }
    }

    async fn older(&self, uri: &str) -> Result<Response> {
        let routes = OLDER.get_or_init(|| super::older().with_state(self.app.clone()));
        let mut ask = Request::builder().method(Method::GET).uri(uri).body(Body::empty()).map_err(|_| bad("Invalid path."))?;
        ask.extensions_mut().insert(Arc::new(self.auth.clone()));
        Ok(routes.clone().oneshot(ask).await.into_response())
    }

    /// Writes only for those who may also deploy.
    pub fn need_deploy(&self) -> Result<()> {
        if self.body["redeploy"] == true { self.need(Permission::ServicesDeploy) } else { Ok(()) }
    }

    /// Where Serve is reached from outside.
    pub async fn base(&self) -> Result<String> {
        let base = settings::public_base_url(&self.app.db).await?;
        let host = self.headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("localhost");
        Ok(if base.is_empty() { format!("http://{host}") } else { base.trim_end_matches('/').to_owned() })
    }

    /* What a path names */

    async fn in_project(&self, sql: &'static str, id: &str, what: &str) -> Result<()> {
        let project: Option<String> = sqlx::query_scalar(sql).bind(id).bind(&self.auth.organization_id).fetch_optional(&self.app.db).await?;
        if project.is_some_and(|p| self.auth.can_access_project(&p)) { Ok(()) } else { Err(Error::not_found(what)) }
    }

    pub async fn service_of(&self, id: &str) -> Result<Service> {
        Service::find(&self.app.db, &self.me, id).await
    }

    pub async fn service(&self) -> Result<Service> {
        self.service_of(self.param("serviceId")).await
    }

    pub async fn database(&self) -> Result<Service> {
        self.service().await?.into_database()
    }

    pub async fn project(&self) -> Result<()> {
        self.in_project("select id from project where id = $1 and organization_id = $2", self.param("projectId"), "Project").await
    }

    pub async fn environment_of(&self, id: &str) -> Result<()> {
        self.in_project("select p.id from environment e join project p on p.id = e.project_id where e.id = $1 and p.organization_id = $2", id, "Environment").await
    }

    pub async fn deployment(&self) -> Result<()> {
        let sql = "select p.id from deployment d join service s on s.id = d.service_id join project p on p.id = s.project_id where d.id = $1 and p.organization_id = $2";
        self.in_project(sql, self.param("deploymentId"), "Deployment").await
    }

    async fn domain(&self) -> Result<()> {
        let sql = "select p.id from domain d join service s on s.id = d.service_id join project p on p.id = s.project_id where d.id = $1 and p.organization_id = $2";
        self.in_project(sql, self.param("domainId"), "Domain").await
    }

    pub async fn task(&self) -> Result<()> {
        let sql = "select p.id from scheduled_task t join service s on s.id = t.service_id join project p on p.id = s.project_id where t.id = $1 and p.organization_id = $2";
        self.in_project(sql, self.param("taskId"), "Task").await
    }

    /// A server that the organization may use.
    pub async fn server(&self) -> Result<()> {
        let sql = "select exists (select 1 from server where id = $1 and (owner_organization_id = $2 or organization_ids is null or $2 = any(organization_ids)))";
        let exists: bool = sqlx::query_scalar(sql).bind(self.param("serverId")).bind(&self.auth.organization_id).fetch_one(&self.app.db).await?;
        if exists { Ok(()) } else { Err(Error::not_found("Server")) }
    }

    /// Something that the organization has.
    pub async fn own(&self, sql: &'static str, param: &str, what: &str) -> Result<()> {
        let found: bool = sqlx::query_scalar(sql).bind(self.param(param)).bind(&self.auth.organization_id).fetch_one(&self.app.db).await?;
        if found { Ok(()) } else { Err(Error::not_found(what)) }
    }
}

/* Running one */

/// What a route names first.
#[derive(Clone, Copy)]
pub enum Find {
    Nothing,
    Service,
    Database,
    Project,
    Environment,
    Deployment,
    Domain,
    Task,
    Cloudflare,
    Git,
}

/// What the answer of an action becomes.
#[derive(Clone, Copy)]
pub enum Wrap {
    /// As it is; { ok: true } for none.
    Plain,
    Ok,
    /// With ok: true in front.
    Merged,
    Deleted,
    Under(&'static str),
}

/// A route that finds what its path names and runs one action. `args`: "$x" a part of the path, "#x" the same as a
/// number, "*" the body, ".x" a field of it, "?x" a query parameter, "?x!" one that means yes, "=…" JSON.
pub struct Simple {
    pub key: &'static str,
    pub find: Find,
    pub action: &'static str,
    pub args: &'static str,
    pub wrap: Wrap,
}

async fn simple(c: &Req, s: &Simple) -> Done {
    match s.find {
        Find::Nothing => {}
        Find::Service => drop(c.service().await?),
        Find::Database => drop(c.database().await?),
        Find::Project => c.project().await?,
        Find::Environment => c.environment_of(c.param("environmentId")).await?,
        Find::Deployment => c.deployment().await?,
        Find::Domain => c.domain().await?,
        Find::Task => c.task().await?,
        Find::Cloudflare => c.own("select exists (select 1 from cloudflare_account where id = $1 and organization_id = $2)", "accountId", "Cloudflare account").await?,
        Find::Git => c.own("select exists (select 1 from git_credential where id = $1 and organization_id = $2)", "credentialId", "Git connection").await?,
    }
    let args = s.args.split_whitespace().map(|a| match a.split_at(1) {
        ("$", name) => json!(c.param(name)),
        ("#", name) => c.param(name).parse::<i64>().map_or(Value::Null, Value::from),
        ("*", _) => c.body.clone(),
        (".", name) => c.body[name].clone(),
        ("?", "*") => c.query.clone(),
        ("?", name) => name.strip_suffix('!').map_or_else(|| c.query[name].clone(), |n| json!(c.asks(n))),
        (_, json) => serde_json::from_str(json).expect("the table has JSON"),
    });
    let data = c.act(s.action, args.collect()).await?;
    Ok(wrapped(data, s.wrap).into())
}

pub fn wrapped(data: Value, wrap: Wrap) -> Value {
    match wrap {
        Wrap::Plain if data.is_null() => json!({ "ok": true }),
        Wrap::Plain => data,
        Wrap::Ok => json!({ "ok": true }),
        Wrap::Deleted => json!({ "deleted": true }),
        Wrap::Under(key) => json!({ key: data }),
        Wrap::Merged => {
            let mut out = Map::from_iter([("ok".to_owned(), json!(true))]);
            out.extend(data.as_object().cloned().unwrap_or_default());
            Value::Object(out)
        }
    }
}

/// A permission as people read it.
fn label(need: &str) -> String {
    match need {
        "admin" => "admin (organization admin)".into(),
        "instance" => "admin, with an owner who is an admin of the Root organization".into(),
        id => format!("{id} ({})", Permission::read(id).map_or(id, |p| p.info().0)),
    }
}

async fn has(app: &App, auth: &Auth, need: &str) -> Result<bool> {
    Ok(match need {
        "admin" => auth.admin,
        "instance" => auth.admin && is_instance_admin(&app.db, &auth.user_id).await?,
        id => Permission::read(id).is_some_and(|p| auth.can(p)),
    })
}

/// The member that a token acts as: its owner, with the rights of the token.
async fn member(app: &App, auth: &Auth, session_id: String) -> Result<Member> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        user: session::User,
        org_name: String,
        logo: Option<String>,
        slug: String,
        role: String,
        role_id: Option<String>,
    }
    let row: Option<Row> = sqlx::query_as(
        "select u.id as user_id, u.name, u.email, u.image, o.name as org_name, o.logo, o.slug, m.role, m.role_id from member m join \"user\" u on u.id = m.user_id
         join organization o on o.id = m.organization_id where m.organization_id = $1 and m.user_id = $2",
    )
    .bind(&auth.organization_id)
    .bind(&auth.user_id)
    .fetch_optional(&app.db)
    .await?;
    let row = row.ok_or_else(|| status(403, "The owner of this token is no longer a member of the organization."))?;
    let role_id = crate::access::permissions::effective_role_id(&row.role, row.role_id.as_deref()).to_owned();
    Ok(Member {
        session_id,
        user: row.user,
        org: session::Organization { id: auth.organization_id.clone(), name: row.org_name, logo: row.logo, slug: row.slug },
        role_name: role_id.clone(),
        role_id,
        role: row.role,
        permissions: auth.permissions.clone(),
        project_ids: auth.project_ids.clone(),
        is_admin: auth.admin,
        is_instance_admin: auth.admin && is_instance_admin(&app.db, &auth.user_id).await?,
        is_root: settings::root_organization(&app.db).await?.as_ref() == Some(&auth.organization_id),
    })
}

/// Who asks.
pub enum As {
    /// Whoever the bearer token says.
    Bearer,
    /// A token that Serve signed a link for.
    Token(String),
    /// A member, for the AI agent: never from a request. The switch and the limit of the API are for programs outside.
    /// `proven`: they typed their password for this call.
    Member { auth: Box<Auth>, proven: bool },
}

static OLDER: OnceLock<Router> = OnceLock::new();

/// Answers a request for `path`, like /projects.
pub async fn handle(app: &Shared, path: &str, req: Request, who: As) -> Response {
    answer(app, path, req, who).await.unwrap_or_else(IntoResponse::into_response)
}

async fn answer(app: &Shared, path: &str, req: Request, who: As) -> Result<Response> {
    let path = format!("/{}", path.trim_matches('/'));
    let method = req.method().as_str().to_owned();
    if method == "GET" && matches!(path.as_str(), "/" | "/openapi.json") {
        let base = settings::public_base_url(&app.db).await?;
        if path == "/openapi.json" {
            return Ok(([(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")], Json(document(&base))).into_response());
        }
        return Ok(Json(json!({
            "name": "Serve API", "version": instance::version(), "openapi": format!("{base}/api/v1/openapi.json"),
            "auth": "Authorization: Bearer srv_... (Keys & tokens in the dashboard)",
        }))
        .into_response());
    }
    let found = TABLE.paths.at(&path).map_err(|_| status(404, format!("No API route {method} {path}. See /api/v1/openapi.json.")))?;
    let Some(route) = found.value.get(&method) else {
        let allow = found.value.keys().cloned().collect::<Vec<_>>().join(", ");
        let mut res = (StatusCode::METHOD_NOT_ALLOWED, Json(json!({ "error": format!("Use {allow} for {path}.") }))).into_response();
        res.headers_mut().insert(header::ALLOW, HeaderValue::from_str(&allow).unwrap_or(HeaderValue::from_static("GET")));
        return Ok(res);
    };
    let mut params = HashMap::new();
    for (name, value) in found.params.iter() {
        let value = percent_encoding::percent_decode_str(value).decode_utf8().map_err(|_| bad(format!("Invalid path {path}.")))?;
        params.insert(name.to_owned(), value.into_owned());
    }

    let (auth, session_id, rate) = match who {
        As::Member { auth, proven } => (*auth, if proven { session::AGENT_PROVEN } else { session::AGENT }.to_owned(), None),
        other => {
            let api = settings::api(&app.db).await?;
            if !api.enabled {
                return Err(status(503, "The API is turned off. An admin of this Serve instance can turn it on in Settings → Security."));
            }
            let id = if let As::Token(id) = &other { Some(id.as_str()) } else { None };
            let auth = token_auth(app, req.headers(), id).await?;
            // Keys typed in an open terminal come one by one, and are not counted.
            let typed = method == "POST" && path.contains("/terminal/");
            let rate = (!typed).then(|| app.limits.take(&auth.token_id, api.rate_limit));
            if let Some(rate) = rate.as_ref().filter(|r| !r.allowed) {
                let mut res = Error::RateLimited(api.rate_limit).into_response();
                res.headers_mut().extend(rate.headers.clone());
                return Ok(res);
            }
            let session = format!("{}{}", session::API, auth.token_id);
            (auth, session, rate)
        }
    };
    let mut res = run(app, route, params, req, auth, session_id, &path).await.unwrap_or_else(IntoResponse::into_response);
    if let Some(rate) = rate {
        res.headers_mut().extend(rate.headers);
    }
    Ok(res)
}

async fn run(app: &Shared, route: &Route, params: HashMap<String, String>, req: Request, auth: Auth, session_id: String, path: &str) -> Result<Response> {
    let mut missing = Vec::new();
    for need in &route.needs {
        if !has(app, &auth, need).await? {
            missing.push(need.as_str());
        }
    }
    if !missing.is_empty() {
        let names = missing.iter().map(|n| label(n)).collect::<Vec<_>>().join(", ");
        let message = format!("This token cannot do this. It needs: {names}. A token never has more than its owner's role allows.");
        return Ok((StatusCode::FORBIDDEN, Json(json!({ "error": message, "missing": missing }))).into_response());
    }
    let (parts, file) = req.into_parts();
    let query = query_of(route, &parts.uri)?;
    let (mut body, mut rest) = (Value::Null, None);
    if let Some(rules) = &route.body {
        let bytes = to_bytes(file, MAX_BODY).await.map_err(|_| status(413, "The request body is too large (10 MB at most)."))?;
        let given = if bytes.iter().all(u8::is_ascii_whitespace) { json!({}) } else { serde_json::from_slice(&bytes).map_err(|_| bad("The request body is not valid JSON."))? };
        body = checked(rules, given, "body")?;
    } else if route.takes_file {
        rest = Some(file);
    }
    let me = member(app, &auth, session_id).await?;
    let done = session::ACTING.scope(me.clone(), async {
        let c = Req { app: app.clone(), auth, me, params, body, query, headers: parts.headers.clone(), file: Mutex::new(rest) };
        if let Some(s) = table::SIMPLE.iter().find(|s| s.key == route.key) {
            return simple(&c, s).await;
        }
        if let Some(done) = custom::run(&route.key, &c).await {
            return done;
        }
        // The first that were moved are routes of their own.
        let uri = parts.uri.query().map_or_else(|| path.to_owned(), |q| format!("{path}?{q}"));
        Ok(c.older(&uri).await?.into())
    });
    // Boxed: some of them are large.
    Ok(match Box::pin(done).await? {
        Out::Json(Value::Null) => (route.status, Json(json!({ "ok": true }))).into_response(),
        Out::Json(data) => (route.status, Json(data)).into_response(),
        Out::Raw(res) => *res,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_route_has_an_answer() {
        let spec: Value = serde_json::from_str(SPEC).unwrap();
        let mut all = Vec::new();
        for (path, methods) in spec["paths"].as_object().unwrap() {
            all.extend(methods.as_object().unwrap().keys().map(|m| format!("{} {path}", m.to_uppercase())));
        }
        let have = |key: &str| table::SIMPLE.iter().any(|s| s.key == key) || custom::KEYS.contains(&key) || super::super::OLDER.contains(&key);
        let missing: Vec<&String> = all.iter().filter(|k| !have(k)).collect();
        assert!(missing.is_empty(), "{} routes do nothing: {missing:#?}", missing.len());
        let keys = table::SIMPLE.iter().map(|s| s.key).chain(custom::KEYS.iter().copied());
        let strange: Vec<&str> = keys.filter(|k| !all.iter().any(|a| a == k)).collect();
        assert!(strange.is_empty(), "not in the table: {strange:?}");
        for s in table::SIMPLE {
            assert!(actions::NAMES.contains(&s.action), "{}: no action {}", s.key, s.action);
        }
    }

    #[test]
    fn input() {
        let r = TABLE.paths.at("/services/a/variables").unwrap().value.get("PUT").unwrap();
        let rules = r.body.as_ref().unwrap();
        let filled = checked(rules, json!({ "variables": [{ "key": "A", "value": "b", "literal": true }] }), "body").unwrap();
        assert_eq!(filled, json!({ "variables": [{ "key": "A", "value": "b", "literal": true, "buildTime": true, "runtime": true, "multiline": false }], "redeploy": false }));
        let why = checked(rules, json!({ "variables": [{ "key": 1, "value": "b" }] }), "body").unwrap_err().to_string();
        assert!(why.starts_with("body.variables[0].key: "), "{why}");
        let logs = TABLE.paths.at("/services/a/logs").unwrap().value.get("GET").unwrap();
        let q = |t: &str| query_of(logs, &format!("/x?{t}").parse().unwrap());
        assert_eq!(q("container=web").unwrap(), json!({ "container": "web", "tail": 200 }));
        assert!(q("tail=50").unwrap()["tail"] == 50 && q("tail=5").is_err() && q("tail=x").is_err());
        assert_eq!([status_for("Service not found."), status_for("Only admins can"), status_for("x already exists"), status_for("no")].map(|s| s.as_u16()), [404, 403, 409, 400]);
    }
}
