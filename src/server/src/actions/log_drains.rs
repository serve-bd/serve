use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{io::AsyncWriteExt, time::timeout};
use url::Url;

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{permissions::Permission, session::Member},
    common::{activity::Entry, ids::new_id, net},
    dashboard::Service,
    monitoring::log_drains::{self, DRAIN, Drain, Secrets, region_url, signing_region, splunk_base, syslog},
    variables::secrets::{AwsKey, sign_v4},
};

/// A drain may get the logs of any project.
async fn manager(call: &Call) -> Result<Member> {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    if me.project_ids.is_some() {
        return Err(told("Log drains cover every project: only members with access to all projects manage them."));
    }
    Ok(me)
}

async fn drain(call: &Call, me: &Member, id: &str) -> Result<Drain> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{DRAIN} where id = $1 and organization_id = $2")))
        .bind(id)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?
        .ok_or_else(|| told("Log drain not found."))
}

/// The servers follow in the background.
fn sync(call: &Call) {
    let app = call.app.clone();
    tokio::spawn(async move {
        if let Err(e) = log_drains::sync(&app).await {
            tracing::error!("[log drains] {e:#}");
        }
    });
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    name: String,
    kind: String,
    url: String,
    header_name: String,
    /// Empty keeps the saved one.
    header_value: String,
    username: String,
    password: String,
    project_ids: Vec<String>,
    #[serde(default)]
    service_ids: Vec<String>,
    index: String,
    sourcetype: String,
    #[serde(default)]
    insecure: bool,
}

impl Input {
    fn read(call: &Call, i: usize) -> Result<Self> {
        static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._/#-]{1,512}$").expect("the pattern is valid"));
        let mut d: Self = call.arg(i)?;
        d.name = sized(&d.name, "name", 1, 80, "Enter a name.")?;
        d.url = d.url.trim().to_owned();
        // CloudWatch is picked by its region.
        if d.kind == "cloudwatch"
            && let Some(url) = region_url(&d.url)
        {
            d.url = url;
        }
        let url = Url::parse(&d.url).map_err(|_| told("url: Enter a URL like https://logs.example.com/ingest, or a region like eu-west-1 for CloudWatch."))?;
        let good = match d.kind.as_str() {
            "syslog" => syslog(&d.url).is_some(),
            "http" | "loki" | "elasticsearch" | "splunk" | "cloudwatch" => matches!(url.scheme(), "http" | "https"),
            _ => return Err(told("kind: Choose where the logs go")),
        };
        if !good {
            return Err(told("url: Use tcp://, tls:// or udp:// with a port for syslog, and an http or https URL for the others."));
        }
        d.header_name = sized(&d.header_name, "headerName", 0, 100, "")?;
        if !d.header_name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(told("headerName: Use letters, digits and dashes in the header name."));
        }
        d.username = sized(&d.username, "username", 0, 200, "")?;
        d.sourcetype = sized(&d.sourcetype, "sourcetype", 0, 100, "")?;
        d.index = d.index.trim().to_owned();
        if d.kind == "cloudwatch" {
            if !d.index.is_empty() && !GROUP.is_match(&d.index) {
                return Err(told("index: Use letters, digits and . _ - / # in the log group."));
            }
            if d.username.is_empty() {
                return Err(told("username: Enter the access key ID."));
            }
        } else if d.index.len() > 100 || !d.index.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b)) {
            return Err(told("index: Use up to 100 lowercase letters, digits, dots, dashes and underscores in the index."));
        }
        if d.header_value.len() > 4000 || d.password.len() > 4000 || d.project_ids.len() > 200 || d.service_ids.len() > 1000 {
            return Err(told("Invalid input"));
        }
        Ok(d)
    }

    /// The typed secrets, or the saved ones where a field was left empty.
    fn secrets(&self, saved: Secrets) -> Result<Value> {
        let or = |typed: &str, saved: Option<String>| Some(typed.to_owned()).filter(|t| !t.is_empty()).or(saved);
        Ok(match self.kind.as_str() {
            "cloudwatch" => {
                let saved = saved.password.filter(|_| saved.username.as_deref() == Some(&self.username));
                let password = or(&self.password, saved).filter(|p| !p.is_empty()).ok_or_else(|| told("Enter the secret access key."))?;
                json!({ "username": self.username, "password": password })
            }
            "loki" | "elasticsearch" => json!({ "username": or(&self.username, saved.username), "password": or(&self.password, saved.password) }),
            "splunk" => json!({ "password": or(&self.password, saved.password) }),
            "syslog" => json!({}),
            _ if self.header_name.is_empty() => json!({}),
            _ => {
                let saved = saved.header.filter(|h| h.name == self.header_name).map(|h| h.value);
                json!({ "header": { "name": self.header_name, "value": or(&self.header_value, saved).unwrap_or_default() } })
            }
        })
    }

    fn options(&self) -> Option<Value> {
        let filled = |v: &str| Some(v.to_owned()).filter(|v| !v.is_empty());
        let mut out = Map::new();
        if matches!(self.kind.as_str(), "elasticsearch" | "splunk" | "cloudwatch") {
            out.insert("index".into(), json!(filled(&self.index)));
        }
        if self.kind == "splunk" {
            out.insert("sourcetype".into(), json!(filled(&self.sourcetype)));
        }
        if self.insecure {
            out.insert("insecure".into(), json!(true));
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }
}

/// Only Root sends logs into its own network.
async fn check_place(me: &Member, url: &str) -> Result<()> {
    let host = Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
    if !me.is_root && net::host_is_private(&host).await { Err(told("That address is on a private network or does not resolve.")) } else { Ok(()) }
}

async fn write(call: &Call, me: &Member, id: &str, d: &Input, saved: Secrets) -> Result<()> {
    // Only the organization's own; none of them counts as nothing picked.
    let projects: Vec<String> =
        sqlx::query_scalar("select id from project where organization_id = $1 and id = any($2)").bind(&me.org.id).bind(&d.project_ids).fetch_all(call.db()).await?;
    let services: Vec<String> = sqlx::query_scalar("select s.id from service s join project p on p.id = s.project_id where p.organization_id = $1 and s.id = any($2)")
        .bind(&me.org.id)
        .bind(&d.service_ids)
        .fetch_all(call.db())
        .await?;
    // Nothing that is null is kept in the sealed text.
    let mut secrets = d.secrets(saved)?;
    if let Some(map) = secrets.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    sqlx::query(
        "insert into log_drain (id, organization_id, name, kind, url, secrets, project_ids, service_ids, options) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         on conflict (id) do update set name = excluded.name, kind = excluded.kind, url = excluded.url, secrets = excluded.secrets, project_ids = excluded.project_ids,
           service_ids = excluded.service_ids, options = excluded.options, updated_at = now()",
    )
    .bind(id)
    .bind(&me.org.id)
    .bind(&d.name)
    .bind(&d.kind)
    .bind(&d.url)
    .bind(call.app.cipher.encrypt(&secrets.to_string()))
    .bind(Some(projects).filter(|p| !p.is_empty()))
    .bind(Some(services).filter(|s| !s.is_empty()))
    .bind(d.options())
    .execute(call.db())
    .await?;
    sync(call);
    Ok(())
}

pub async fn add(call: &Call) -> Done {
    let me = manager(call).await?;
    let d = Input::read(call, 0)?;
    check_place(&me, &d.url).await?;
    let id = new_id();
    write(call, &me, &id, &d, Secrets::default()).await?;
    let message = format!("Added the log drain {}", d.name);
    call.log(&me, Entry { target: Some(("log-drain", &id)), action: "log-drain.added", message, ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

pub async fn update(call: &Call) -> Done {
    let me = manager(call).await?;
    let row = drain(call, &me, &call.text(0)?).await?;
    let d = Input::read(call, 1)?;
    check_place(&me, &d.url).await?;
    // Saved secrets go to their own address only.
    let saved = if d.url == row.url { row.secrets(&call.app.cipher) } else { Secrets::default() };
    write(call, &me, &row.id, &d, saved).await?;
    Ok(Value::Null)
}

pub async fn enable(call: &Call) -> Done {
    let me = manager(call).await?;
    let row = drain(call, &me, &call.text(0)?).await?;
    sqlx::query("update log_drain set enabled = $2, updated_at = now() where id = $1").bind(&row.id).bind(call.arg::<bool>(1)?).execute(call.db()).await?;
    sync(call);
    Ok(Value::Null)
}

/// Sends one service's logs to a drain, or stops.
pub async fn set_service(call: &Call) -> Done {
    let me = manager(call).await?;
    let row = drain(call, &me, &call.text(0)?).await?;
    let service = Service::find(call.db(), &me, &call.text(1)?).await?;
    if row.project_ids.as_ref().is_some_and(|p| p.contains(&service.project_id)) {
        return Err(told(format!("{} sends the logs of this whole project. Change it in Integrations → Log drains.", row.name)));
    }
    let mut services = row.service_ids.unwrap_or_default();
    services.retain(|s| *s != service.id);
    if call.arg::<bool>(2)? {
        services.push(service.id);
    }
    sqlx::query("update log_drain set service_ids = $2, updated_at = now() where id = $1").bind(&row.id).bind(Some(services).filter(|s| !s.is_empty())).execute(call.db()).await?;
    sync(call);
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = manager(call).await?;
    let row = drain(call, &me, &call.text(0)?).await?;
    sqlx::query("delete from log_drain where id = $1").bind(&row.id).execute(call.db()).await?;
    let message = format!("Removed the log drain {}", row.name);
    call.log(&me, Entry { target: Some(("log-drain", &row.id)), action: "log-drain.removed", message, ..Entry::default() }).await;
    sync(call);
    Ok(Value::Null)
}

/* A test line, sent as Vector sends them */

const WAIT: Duration = Duration::from_secs(10);

pub async fn test(call: &Call) -> Done {
    let me = manager(call).await?;
    let row = drain(call, &me, &call.text(0)?).await?;
    check_place(&me, &row.url).await?;
    let secrets = row.secrets(&call.app.cipher);
    let line = log_drains::sample(&me.org.id);
    let sent = match row.kind.as_str() {
        "syslog" => send_syslog(&row, &line, me.is_root).await,
        "cloudwatch" => send_cloudwatch(&row, &secrets, &line, me.is_root).await,
        _ => send_http(&row, &secrets, &line, me.is_root).await,
    };
    sent.map(|()| Value::Null).map_err(|e| told(format!("{e:#}")))
}

async fn post(url: &str, headers: &[(String, String)], body: String, row: &Drain, private: bool) -> anyhow::Result<(u16, String)> {
    let host = Url::parse(url)?.host_str().unwrap_or_default().to_owned();
    let mut ask = net::client_for(private, row.insecure())?.post(url).timeout(WAIT).body(body);
    for (name, value) in headers {
        ask = ask.header(name, value);
    }
    let res = ask.send().await.map_err(|e| anyhow!("Could not reach {host}: {}", net::reason(&e)))?;
    let status = res.status().as_u16();
    let text = String::from_utf8_lossy(&net::read(res, 64 * 1024).await.unwrap_or_default()).into_owned();
    Ok((status, text))
}

async fn send_http(row: &Drain, secrets: &Secrets, line: &Value, private: bool) -> anyhow::Result<()> {
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    let login = |v: &Option<String>| v.clone().unwrap_or_default();
    let (user, password) = (login(&secrets.username), login(&secrets.password));
    let base = row.url.trim_end_matches('/');
    let (url, body) = match row.kind.as_str() {
        "loki" => {
            let base = base.strip_suffix("/loki/api/v1/push").unwrap_or(base).trim_end_matches('/');
            let names: Map<String, Value> = ["project", "environment", "service", "stream", "server"].into_iter().map(|k| (k.to_owned(), line[k].clone())).collect();
            let at = format!("{}000000", Utc::now().timestamp_millis());
            (format!("{base}/loki/api/v1/push"), json!({ "streams": [{ "stream": names, "values": [[at, line.to_string()]] }] }).to_string())
        }
        "elasticsearch" => {
            headers[0].1 = "application/x-ndjson".into();
            let index = format!("{}-{}", row.option("index").unwrap_or("serve-logs"), Utc::now().format("%Y.%m.%d"));
            let mut line = line.clone();
            line["@timestamp"] = line["timestamp"].clone();
            (format!("{base}/_bulk"), format!("{}\n{line}\n", json!({ "create": { "_index": index } })))
        }
        "splunk" => {
            headers.push(("authorization".into(), format!("Splunk {password}")));
            let mut event = json!({ "event": line, "sourcetype": row.option("sourcetype").unwrap_or("serve"), "host": line["server"] });
            if let Some(index) = row.option("index") {
                event["index"] = json!(index);
            }
            (format!("{}/services/collector/event", splunk_base(&row.url)), event.to_string())
        }
        _ => {
            headers.extend(secrets.header.as_ref().filter(|h| !h.name.is_empty()).map(|h| (h.name.clone(), h.value.clone())));
            (row.url.clone(), json!([line]).to_string())
        }
    };
    if matches!(row.kind.as_str(), "loki" | "elasticsearch") && !(user.is_empty() && password.is_empty()) {
        headers.push(("authorization".into(), format!("Basic {}", STANDARD.encode(format!("{user}:{password}")))));
    }
    let (status, text) = post(&url, &headers, body, row, private).await?;
    let start: String = text.chars().take(300).collect();
    if !(200..300).contains(&status) {
        let host = Url::parse(&url)?.host_str().unwrap_or_default().to_owned();
        bail!("{host} answered {status}{}", if start.is_empty() { start } else { format!(": {start}") });
    }
    let refused = row.kind == "elasticsearch" && serde_json::from_str::<Value>(&text).is_ok_and(|v| v["errors"] == true);
    if refused { bail!("Elasticsearch refused the line: {start}") } else { Ok(()) }
}

/// One line over TCP, TLS or UDP. The address that was checked is the one connected to.
async fn send_syslog(row: &Drain, line: &Value, private: bool) -> anyhow::Result<()> {
    let to = syslog(&row.url).context("Use tcp://, tls:// or udp:// with a port.")?;
    let text = |key: &str| line[key].as_str().unwrap_or_default();
    let message = format!("<14>1 {} {} {} - - - {}\n", text("timestamp"), text("server"), text("service"), text("message"));
    let place = format!("{}:{}", to.host, to.port);
    let found = net::addresses(&to.host).await.map_err(|e| anyhow!("Could not reach {place}: {e}"))?;
    if !private && found.iter().any(|a| net::is_private(*a)) {
        bail!("{} is on a private network or does not resolve.", to.host);
    }
    let address = std::net::SocketAddr::new(*found.first().with_context(|| format!("Could not reach {place}: it has no address"))?, to.port);
    let send = async {
        if to.udp {
            let from = if address.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
            tokio::net::UdpSocket::bind(from).await?.send_to(message.as_bytes(), address).await?;
            return anyhow::Ok(());
        }
        let mut stream = tokio::net::TcpStream::connect(address).await?;
        if to.tls {
            let name = rustls_pki_types::ServerName::try_from(to.host.clone())?;
            let mut stream = tokio_rustls::TlsConnector::from(Arc::new(net::tls(row.insecure())?)).connect(name, stream).await?;
            stream.write_all(message.as_bytes()).await?;
            stream.shutdown().await?;
        } else {
            stream.write_all(message.as_bytes()).await?;
            stream.shutdown().await?;
        }
        Ok(())
    };
    timeout(WAIT, send).await.map_err(|_| anyhow!("{place} did not answer in time."))?.map_err(|e| anyhow!("Could not reach {place}: {e}"))
}

/// One line in the log group, which is made first when it is missing, as Vector does.
async fn send_cloudwatch(row: &Drain, secrets: &Secrets, line: &Value, private: bool) -> anyhow::Result<()> {
    let url = Url::parse(&row.url)?;
    let host = url.port().map_or_else(|| url.host_str().unwrap_or_default().to_owned(), |p| format!("{}:{p}", url.host_str().unwrap_or_default()));
    let group = row.option("index").unwrap_or("serve");
    let key = AwsKey { id: secrets.username.as_deref().unwrap_or_default(), secret: secrets.password.as_deref().unwrap_or_default(), session: None };
    let region = signing_region(&row.url);
    // None when it worked, else the error AWS names and why.
    let call = async |action: &str, payload: Value| -> anyhow::Result<Option<(String, String)>> {
        let body = payload.to_string();
        let target = format!("Logs_20140328.{action}");
        let own = [("content-type", "application/x-amz-json-1.1"), ("x-amz-target", target.as_str())];
        let mut headers = sign_v4(&key, &region, "logs", "POST", &host, "/", &own, &body, Utc::now());
        headers.retain(|(k, _)| k != "host");
        let (status, text) = post(&format!("{}/", url.origin().ascii_serialization()), &headers, body, row, private).await?;
        let answer: Value = serde_json::from_str(&text).unwrap_or_default();
        if (200..300).contains(&status) {
            return Ok((!answer["rejectedLogEventsInfo"].is_null()).then(|| ("Rejected".into(), "The line was refused. Check the clock of this server.".into())));
        }
        let kind = answer["__type"].as_str().and_then(|t| t.rsplit('#').next()).unwrap_or_default().to_owned();
        let said = answer["message"].as_str().or(answer["Message"].as_str()).map_or_else(|| format!("{host} answered {status}"), str::to_owned);
        Ok(Some((kind, said)))
    };
    let stream = json!({ "logGroupName": group, "logStreamName": line["service"] });
    let mut denied = None;
    for (action, payload) in [("CreateLogGroup", json!({ "logGroupName": group })), ("CreateLogStream", stream.clone())] {
        if let Some((_, why)) = call(action, payload).await?.filter(|(kind, _)| kind != "ResourceAlreadyExistsException") {
            denied = denied.or(Some(why));
        }
    }
    let mut events = stream;
    events["logEvents"] = json!([{ "timestamp": Utc::now().timestamp_millis(), "message": line.to_string() }]);
    match call("PutLogEvents", events).await? {
        // The group is missing because it could not be made: that is the reason to tell.
        Some((kind, why)) => bail!("CloudWatch: {}", denied.filter(|_| kind == "ResourceNotFoundException").unwrap_or(why)),
        None => Ok(()),
    }
}
