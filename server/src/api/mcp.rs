//! The MCP server: AI tools such as Claude Code run Serve through its API. Each POST is a JSON-RPC message that is
//! answered with JSON: no sessions, no streams. A tool asks the API with the caller's own token, so rights, limits
//! and the activity log are those of any other client.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::form_urlencoded;

use crate::{
    App, Shared,
    access::{
        auth::token_auth,
        oauth::{base_for, challenge},
    },
    api::router::{self, As, Operation, operation, operations},
    common::{crypto::same, ids, net, schema::Schema, settings},
    instance,
};

const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// Made from the tools of the Node server.
const TOOLS: &str = include_str!("../../data/api/mcp-tools.json");
/// A longer answer is cut: logs can be long, and the AI reads each character.
const MOST_TEXT: usize = 100_000;
/// So much of an answer is held, to read on in it.
const MOST_READ: usize = 8 << 20;
/// A live stream is read for this long.
const STREAM: Duration = Duration::from_secs(3);

pub fn routes() -> Router<Shared> {
    let not = async || (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")], Json(json!({ "error": "Send JSON-RPC messages with POST." })));
    Router::new().route("/api/mcp", get(not).delete(not).post(message)).route("/api/mcp/link/{code}", any(link))
}

/* Tools */

struct Tool {
    shown: Value,
    input: Schema,
}

fn tools() -> &'static HashMap<String, Tool> {
    static ALL: LazyLock<HashMap<String, Tool>> = LazyLock::new(|| {
        let all: Vec<Value> = serde_json::from_str(TOOLS).expect("the file is JSON");
        all.into_iter().map(|t| (t["name"].as_str().unwrap_or_default().to_owned(), Tool { input: Schema::of(t["inputSchema"].clone()), shown: t })).collect()
    });
    &ALL
}

pub fn title(name: &str) -> &'static str {
    tools().get(name).and_then(|t| t.shown["title"].as_str()).unwrap_or_default()
}

/// Why a tool does not take these arguments.
pub fn problem(name: &str, a: &Value) -> Option<String> {
    let why = tools().get(name)?.input.problems(a).into_iter().next()?;
    let has_place = why.split_once(": ").is_some_and(|(at, _)| !at.contains(' '));
    Some(format!("Invalid arguments: {}{why}", if has_place { "" } else { "input: " }))
}

/// A request to the API that a tool makes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub query: Map<String, Value>,
    pub body: Value,
    /// Where to read on in a long answer.
    pub offset: usize,
}

/// A path as an AI may write it: with /api/v1 in front, or without the first slash.
pub fn api_path(path: &str) -> String {
    let p = path.trim_start_matches('/');
    let p = p.strip_prefix("api/v1").filter(|r| r.is_empty() || r.starts_with('/')).unwrap_or(p);
    format!("/{}", p.trim_matches('/'))
}

fn only(a: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter().filter_map(|k| Some(((*k).to_owned(), a.get(k).filter(|v| !v.is_null())?.clone()))).collect()
}

/// What a tool with these arguments asks the API. None: the tool needs more than that.
pub fn call_of(name: &str, a: &Value) -> Option<Call> {
    let at = |k: &str| net::component(a[k].as_str().unwrap_or_default());
    let get = |path: String, query: Map<String, Value>| Call { method: "GET".into(), path, query, ..Call::default() };
    let post = |path: String, body: Value| Call { method: "POST".into(), path, body, ..Call::default() };
    Some(match name {
        "list_projects" => get("/projects".into(), Map::new()),
        "list_services" => get("/services".into(), only(a, &["projectId", "environmentId", "type"])),
        "get_service" => get(format!("/services/{}", at("serviceId")), Map::new()),
        "deploy_service" => post(format!("/services/{}/deploy", at("serviceId")), only(a, &["noCache"]).into()),
        "list_deployments" => get(format!("/services/{}/deployments", at("serviceId")), Map::new()),
        "deployment_logs" => get(format!("/deployments/{}/logs", at("deploymentId")), only(a, &["offset"])),
        "service_logs" => get(format!("/services/{}/logs", at("serviceId")), only(a, &["tail", "since"])),
        "removed_container_logs" => get(format!("/services/{}/logs/removed", at("serviceId")), only(a, &["container", "tail"])),
        "image_scan" => get(format!("/services/{}/scan", at("serviceId")), Map::new()),
        "run_command" => {
            let mut body = only(a, &["command", "target", "timeoutSeconds"]);
            body.entry("timeoutSeconds").or_insert(json!(50));
            body.insert("json".into(), true.into());
            post(format!("/services/{}/exec", at("serviceId")), body.into())
        }
        "control_service" => post(format!("/services/{}/{}", at("serviceId"), at("action")), json!({})),
        "call_api" => {
            let method = a["method"].as_str().unwrap_or("GET").to_owned();
            let offset = if method == "GET" { a["offset"].as_u64().unwrap_or(0) as usize } else { 0 };
            Call { path: api_path(a["path"].as_str().unwrap_or_default()), query: a["query"].as_object().cloned().unwrap_or_default(), body: a["body"].clone(), offset, method }
        }
        _ => return None,
    })
}

/// Operations that fit some words, the best first. Without words: the groups. `offered` leaves some out.
pub fn search(words: &str, offered: impl Fn(&Operation) -> bool) -> String {
    let all: Vec<&Operation> = operations().iter().filter(|o| offered(o)).collect();
    let words = words.to_lowercase();
    let words: Vec<&str> = words.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        let mut groups: indexmap::IndexMap<&str, usize> = indexmap::IndexMap::new();
        all.iter().for_each(|o| *groups.entry(&o.group).or_default() += 1);
        let lines: Vec<String> = groups.iter().map(|(g, n)| format!("- {g} ({n})")).collect();
        return format!("Groups (search with one of these words, or any other):\n{}", lines.join("\n"));
    }
    let mut found: Vec<(bool, usize, &Operation)> = all
        .into_iter()
        .filter_map(|o| {
            let head = format!("{} {} {}", o.group, o.path, o.summary).to_lowercase();
            let whole = format!("{head} {}", o.description.to_lowercase());
            let score = words.iter().map(|w| if head.contains(w) { 3 } else { usize::from(whole.contains(w)) }).sum();
            (score > 0).then(|| (words.iter().all(|w| whole.contains(w)), score, o))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    if found.is_empty() {
        return "No operation matches. Search with other words, or without words to see the groups.".into();
    }
    let shown: Vec<Value> = found
        .into_iter()
        .take(12)
        .map(|(.., o)| {
            let mut v = json!({ "method": o.method, "path": o.path, "summary": o.summary });
            if o.is_file {
                v["use"] = "file_link".into();
            }
            if !o.description.is_empty() {
                v["description"] = o.description.as_str().into();
            }
            v["needs"] = json!(o.needs);
            for (k, rules) in [("query", &o.query), ("body", &o.body)] {
                if let Some(rules) = rules {
                    v[k] = rules.clone();
                }
            }
            v
        })
        .collect();
    // One space a step: an AI pays for each character.
    let mut out = Vec::new();
    let _ = shown.serialize(&mut serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b" ")));
    String::from_utf8(out).unwrap_or_default()
}

/// A part of a text, by characters. One that was cut says how to read on.
pub fn cut(text: &str, offset: usize, can_go_on: bool) -> String {
    let count = text.chars().count();
    let part: String = text.chars().skip(offset).take(MOST_TEXT).collect();
    let end = (offset + MOST_TEXT).min(count);
    if end >= count {
        return part;
    }
    let more = if can_go_on { format!(". Call again with offset {end} to read on") } else { String::new() };
    format!("{part}\n… (cut: {} more characters{more})", count - end)
}

/// What an answer says: all of it up to a limit, or what a stream says within some seconds.
async fn read(res: Response) -> String {
    let is_stream = res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("text/event-stream"));
    let (mut all, mut parts) = (Vec::new(), res.into_body().into_data_stream());
    let most = if is_stream { MOST_TEXT } else { MOST_READ };
    let take = async {
        while let Some(Ok(p)) = parts.next().await {
            all.extend_from_slice(&p);
            if all.len() >= most {
                return true;
            }
        }
        false
    };
    if is_stream {
        let _ = tokio::time::timeout(STREAM, take).await;
        return format!("{}\n(the stream was read for {} seconds: call again for newer output)", String::from_utf8_lossy(&all), STREAM.as_secs());
    }
    if take.await {
        all.truncate(most);
        return format!("{}\n… (the answer is longer than {} MB: not read further; for a file, use file_link)", String::from_utf8_lossy(&all), most >> 20);
    }
    String::from_utf8_lossy(&all).into_owned()
}

/// Asks the API: whether it worked, and all that it said.
pub async fn run(app: &Shared, headers: &HeaderMap, c: &Call, who: As) -> (bool, String) {
    if operation(&c.method, &c.path).is_some_and(|o| o.is_file) {
        let why = format!("{} {} sends or returns a file, which MCP cannot carry: get a link for it with file_link and run it with curl.", c.method, c.path);
        return (false, why);
    }
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(c.query.iter().map(|(k, v)| (k, text(v))).filter(|(_, v)| !v.is_empty() && v != "null")).finish();
    let uri: Uri = match format!("/api/v1{}?{query}", c.path).trim_end_matches('?').parse() {
        Ok(uri) => uri,
        Err(_) => return (false, format!("{} is not a valid path.", c.path)),
    };
    let has_body = c.method != "GET" && c.method != "DELETE";
    let body = if has_body { Body::from(if c.body.is_null() { "{}".to_owned() } else { c.body.to_string() }) } else { Body::empty() };
    let mut req = Request::builder().method(c.method.as_str()).uri(uri).body(body).expect("the parts are valid");
    *req.headers_mut() = headers.clone();
    for k in ["content-length", "content-type", "accept", "transfer-encoding", "mcp-protocol-version", "mcp-session-id"] {
        req.headers_mut().remove(k);
    }
    if has_body {
        req.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    let res = router::handle(app, &c.path, req, who).await;
    let status = res.status();
    let text = read(res).await;
    if status.is_success() { (true, text) } else { (false, format!("HTTP {}: {text}", status.as_u16())) }
}

/* Links for files */

/// An AI tool cannot send or get a file here, but it can run curl. A link has one request in it, signed for the caller's
/// token, and runs it once within ten minutes. The token is never in the link.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Link {
    t: String,
    m: String,
    p: String,
    q: String,
    /// Milliseconds.
    e: i64,
    n: String,
}

fn make_link(app: &App, token_id: &str, method: &str, path: &str, query: String) -> (String, DateTime<Utc>) {
    let ends = Utc::now() + Duration::from_secs(600);
    let l = Link { t: token_id.into(), m: method.into(), p: path.into(), q: query, e: ends.timestamp_millis(), n: ids::token(16) };
    let payload = URL_SAFE_NO_PAD.encode(json!(l).to_string());
    let mark = app.cipher.sign(&format!("mcp-link:{payload}"));
    (format!("{payload}.{mark}"), ends)
}

/// What a link runs, once. None: it is not ours, too old, or used.
fn take_link(app: &App, code: &str, method: &str) -> Option<Link> {
    // ponytail: one process has these; a second Serve would need them in the database.
    static USED: LazyLock<Mutex<HashMap<String, i64>>> = LazyLock::new(Mutex::default);
    let (payload, mark) = code.split_once('.')?;
    if !same(mark, &app.cipher.sign(&format!("mcp-link:{payload}"))) {
        return None;
    }
    let l: Link = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    let now = Utc::now().timestamp_millis();
    let mut used = USED.lock().expect("nothing panics while it is held");
    // Another method, like a HEAD first, does not use it up.
    if l.e <= now || l.m != method || used.contains_key(&l.n) {
        return None;
    }
    used.retain(|_, e| *e > now);
    used.insert(l.n.clone(), l.e);
    Some(l)
}

async fn link(State(app): State<Shared>, Path(code): Path<String>, mut req: Request) -> Response {
    let Some(l) = take_link(&app, &code, req.method().as_str()) else {
        return (StatusCode::GONE, Json(json!({ "error": "This link is invalid, used or expired. Ask for a new one with file_link." }))).into_response();
    };
    for k in [header::AUTHORIZATION, header::COOKIE] {
        req.headers_mut().remove(k);
    }
    let uri = format!("/api/v1{}{}{}", l.p, if l.q.is_empty() { "" } else { "?" }, l.q);
    let Ok(uri) = uri.parse() else { return StatusCode::BAD_REQUEST.into_response() };
    *req.uri_mut() = uri;
    router::handle(&app, &l.p, req, As::Token(l.t)).await
}

fn file_link(app: &App, token_id: &str, base: &str, a: &Value) -> String {
    let (method, path) = (a["method"].as_str().unwrap_or_default(), api_path(a["path"].as_str().unwrap_or_default()));
    let Some(o) = operation(method, &path) else { return format!("No API operation {method} {path}. Find it with search_api.") };
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(a["query"].as_object().into_iter().flatten().map(|(k, v)| (k, text(v)))).finish();
    let (code, ends) = make_link(app, token_id, method, &path, query);
    let url = format!("{base}/api/mcp/link/{code}");
    let curl = if method == "GET" {
        format!("curl -fL -o <file> '{url}'")
    } else {
        format!("curl -f -X {method} -H 'content-type: application/octet-stream' --data-binary @<file> '{url}'")
    };
    let mut about = json!({ "summary": o.summary });
    if !o.description.is_empty() {
        about["description"] = o.description.as_str().into();
    }
    about["needs"] = json!(o.needs);
    let mut out = json!({ "url": url, "method": method, "expiresAt": ends.to_rfc3339_opts(SecondsFormat::Millis, true), "runsOnce": true, "operation": about, "curl": curl });
    if path.ends_with("/deploy/upload") {
        out["deployFolder"] =
            format!("tar -czf - -C <folder> --exclude=.git --exclude=node_modules . | curl -f -X POST -H 'content-type: application/gzip' --data-binary @- '{url}'").into();
    }
    serde_json::to_string_pretty(&out).unwrap_or_default()
}

/* Messages */

const INSTRUCTIONS: &str = "Serve deploys apps, databases and Docker Compose stacks on the user's servers. Start with list_projects or list_services to find ids. deploy_service answers with a deploymentId: read deployment_logs until its status is success or failed. For anything else, search_api finds the operation and call_api runs it; operations that send or return files go through file_link and curl. The token's permissions limit every call.";

/// Who asks: their token, and the address that they reached Serve at.
struct Asker {
    token_id: String,
    base: String,
    headers: HeaderMap,
}

async fn answer(app: &Shared, m: &Value, by: &Asker) -> Option<Value> {
    let id = m["id"].clone();
    let fail = |code: i64, why: String| Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": why } }));
    let good = |result: Value| Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    let Some(method) = m["method"].as_str().filter(|_| m["jsonrpc"] == "2.0") else { return fail(-32600, "Not a JSON-RPC 2.0 request.".into()) };
    // Only told: nothing to answer.
    m.get("id")?;
    match method {
        "initialize" => {
            let asked = m["params"]["protocolVersion"].as_str().unwrap_or_default();
            good(json!({
                "protocolVersion": VERSIONS.iter().find(|v| **v == asked).unwrap_or(&VERSIONS[0]),
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "serve", "title": "Serve", "version": instance::version() },
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" => good(json!({})),
        "tools/list" => good(json!({ "tools": serde_json::from_str::<Value>(TOOLS).unwrap_or_default() })),
        "tools/call" => {
            let name = m["params"]["name"].as_str().unwrap_or_default();
            if !tools().contains_key(name) {
                return fail(-32602, format!("No tool {name}."));
            }
            let a = m["params"].get("arguments").cloned().unwrap_or_else(|| json!({}));
            let say = |ok: bool, text: String| {
                let mut v = json!({ "content": [{ "type": "text", "text": text }] });
                if !ok {
                    v["isError"] = true.into();
                }
                good(v)
            };
            if let Some(why) = problem(name, &a) {
                return say(false, why);
            }
            match name {
                "search_api" => say(true, cut(&search(a["query"].as_str().unwrap_or_default(), |_| true), 0, false)),
                "file_link" => say(true, file_link(app, &by.token_id, &by.base, &a)),
                _ => {
                    let c = call_of(name, &a)?;
                    let (ok, text) = run(app, &by.headers, &c, As::Bearer).await;
                    say(ok, cut(&text, c.offset, c.method == "GET"))
                }
            }
        }
        other => fail(-32601, format!("No method {other}.")),
    }
}

async fn message(State(app): State<Shared>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let say = |status: StatusCode, v: Value| (status, Json(v)).into_response();
    if !settings::api(&app.db).await.is_ok_and(|a| a.enabled) {
        return say(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "The API is turned off. An admin of this Serve instance can turn it on in Settings → Security." }));
    }
    let base = base_for(&app, &parts.headers).await.unwrap_or_default();
    let auth = match token_auth(&app, &parts.headers, None).await {
        Ok(auth) => auth,
        Err(e) => {
            // This tells apps how to connect with a button.
            let mut res = e.into_response();
            if let Ok(v) = HeaderValue::from_str(&challenge(&base)) {
                res.headers_mut().insert(header::WWW_AUTHENTICATE, v);
            }
            return res;
        }
    };
    let Ok(bytes) = to_bytes(body, 1 << 20).await else { return say(StatusCode::PAYLOAD_TOO_LARGE, json!({ "error": "The request body is too large." })) };
    let Ok(said) = serde_json::from_slice::<Value>(&bytes) else {
        return say(StatusCode::BAD_REQUEST, json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Not valid JSON." } }));
    };
    let by = Arc::new(Asker { token_id: auth.token_id, base, headers: parts.headers });
    let many = said.is_array();
    let list = if many { said.as_array().cloned().unwrap_or_default() } else { vec![said] };
    let mut answers: Vec<Value> = futures_util::future::join_all(list.iter().map(|m| answer(&app, m, &by))).await.into_iter().flatten().collect();
    match answers.len() {
        0 => StatusCode::ACCEPTED.into_response(),
        _ if many => say(StatusCode::OK, answers.into()),
        _ => say(StatusCode::OK, answers.remove(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_calls() {
        for p in ["/services/a", "services/a/", "/api/v1/services/a", "api/v1/services/a"] {
            assert_eq!(api_path(p), "/services/a");
        }
        assert_eq!((api_path("/api/v1"), api_path("/api/v1x")), ("/".into(), "/api/v1x".into()));
        let c = call_of("run_command", &json!({ "serviceId": "a/b", "command": "ls" })).unwrap();
        assert_eq!((c.path.as_str(), c.body), ("/services/a%2Fb/exec", json!({ "command": "ls", "timeoutSeconds": 50, "json": true })));
        assert_eq!(call_of("deployment_logs", &json!({ "deploymentId": "d", "offset": 5 })).unwrap().query["offset"], 5);
        // Each tool is known, and leads to an operation.
        for (name, t) in tools() {
            let a: Map<String, Value> =
                t.shown["inputSchema"]["properties"].as_object().unwrap().keys().map(|k| (k.clone(), if k == "action" { json!("start") } else { json!("x") })).collect();
            match call_of(name, &a.into()) {
                Some(c) => assert!(name == "call_api" || operation(&c.method, &c.path).is_some(), "{name} {c:?}"),
                None => assert!(matches!(name.as_str(), "search_api" | "file_link"), "{name}"),
            }
        }
    }

    #[test]
    fn searching() {
        assert!(search("", |_| true).contains("- Backups ("));
        let found: Vec<Value> = serde_json::from_str(&search("download backup", |_| true)).unwrap();
        assert_eq!((found[0]["path"].as_str(), found[0]["use"].as_str()), (Some("/backups/{backupId}/download"), Some("file_link")));
        assert!(!found[0]["description"].as_str().unwrap().contains("Needs:"));
        assert!(search("zzzz", |_| true).starts_with("No operation"));
        assert!(
            operation("GET", "/services/a/logs/").is_some_and(|o| !o.is_file)
                && operation("PUT", "/servers/a/files/content").is_some_and(|o| o.is_file)
                && operation("GET", "/nope").is_none()
        );
    }

    #[test]
    fn cutting() {
        assert_eq!(cut("abc", 1, true), "bc");
        let long = "é".repeat(MOST_TEXT + 7);
        assert!(cut(&long, 0, true).ends_with(&format!("\n… (cut: 7 more characters. Call again with offset {MOST_TEXT} to read on)")));
        assert_eq!(cut(&long, MOST_TEXT, true).chars().count(), 7);
    }

    #[tokio::test]
    async fn links_run_once() {
        let app = App::for_tests("postgres://x:x@127.0.0.1:1/x");
        let (code, _) = make_link(&app, "t", "POST", "/a", "b=1".into());
        assert!(take_link(&app, &code, "GET").is_none() && take_link(&app, &format!("{code}x"), "POST").is_none());
        assert_eq!(take_link(&app, &code, "POST").unwrap().q, "b=1");
        assert!(take_link(&app, &code, "POST").is_none());
    }
}
