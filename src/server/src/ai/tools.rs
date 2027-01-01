//! What a tool call of the AI does. The same function decides, writes the card and runs it, from the arguments that
//! were stored: what the person allowed is what runs.

use std::{
    collections::{BTreeSet, HashMap},
    time::{Duration, Instant},
};

use axum::http::HeaderMap;
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use std::sync::LazyLock;
use tokio_util::sync::CancellationToken;
use url::form_urlencoded;

use super::{
    policy::{Policy, is_dangerous, needs_password, policy_of},
    prompt,
    providers::BROKEN,
};
use crate::{
    Shared,
    access::{
        auth::{Auth, role_permissions},
        permissions::{self, Permission},
        session,
    },
    api::{
        mcp::{self, Call},
        router::{As, Operation, operation},
    },
    common::net,
};

/* Who it works for */

/// The rights that the agent works with: the member's own, read again before each step, so a role change or a removal
/// counts at once. Never "see secret values", whatever the role: what the agent reads goes to the AI company. None: no
/// longer a member, or the role may not use the agent.
pub async fn rights(db: &PgPool, organization_id: &str, user_id: &str) -> anyhow::Result<Option<Auth>> {
    let row: Option<(String, Option<String>, Option<Vec<String>>)> =
        sqlx::query_as("select role, role_id, project_ids from member where organization_id = $1 and user_id = $2").bind(organization_id).bind(user_id).fetch_optional(db).await?;
    let Some((role, role_id, project_ids)) = row else { return Ok(None) };
    let role_id = permissions::effective_role_id(&role, role_id.as_deref());
    let mut all = role_permissions(db, organization_id, role_id).await?;
    if !all.remove(&Permission::AgentUse) {
        return Ok(None);
    }
    all.remove(&Permission::VariablesViewSecrets);
    let admin = matches!(role_id, "owner" | "admin");
    Ok(Some(Auth {
        token_id: session::AGENT.into(),
        user_id: user_id.into(),
        organization_id: organization_id.into(),
        permissions: all,
        admin,
        project_ids: project_ids.filter(|ids| !admin && !ids.is_empty()),
    }))
}

/* What it does */

pub enum Resolved {
    /// Answered without the API, or refused: the AI gets this text.
    Text {
        ok: bool,
        title: String,
        text: String,
    },
    Do {
        asks: bool,
        call: Call,
        operation: &'static Operation,
    },
}

fn refuse(title: &str, text: impl Into<String>) -> Resolved {
    Resolved::Text { ok: false, title: title.into(), text: text.into() }
}

fn start(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

pub fn resolve(name: &str, input: &Value, auth: &Auth) -> Resolved {
    if !prompt().tools.iter().any(|t| t.name == name) {
        return refuse(&format!("Unknown tool {}", start(name, 60)), format!("There is no tool {name}."));
    }
    let title = mcp::title(name);
    if let Some(broken) = input.get(BROKEN) {
        return refuse(title, json!({ "INVALID_JSON": broken }).to_string());
    }
    if let Some(why) = mcp::problem(name, input) {
        return refuse(title, why);
    }
    if name == "search_api" {
        let words = input["query"].as_str().unwrap_or_default();
        // Only operations that it could ever run, for this role.
        let may = |n: &String| match n.as_str() {
            "admin" | "instance" => auth.admin,
            n => Permission::read(n).is_some_and(|p| auth.can(p)),
        };
        let title = if words.is_empty() { "Looked up what is possible".into() } else { format!("Looked up how to: {}", start(words, 80)) };
        let text = mcp::cut(&mcp::search(words, |o| policy_of(o) != Policy::Deny && o.needs.iter().all(may)), 0, false);
        return Resolved::Text { ok: true, title, text };
    }
    let Some(call) = mcp::call_of(name, input).map(tidy) else { return refuse(title, format!("There is no tool {name}.")) };
    let Some(operation) = operation(&call.method, &call.path) else {
        let what = format!("{} {}", call.method, call.path);
        return refuse(&start(&what, 200), format!("There is no operation {what}. Find it with search_api."));
    };
    match policy_of(operation) {
        Policy::Deny => refuse(&operation.summary, "The agent may never do this. The person can do it in the dashboard."),
        p => Resolved::Do { asks: p == Policy::Ask, call, operation },
    }
}

/// Small mistakes that AIs make: a query inside the path, a JSON body written as text.
fn tidy(mut call: Call) -> Call {
    if let Some((path, query)) = call.path.clone().split_once('?') {
        let mut all: Map<String, Value> = form_urlencoded::parse(query.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned().into())).collect();
        all.extend(std::mem::take(&mut call.query));
        call.query = all;
        call.path = mcp::api_path(path);
    }
    if let Some(body) = call.body.as_str().and_then(|b| serde_json::from_str(b).ok()) {
        call.body = body;
    }
    call
}

/* The card */

/// Every value of a body with its path, nothing left out: the person decides on this list.
fn leaves(value: &Value, key: &str, out: &mut Vec<(String, String)>) {
    let below = |k: &str| if key.is_empty() { k.to_owned() } else { format!("{key}.{k}") };
    match value {
        Value::Object(o) if !o.is_empty() => o.iter().for_each(|(k, v)| leaves(v, &below(k), out)),
        Value::Array(a) if !a.is_empty() => a.iter().enumerate().for_each(|(i, v)| leaves(v, &below(&i.to_string()), out)),
        Value::Array(_) => out.push((key.into(), "(empty list)".into())),
        Value::Object(_) | Value::Null => out.push((key.into(), "(empty)".into())),
        Value::String(s) => out.push((key.into(), if s.is_empty() { "(empty)".into() } else { visible(s) })),
        other => out.push((key.into(), other.to_string())),
    }
}

fn leaves_of(value: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if !value.is_null() {
        leaves(value, "", &mut out);
    }
    out
}

/// Characters that hide or turn text around on screen are written out: a card must show what runs.
fn visible(text: &str) -> String {
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}--[\n\t]]").expect("the pattern is valid"));
    HIDDEN.replace_all(text, |c: &regex::Captures<'_>| c[0].chars().map(|c| format!("\\u{:04x}", u32::from(c))).collect::<String>()).into_owned()
}

/// "bot in Slash Commands": only things that this person may see.
async fn target(db: &PgPool, call: &Call, o: &Operation, auth: &Auth) -> sqlx::Result<Option<String>> {
    let id = |name: &str| {
        let at = o.path.split('/').position(|p| p == format!("{{{name}}}"))?;
        let part = call.path.split('/').nth(at)?;
        Some(percent_encoding::percent_decode_str(part).decode_utf8().map_or_else(|_| part.to_owned(), |p| p.into_owned()))
    };
    let of_service = "select s.name, p.id, p.name from service s join project p on p.id = s.project_id where p.organization_id = $2 and s.id =";
    let sqls = [
        ("serviceId", format!("{of_service} $1")),
        ("deploymentId", format!("{of_service} (select service_id from deployment where id = $1)")),
        ("backupId", format!("{of_service} (select service_id from backup where id = $1)")),
        ("taskId", format!("{of_service} (select service_id from scheduled_task where id = $1)")),
        ("environmentId", "select e.name, p.id, p.name from environment e join project p on p.id = e.project_id where p.organization_id = $2 and e.id = $1".into()),
        ("projectId", "select null::text, id, name from project where organization_id = $2 and id = $1".into()),
    ];
    let Some((id, sql)) = sqls.into_iter().find_map(|(name, sql)| Some((id(name)?, sql))) else { return Ok(None) };
    let row: Option<(Option<String>, String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id).bind(&auth.organization_id).fetch_optional(db).await?;
    Ok(row.filter(|(_, project, _)| auth.can_access_project(project)).map(|(name, _, project)| visible(&name.map_or_else(|| project.clone(), |n| format!("{n} in {project}")))))
}

/// The step's line, or the card of a change. Everything on it comes from the request that Serve will run.
pub async fn preview(app: &Shared, headers: &HeaderMap, r: &Resolved, auth: &Auth) -> anyhow::Result<Value> {
    let (asks, call, o) = match r {
        Resolved::Text { title, .. } => return Ok(json!({ "title": visible(title), "target": null, "request": null, "danger": false, "password": false, "lines": [] })),
        Resolved::Do { asks, call, operation } => (*asks, call, *operation),
    };
    let target = target(&app.db, call, o, auth).await?;
    let mut lines = Vec::new();
    if asks {
        let before = current(app, headers, call, auth).await;
        let query = if call.query.is_empty() { Value::Null } else { call.query.clone().into() };
        lines.extend(leaves_of(&query).into_iter().map(|(k, v)| json!({ "key": k, "after": v })));
        lines.extend(leaves_of(&call.body).into_iter().map(|(k, v)| {
            let mut line = json!({ "key": visible(&k), "after": v });
            if let Some(was) = before.get(&k).filter(|was| **was != v) {
                line["before"] = was.as_str().into();
            }
            line
        }));
    }
    Ok(json!({
        "title": o.summary,
        "target": target,
        "request": visible(&format!("{} {}", call.method, call.path)),
        "danger": asks && is_dangerous(o, &call.body),
        "password": asks && needs_password(o),
        "lines": lines,
    }))
}

/// The values that a change replaces, when the same address can be read: {"service": {"name": …}} as name.
async fn current(app: &Shared, headers: &HeaderMap, call: &Call, auth: &Auth) -> HashMap<String, String> {
    let can_read = matches!(call.method.as_str(), "PATCH" | "PUT") && operation("GET", &call.path).is_some_and(|o| policy_of(o) == Policy::Read);
    if !can_read {
        return HashMap::new();
    }
    let get = Call { method: "GET".into(), path: call.path.clone(), ..Call::default() };
    let (ok, text) = mcp::run(app, headers, &get, As::Member { auth: Box::new(auth.clone()), proven: false }).await;
    let data: Value = serde_json::from_str(&text).unwrap_or_default();
    let inner = data.as_object().filter(|o| ok && o.len() == 1).and_then(|o| o.values().next());
    if ok { leaves_of(inner.unwrap_or(&data)).into_iter().collect() } else { HashMap::new() }
}

/* Running it */

/// One tool answer that is sent to the AI. A longer one loses its middle: the start and the end of a log say the most.
const MOST: usize = 40_000;
/// How long a repeated look at a deploy waits for its end. Then the AI looks again: its role is checked at each step.
const FOLLOW: Duration = Duration::from_secs(120);

fn shorten(text: &str) -> String {
    let count = text.chars().count();
    if count <= MOST {
        return text.to_owned();
    }
    let half = MOST / 2;
    let (head, tail): (String, String) = (text.chars().take(half).collect(), text.chars().skip(count - half).collect());
    format!("{head}\n… ({} characters left out here: ask for less, like a smaller tail) …\n{tail}", count - 2 * half)
}

/// A deploy that still runs, from the start of its answer. Text inside a log has its quotes escaped. One that waits for
/// approval needs a person.
fn is_deploying(o: &Operation, text: &str) -> bool {
    static STATUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:^|[^\\])"status":\s*"(\w+)""#).expect("the pattern is valid"));
    o.path.starts_with("/deployments/{deploymentId}") && STATUS.captures(text).is_some_and(|c| matches!(&c[1], "queued" | "building" | "deploying"))
}

/// How a call may run.
#[derive(Clone, Copy, Default)]
pub struct Leave {
    /// The person pressed Allow for exactly this call. Without it only look-ups run.
    pub allowed: bool,
    /// They typed their password for it.
    pub proven: bool,
    /// This run made the same look-up before, so one at a running deploy answers when it ends.
    pub again: bool,
}

/// Runs it: whether it worked, and what the AI reads.
pub async fn run(app: &Shared, headers: &HeaderMap, r: &Resolved, auth: &Auth, leave: Leave, stop: &CancellationToken) -> anyhow::Result<(bool, String)> {
    let (asks, call, o) = match r {
        Resolved::Text { ok, text, .. } => return Ok((*ok, shorten(text))),
        Resolved::Do { asks, call, operation } => (*asks, call, *operation),
    };
    if asks && !leave.allowed {
        return Ok((false, "This did not run: the person has not allowed it.".into()));
    }
    let who = || As::Member { auth: Box::new(auth.clone()), proven: leave.proven };
    let mut res = mcp::run(app, headers, call, who()).await;
    let end = Instant::now() + FOLLOW;
    while leave.again && res.0 && !asks && is_deploying(o, &res.1) && Instant::now() < end && !stop.is_cancelled() {
        tokio::time::sleep(Duration::from_secs(2)).await;
        res = mcp::run(app, headers, call, who()).await;
    }
    // After the call, so a password that it just made is known too.
    let text = Hider::of(app, &auth.organization_id).await?.hide(&res.1);
    let text = mcp::cut(&text, call.offset, call.method == "GET");
    let text = text.replace("This token", "This person's role").replacen(" A token never has more than its owner's role allows.", "", 1);
    Ok((res.0, shorten(&text)))
}

/* Secrets */

/// Values that are worth hiding: secret by their name, or long enough to be one. "true" and "production" stay readable.
fn is_worth_hiding(key: &str, value: &str) -> bool {
    const NAMES: [&str; 9] = ["SECRET", "TOKEN", "PASS", "KEY", "URL", "DSN", "AUTH", "PRIVATE", "CREDENTIAL"];
    let key = key.to_uppercase();
    value.len() >= 6 && (value.len() >= 20 || NAMES.iter().any(|n| key.contains(n)))
}

/// The same secret as it looks inside a URL or JSON.
fn spellings(v: &str) -> [String; 4] {
    let quoted = json!(v).to_string();
    [v.to_owned(), net::component(v), quoted[1..quoted.len() - 1].to_owned(), STANDARD.encode(v)]
}

/// Takes each secret value that Serve knows in the organization out of a text before it goes to the AI company: variables,
/// database passwords and hook secrets can be printed in a log or a command's output. Secrets that Serve does not know get
/// through; the setup page says so.
struct Hider(Vec<String>);

impl Hider {
    async fn of(app: &Shared, organization_id: &str) -> anyhow::Result<Self> {
        let services = "from service s join project p on p.id = s.project_id where p.organization_id = $1";
        let sql = format!(
            "select v.key, v.value from env_var v join service s on s.id = v.service_id join project p on p.id = s.project_id where p.organization_id = $1
             union all select v.key, v.value from shared_var v left join environment e on e.id = v.environment_id
               left join project p on p.id in (v.project_id, e.project_id) where v.organization_id = $1 or p.organization_id = $1
             union all select 'PASSWORD', s.database->>'password' {services}
             union all select 'TOKEN', s.database->>'token' {services}
             union all select r.key, r.value from (select s.replica_vars {services} and jsonb_typeof(s.replica_vars) = 'object') o,
               jsonb_each(o.replica_vars) c, jsonb_each_text(case when jsonb_typeof(c.value) = 'object' then c.value else '{{}}' end) r
             union all select 'KEY', api_key from ai_provider where organization_id = $1"
        );
        let stored: Vec<(String, Option<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(organization_id).fetch_all(&app.db).await?;
        let hooks: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select s.webhook_secret {services}"))).bind(organization_id).fetch_all(&app.db).await?;
        let known = stored.into_iter().filter_map(|(key, v)| app.cipher.decrypt(&v?).filter(|v| is_worth_hiding(&key, v)));
        Ok(Self::new(known.chain(hooks)))
    }

    fn new(values: impl Iterator<Item = String>) -> Self {
        let mut all: Vec<String> = values.flat_map(|v| spellings(&v)).filter(|v| v.len() >= 4).collect::<BTreeSet<_>>().into_iter().collect();
        // The longest first: a secret inside a longer one must not leave the rest of that behind.
        all.sort_by_key(|v| std::cmp::Reverse(v.len()));
        Self(all)
    }

    fn hide(&self, text: &str) -> String {
        self.0.iter().fold(text.to_owned(), |t, s| if t.contains(s.as_str()) { t.replace(s.as_str(), "********") } else { t })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(admin: bool) -> Auth {
        Auth {
            token_id: "agent".into(),
            user_id: "u".into(),
            organization_id: "o".into(),
            permissions: permissions::default_permissions(if admin { "owner" } else { "viewer" }).into_iter().collect(),
            admin,
            project_ids: None,
        }
    }

    #[test]
    fn what_a_call_does() {
        let of = |name: &str, input: Value| resolve(name, &input, &auth(true));
        let why = |r: Resolved| match r {
            Resolved::Text { ok, text, .. } => format!("{ok} {text}"),
            Resolved::Do { asks, call, operation } => {
                format!("{} {} {} {} {}", if asks { "asks" } else { "reads" }, operation.path, call.path, Value::Object(call.query), call.body)
            }
        };
        assert_eq!(why(of("get_service", json!({ "serviceId": "a" }))), "reads /services/{serviceId} /services/a {} null");
        assert_eq!(
            why(of("call_api", json!({ "method": "GET", "path": "/services/a/logs?tail=5&x=1", "query": { "x": 2 } }))),
            r#"reads /services/{serviceId}/logs /services/a/logs {"tail":"5","x":2} null"#
        );
        assert_eq!(
            why(of("call_api", json!({ "method": "PATCH", "path": "api/v1/services/a", "body": "{\"name\":\"b\"}" }))),
            r#"asks /services/{serviceId} /services/a {} {"name":"b"}"#
        );
        assert!(why(of("call_api", json!({ "method": "GET", "path": "/services/a/env" }))).starts_with("false The agent may never do this"));
        assert!(why(of("call_api", json!({ "method": "POST", "path": "/tokens", "body": {} }))).starts_with("false The agent may never do this"));
        assert!(why(of("call_api", json!({ "method": "GET", "path": "/nope" }))).contains("There is no operation GET /nope"));
        assert!(why(of("get_service", json!({}))).starts_with("false Invalid arguments: "));
        assert!(why(of("get_service", json!({ BROKEN: "{" }))).contains("INVALID_JSON"));
        assert!(why(of("file_link", json!({ "method": "GET", "path": "/x" }))).contains("There is no tool file_link"));
        // It hears only of what its role may do.
        let found = |admin| why(resolve("search_api", &json!({ "query": "delete server" }), &auth(admin)));
        assert!(found(true).contains("\"DELETE\"") && !found(false).contains("\"DELETE\""));
        assert!(!why(of("search_api", json!({ "query": "download backup" }))).contains("/download"));
    }

    #[test]
    fn a_card_hides_nothing() {
        let all = leaves_of(&json!({ "a": { "b": [1, { "c": "" }], "d": [] }, "e": "x\u{202e}y\n", "f": false }));
        let all: Vec<String> = all.into_iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(all, ["a.b.0=1", "a.b.1.c=(empty)", "a.d=(empty list)", "e=x\\u202ey\n", "f=false"]);
        assert_eq!(leaves_of(&json!({})), vec![(String::new(), "(empty)".into())]);
    }

    #[test]
    fn secrets_stay_here() {
        let h = Hider::new(["p@ss\"word/1".to_owned(), "p@ss\"word/1-and-more".to_owned()].into_iter());
        let quoted = json!("p@ss\"word/1").to_string();
        for text in ["p@ss\"word/1", "p%40ss%22word%2F1", "p@ss\"word/1-and-more", &STANDARD.encode("p@ss\"word/1"), &quoted[1..quoted.len() - 1]] {
            assert_eq!(h.hide(&format!("a {text} b")), "a ******** b");
        }
        assert!(is_worth_hiding("DB_PASS", "secret") && !is_worth_hiding("NODE_ENV", "production") && !is_worth_hiding("API_KEY", "short"));
    }

    #[test]
    fn long_answers_and_deploys() {
        let long = format!("a{}z", "é".repeat(MOST));
        let short = shorten(&long);
        assert!(short.starts_with('a') && short.ends_with('z') && short.contains("(2 characters left out here"));
        let o = operation("GET", "/deployments/a/logs").unwrap();
        assert!(is_deploying(o, r#"{"status":"building","logs":""}"#) && !is_deploying(o, r#"{"status":"success"}"#) && !is_deploying(o, r#"{"logs":"\"status\":\"queued\""}"#));
    }
}
