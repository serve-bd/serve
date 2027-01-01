//! Requests to the Serve API (/api/v1) and the sign-in of the CLI (/api/cli). Answers stay JSON: --json shows all that the
//! server sent, and not only what this version knows.

use std::{fmt, io::Read, time::Duration};

use anyhow::{Context, bail};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{
    Method,
    blocking::{Body, Response},
    header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, RETRY_AFTER},
    redirect::Policy,
};
use serde_json::{Value, json};

use crate::errors::Result;

/// Short ways to read an answer. What is missing is empty.
pub trait Json {
    fn s(&self, key: &str) -> &str;
    fn int(&self, key: &str) -> i64;
    fn yes(&self, key: &str) -> bool;
    fn list(&self, key: &str) -> &[Value];
    /// The text, unless it is empty.
    fn text(&self, key: &str) -> Option<&str> {
        Some(self.s(key)).filter(|t| !t.is_empty())
    }
    fn texts(&self, key: &str) -> Vec<String> {
        self.list(key).iter().filter_map(Value::as_str).map(str::to_owned).collect()
    }
}

impl Json for Value {
    fn s(&self, key: &str) -> &str {
        self[key].as_str().unwrap_or_default()
    }
    fn int(&self, key: &str) -> i64 {
        self[key].as_i64().or_else(|| self[key].as_f64().map(|n| n as i64)).unwrap_or(0)
    }
    fn yes(&self, key: &str) -> bool {
        self[key].as_bool().unwrap_or(false)
    }
    fn list(&self, key: &str) -> &[Value] {
        self[key].as_array().map_or(&[], Vec::as_slice)
    }
}

/// An answer that is not a success.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    pub body: Value,
    /// How long a 429 or 503 asks to wait.
    wait: Duration,
    url: String,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let said = &self.message;
        match self.status {
            401 if said.is_empty() || said.eq_ignore_ascii_case("Unauthorized") || said.contains("missing API token") => {
                f.write_str("You are not logged in, or your login has expired or was revoked. Run `serve login` to log in again.")
            }
            401 => write!(f, "{said}. Run `serve login` to log in again."),
            429 => write!(f, "Too many requests. Wait a minute and try again. ({said})"),
            503 if said.contains("API is turned off") => write!(f, "The API is turned off in Settings → Security on {}. An admin can turn it on there", self.url),
            _ if !said.is_empty() => f.write_str(said),
            other => {
                let name = reqwest::StatusCode::from_u16(other).ok().and_then(|s| s.canonical_reason()).unwrap_or_default();
                write!(f, "The server answered {other} {name}.")
            }
        }
    }
}
impl std::error::Error for ApiError {}

/// A request without an answer.
#[derive(Debug)]
pub struct NetworkError(String);

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NetworkError {}

/// Whether the server answered with this status.
pub fn is_status(e: &anyhow::Error, status: u16) -> bool {
    e.downcast_ref::<ApiError>().is_some_and(|a| a.status == status)
}

/// Worth another try: no answer, trouble of the server, or too many requests.
pub fn is_passing(e: &anyhow::Error) -> bool {
    match e.downcast_ref::<ApiError>() {
        // An API that is turned off does not come back by waiting.
        Some(a) => matches!(a.status, 429 | 500 | 502 | 504) || (a.status == 503 && !a.message.contains("API is turned off")),
        None => e.is::<NetworkError>(),
    }
}

/// One part of a path.
pub fn p(part: &str) -> String {
    const SAFE: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    utf8_percent_encode(part, SAFE).to_string()
}

pub struct Client {
    /// The dashboard's address, without /api/v1.
    pub base: String,
    token: String,
    http: reqwest::blocking::Client,
    /// What is said when it does not answer, for the Serve of this machine.
    pub down: Option<String>,
}

/// A request that `call` does not fit.
#[derive(Default)]
pub struct Ask<'a> {
    pub query: &'a [(&'a str, String)],
    pub json: Option<&'a Value>,
    pub body: Option<(Body, &'a str, Option<u64>)>,
    pub header: Option<(&'static str, String)>,
    /// A 429 goes to the caller, who waits in another way.
    pub no_retry: bool,
}

pub fn user_agent() -> String {
    format!("serve-cli/{} ({}/{})", crate::VERSION, crate::os(), crate::arch())
}

/// A redirect must not carry the token to another host, or to plain http where anyone on the way can read it.
fn redirects(has_token: bool) -> Policy {
    Policy::custom(move |next| {
        if next.previous().len() > 10 {
            return next.error("stopped after 10 redirects");
        }
        let (Some(first), to) = (next.previous().first(), next.url()) else { return next.follow() };
        let host = |u: &reqwest::Url| format!("{}{}", u.host_str().unwrap_or_default(), u.port().map(|p| format!(":{p}")).unwrap_or_default());
        let refused = if !has_token {
            None
        } else if first.scheme() == "https" && to.scheme() != "https" {
            Some(format!("refused a redirect from https://{} to {}://{}: it would send your token without HTTPS", host(first), to.scheme(), host(to)))
        } else if !host(first).eq_ignore_ascii_case(&host(to)) {
            Some(format!("refused a redirect from {} to {}: it would send your token to another host. Log in with the dashboard's own address", host(first), host(to)))
        } else {
            None
        };
        match refused {
            Some(why) => next.error(why),
            None => next.follow(),
        }
    })
}

/// The reason at the bottom of an error.
fn root(e: &dyn std::error::Error) -> String {
    let mut at = e;
    while let Some(next) = at.source() {
        at = next;
    }
    at.to_string()
}

impl Client {
    pub fn new(base: &str, token: &str, insecure: bool) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .user_agent(user_agent())
            .connect_timeout(Duration::from_secs(15))
            // Uploads and logs take as long as they take.
            .timeout(None)
            .danger_accept_invalid_certs(insecure)
            .redirect(redirects(!token.is_empty()))
            .build()
            .context("The TLS library did not start")?;
        Ok(Self { base: base.trim_end_matches('/').into(), token: token.into(), http, down: None })
    }

    /// Sends a request and hands on the answer as it comes. The path is below /api/v1 unless it starts with /api/.
    pub fn send(&self, method: Method, path: &str, ask: Ask) -> Result<Response> {
        let under = if path.starts_with("/api/") { "" } else { "/api/v1" };
        let mut req = self.http.request(method, format!("{}{under}{path}", self.base)).header(ACCEPT, "application/json").query(ask.query);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        if let Some((name, value)) = ask.header {
            req = req.header(name, value);
        }
        if let Some(v) = ask.json {
            req = req.json(v);
        }
        if let Some((body, kind, size)) = ask.body {
            req = req.header(CONTENT_TYPE, kind).body(body);
            if let Some(n) = size {
                req = req.header(CONTENT_LENGTH, n);
            }
        }
        req.send().map_err(|e| {
            let why = root(&e);
            if e.is_redirect() {
                return anyhow::anyhow!(why);
            }
            NetworkError(match &self.down {
                Some(hint) => hint.clone(),
                None if why.contains("certificate") => {
                    format!("Cannot reach {}: its HTTPS certificate is not trusted ({why}). For a self-signed certificate, pass --insecure or set SERVE_INSECURE=1", self.base)
                }
                None => format!("Cannot reach {}: {why}", self.base),
            })
            .into()
        })
    }

    /// An answer that is not a success, as an error.
    pub fn checked(&self, res: Response) -> Result<Response> {
        if res.status().as_u16() < 300 {
            return Ok(res);
        }
        let status = res.status().as_u16();
        let wait = res.headers().get(RETRY_AFTER).and_then(|h| h.to_str().ok()?.trim().parse().ok()).map_or(Duration::ZERO, Duration::from_secs);
        let mut text = String::new();
        let _ = res.take(1 << 20).read_to_string(&mut text);
        let body: Value = serde_json::from_str(&text).unwrap_or_default();
        let mut message = body.text("error").or_else(|| body.text("message")).unwrap_or_default().to_owned();
        if body.is_null() && status == 404 && text.contains("<html") {
            message = "Not found. Is this the address of a Serve dashboard, and is it up to date?".into();
        }
        Err(ApiError { status, message, body, wait, url: self.base.clone() }.into())
    }

    /// Sends a request and reads the answer. After a 429 it waits as long as it is asked to, and tries again.
    pub fn call(&self, method: Method, path: &str, ask: Ask) -> Result<Value> {
        let Ask { query, json, mut body, header, no_retry } = ask;
        let once = body.is_some() || no_retry;
        for attempt in 0.. {
            let res = self.send(method.clone(), path, Ask { query, json, body: body.take(), header: header.clone(), no_retry }).and_then(|r| self.checked(r));
            match res {
                Ok(res) => return read(res),
                Err(e) => match e.downcast_ref::<ApiError>() {
                    Some(a) if a.status == 429 && attempt < 3 && !once => std::thread::sleep(a.wait.clamp(Duration::from_secs(1), Duration::from_secs(60))),
                    _ => return Err(e),
                },
            }
        }
        unreachable!("the last try returns")
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        self.call(Method::GET, path, Ask::default())
    }
    pub fn get_with(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        self.call(Method::GET, path, Ask { query, ..Ask::default() })
    }
    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.call(Method::POST, path, Ask { json: Some(body), ..Ask::default() })
    }
    pub fn patch(&self, path: &str, body: &Value) -> Result<Value> {
        self.call(Method::PATCH, path, Ask { json: Some(body), ..Ask::default() })
    }
    pub fn put(&self, path: &str, body: &Value) -> Result<Value> {
        self.call(Method::PUT, path, Ask { json: Some(body), ..Ask::default() })
    }
    pub fn delete(&self, path: &str) -> Result<Value> {
        self.call(Method::DELETE, path, Ask::default())
    }
    pub fn delete_with(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        self.call(Method::DELETE, path, Ask { query, ..Ask::default() })
    }

    /// Copies a file the server sends, and gives the headers that came with it.
    pub fn download(&self, path: &str, to: &mut impl std::io::Write) -> Result<HeaderMap> {
        let mut res = self.checked(self.send(Method::GET, path, Ask::default())?)?;
        let headers = res.headers().clone();
        res.copy_to(to)?;
        Ok(headers)
    }

    /* What many commands ask for */

    pub fn me(&self) -> Result<Value> {
        self.get("/me")
    }
    /// A list under its name in the answer, like `projects` of GET /projects.
    pub fn list(&self, path: &str, key: &str) -> Result<Vec<Value>> {
        take(self.get(path)?, key)
    }
    /// One thing under its name in the answer.
    pub fn one(&self, path: &str, key: &str) -> Result<Value> {
        Ok(self.get(path)?[key].take())
    }
    pub fn service(&self, id: &str) -> Result<Value> {
        self.one(&format!("/services/{}", p(id)), "service")
    }
    pub fn environments(&self, project: &str) -> Result<Vec<Value>> {
        self.list(&format!("/projects/{}/environments", p(project)), "environments")
    }
    /// All services, or those of a project and an environment.
    pub fn services(&self, project: &str, environment: &str) -> Result<Vec<Value>> {
        const PAGE: usize = 200;
        let mut all = Vec::new();
        loop {
            let mut query = vec![("limit", PAGE.to_string()), ("offset", all.len().to_string())];
            query.extend([("projectId", project), ("environmentId", environment)].into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k, v.to_owned())));
            let page = take(self.get_with("/services", &query)?, "services")?;
            let is_last = page.len() < PAGE;
            all.extend(page);
            if is_last {
                return Ok(all);
            }
        }
    }
}

pub fn take(mut answer: Value, key: &str) -> Result<Vec<Value>> {
    match answer[key].take() {
        Value::Array(all) => Ok(all),
        Value::Null => Ok(Vec::new()),
        _ => bail!("the server's answer could not be read: {key} is not a list"),
    }
}

fn read(res: Response) -> Result<Value> {
    let text = res.text().context("the connection ended before the answer was complete")?;
    let text = text.trim();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text).map_err(|e| {
        if text.starts_with('<') {
            anyhow::anyhow!("the server answered with a web page instead of JSON. Is this the address of a Serve dashboard?")
        } else {
            anyhow::anyhow!("the server's answer could not be read: {e}")
        }
    })
}

pub fn empty() -> Value {
    json!({})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(status: u16, message: &str) -> String {
        ApiError { status, message: message.into(), body: Value::Null, wait: Duration::ZERO, url: "https://a.test".into() }.to_string()
    }

    #[test]
    fn says_what_went_wrong() {
        assert!(error(401, "Unauthorized").starts_with("You are not logged in"));
        assert_eq!(error(401, "This token expired"), "This token expired. Run `serve login` to log in again.");
        assert_eq!(error(404, ""), "The server answered 404 Not Found.");
        assert_eq!(error(409, "Busy"), "Busy");
        assert!(error(503, "The API is turned off").contains("Settings → Security on https://a.test"));
    }

    #[test]
    fn escapes_a_part_of_a_path() {
        assert_eq!(p("a/b c?é"), "a%2Fb%20c%3F%C3%A9");
        assert_eq!(p("ab-1_2.3~"), "ab-1_2.3~");
    }

    #[test]
    fn reads_answers_that_lack_things() {
        let v = json!({ "name": "a", "n": 3.0, "ids": ["x", 1], "none": null });
        assert_eq!((v.s("name"), v.s("none"), v.s("gone"), v.int("n"), v.yes("gone")), ("a", "", "", 3, false));
        assert_eq!((v.texts("ids"), v.list("gone").len(), v.text("none")), (vec!["x".to_owned()], 0, None));
        assert!(take(json!({ "a": 1 }), "a").is_err() && take(json!({}), "a").unwrap().is_empty());
    }
}
