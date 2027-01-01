//! Sends container logs to other places. A Vector container on each server reads
//! the logs from Docker and gives every drain the lines of its own organization only.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock},
};

use bollard::{
    models::{ContainerCreateBody, HostConfig, HostConfigLogConfig, RestartPolicy, RestartPolicyNameEnum},
    query_parameters::CreateContainerOptionsBuilder,
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::FromRow;
use url::Url;

use crate::{
    App, Shared,
    common::crypto::{Cipher, sha256_hex},
    docker::{self, label},
    machine::{Machine, Row},
};

const IMAGE: &str = "timberio/vector:0.58.0-alpine";
const CONTAINER: &str = "serve-log-drain";

#[derive(Default, Deserialize)]
pub struct Secrets {
    pub header: Option<Header>,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Default, Deserialize)]
pub struct Header {
    pub name: String,
    pub value: String,
}

#[derive(FromRow)]
pub struct Drain {
    pub id: String,
    pub organization_id: String,
    pub name: String,
    pub kind: String,
    pub url: String,
    secrets: Option<String>,
    pub project_ids: Option<Vec<String>>,
    pub service_ids: Option<Vec<String>>,
    pub options: Option<Value>,
}

pub const DRAIN: &str = "select id, organization_id, name, kind, url, secrets, project_ids, service_ids, options from log_drain";

impl Drain {
    pub fn secrets(&self, cipher: &Cipher) -> Secrets {
        self.secrets.as_deref().and_then(|s| cipher.decrypt(s)).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn option(&self, key: &str) -> Option<&str> {
        self.options.as_ref()?[key].as_str().filter(|v| !v.is_empty())
    }

    /// A self-signed certificate is fine.
    pub fn insecure(&self) -> bool {
        self.options.as_ref().is_some_and(|o| o["insecure"] == true)
    }

    fn covers(&self, s: &Placed) -> bool {
        let has = |ids: &Option<Vec<String>>, id: &str| ids.as_ref().is_some_and(|ids| ids.iter().any(|x| x == id));
        s.organization_id == self.organization_id && (has(&self.project_ids, &s.project_id) || has(&self.service_ids, &s.id))
    }
}

/// Where a syslog drain sends to: tcp://, tls:// or udp:// with a port.
pub struct Syslog {
    pub udp: bool,
    pub tls: bool,
    pub host: String,
    pub port: u16,
}

pub fn syslog(url: &str) -> Option<Syslog> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']').to_owned();
    matches!(url.scheme(), "tcp" | "tls" | "udp").then_some(())?;
    Some(Syslog { udp: url.scheme() == "udp", tls: url.scheme() == "tls", port: url.port()?, host }).filter(|s| !s.host.is_empty())
}

/// The region of an address of CloudWatch itself.
fn region_of(url: &str) -> Option<String> {
    static OWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https://logs\.([a-z0-9-]+)\.amazonaws\.com(\.cn)?/?$").expect("the pattern is valid"));
    OWN.captures(url).map(|c| c[1].to_owned())
}

/// The region a request is signed for. A VPC endpoint has it in its name; anything else takes the default.
pub fn signing_region(url: &str) -> String {
    static VPC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.logs\.([a-z0-9-]+)\.vpce\.amazonaws\.com").expect("the pattern is valid"));
    region_of(url).or_else(|| VPC.captures(url).map(|c| c[1].to_owned())).unwrap_or_else(|| "us-east-1".into())
}

/// "eu-west-1" as the address of CloudWatch there.
pub fn region_url(region: &str) -> Option<String> {
    static REGION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]{2}(-[a-z]+)+-\d$").expect("the pattern is valid"));
    let region = region.trim().to_lowercase();
    REGION.is_match(&region).then(|| format!("https://logs.{region}.amazonaws.com{}", if region.starts_with("cn-") { ".cn" } else { "" }))
}

/// A service whose logs may be sent, and where it runs.
struct Placed {
    id: String,
    organization_id: String,
    project_id: String,
    names: [String; 4],
    servers: HashSet<String>,
}

/// The table Vector looks the service of a line up in.
fn table(services: &[&Placed]) -> String {
    let cell = |v: &str| if v.contains(['"', ',', '\n', '\r']) { format!("\"{}\"", v.replace('"', "\"\"")) } else { v.to_owned() };
    let mut rows: Vec<&&Placed> = services.iter().collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    let lines = rows.iter().map(|s| {
        let [project, environment, service, kind] = &s.names;
        [&s.id, &s.organization_id, &s.project_id, project, environment, service, kind].map(|v| cell(v)).join(",")
    });
    std::iter::once("service_id,organization_id,project_id,project,environment,service,type".to_owned()).chain(lines).map(|l| l + "\n").collect()
}

/// Vector's settings for one server. A line whose service is not in the table (Vector itself, the proxy,
/// helpers) is dropped.
fn settings(cipher: &Cipher, server: &str, drains: &[&Drain], table: &str) -> Value {
    let quoted = |v: &str| json!(v).to_string();
    let enrich = [
        // The table is read again with the settings: its hash makes a changed table changed settings.
        format!("# services {}", &sha256_hex(table)[..16]),
        r#"sid = string(.label."serve.service") ?? """#.into(),
        r#"if sid == "" { abort }"#.into(),
        r#"row, err = get_enrichment_table_record("serve_services", {"service_id": sid})"#.into(),
        "if err != null { abort }".into(),
        ". = {".into(),
        r#"  "timestamp": .timestamp,"#.into(),
        r#"  "message": .message,"#.into(),
        r#"  "stream": .stream,"#.into(),
        r#"  "organization_id": row.organization_id,"#.into(),
        r#"  "project_id": row.project_id,"#.into(),
        r#"  "project": row.project,"#.into(),
        r#"  "environment": row.environment,"#.into(),
        r#"  "service_id": sid,"#.into(),
        r#"  "service": row.service,"#.into(),
        r#"  "service_type": row.type,"#.into(),
        r#"  "deployment": .label."serve.deployment","#.into(),
        r#"  "kind": .label."serve.kind","#.into(),
        r#"  "container": .container_name,"#.into(),
        format!(r#"  "server": {}"#, quoted(server)),
        "}".into(),
    ];
    let mut transforms = Map::new();
    // When a container stops, Vector reads its log once more from the last line it saw.
    transforms.insert(
        "serve_dedupe".into(),
        json!({ "type": "dedupe", "inputs": ["serve_docker"], "fields": { "match": ["container_id", "stream", "timestamp", "message"] }, "cache": { "num_events": 10_000 } }),
    );
    transforms.insert("serve_enrich".into(), json!({ "type": "remap", "inputs": ["serve_dedupe"], "source": enrich.join("\n") }));
    let mut sinks = Map::new();
    for d in drains {
        let picked: Vec<String> = [(&d.project_ids, ".project_id"), (&d.service_ids, ".service_id")]
            .into_iter()
            .filter_map(|(ids, field)| ids.as_ref().filter(|i| !i.is_empty()).map(|ids| format!("includes({}, {field})", json!(ids))))
            .collect();
        let (true, secrets) = (!picked.is_empty(), d.secrets(cipher)) else { continue };
        let filter = format!("drain_{}", d.id);
        let condition =
            format!(".organization_id == {} && {}", quoted(&d.organization_id), if picked.len() > 1 { format!("({})", picked.join(" || ")) } else { picked[0].clone() });
        // A place that is down must not make Vector keep everything in memory.
        let buffer = json!({ "type": "memory", "max_events": 10_000, "when_full": "drop_newest" });
        let login = |v: &Option<String>| v.clone().unwrap_or_default();
        let has_login = !login(&secrets.username).is_empty() || !login(&secrets.password).is_empty();
        let mut sink = match d.kind.as_str() {
            "loki" => {
                let base = d.url.trim_end_matches('/');
                let base = base.strip_suffix("/loki/api/v1/push").unwrap_or(base).trim_end_matches('/');
                json!({
                    "type": "loki", "endpoint": base, "encoding": { "codec": "json" }, "out_of_order_action": "accept",
                    "labels": { "project": "{{ project }}", "environment": "{{ environment }}", "service": "{{ service }}", "stream": "{{ stream }}", "server": "{{ server }}" },
                })
            }
            "elasticsearch" => json!({
                "type": "elasticsearch", "endpoints": [d.url.strip_suffix('/').unwrap_or(&d.url)], "mode": "bulk", "api_version": "auto",
                "bulk": { "index": format!("{}-%Y.%m.%d", d.option("index").unwrap_or("serve-logs")), "action": "create" }, "healthcheck": { "enabled": false },
            }),
            "splunk" => {
                let mut sink = json!({
                    "type": "splunk_hec_logs", "endpoint": splunk_base(&d.url), "default_token": login(&secrets.password), "encoding": { "codec": "json" },
                    "sourcetype": d.option("sourcetype").unwrap_or("serve"), "host_key": "server", "healthcheck": { "enabled": false },
                });
                if let Some(index) = d.option("index") {
                    sink["index"] = json!(index);
                }
                sink
            }
            "cloudwatch" => {
                // Without keys Vector would sign in as the machine it runs on, which is not the organization's.
                if login(&secrets.username).is_empty() || login(&secrets.password).is_empty() {
                    continue;
                }
                let mut sink = json!({
                    "type": "aws_cloudwatch_logs", "region": signing_region(&d.url), "group_name": d.option("index").unwrap_or("serve"), "stream_name": "{{ %stream }}",
                    "create_missing_group": true, "create_missing_stream": true, "encoding": { "codec": "json" }, "healthcheck": { "enabled": false },
                    "auth": { "access_key_id": secrets.username, "secret_access_key": secrets.password },
                });
                if region_of(&d.url).is_none() {
                    sink["endpoint"] = json!(d.url.strip_suffix('/').unwrap_or(&d.url));
                }
                // One stream per service; ":" and "*" are not allowed in its name.
                let source = r#"%stream = replace(join!([.project, .environment, .service], "/"), r'[:*]', "-")"#;
                transforms.insert(format!("{filter}_stream"), json!({ "type": "remap", "inputs": [filter], "source": source }));
                sink["inputs"] = json!([format!("{filter}_stream")]);
                sink
            }
            "syslog" => {
                let Some(to) = syslog(&d.url) else { continue };
                // <priority>1 time host app - - - message. 14 is user.info, 11 user.err.
                let source = [
                    r#"pri = if .stream == "stderr" { "11" } else { "14" }"#,
                    r#"app = replace(string(.service) ?? "serve", r'[^A-Za-z0-9._-]', "-")"#,
                    r#"host = replace(string(.server) ?? "serve", r'[^A-Za-z0-9._-]', "-")"#,
                    r#"ts = format_timestamp!(.timestamp, format: "%+")"#,
                    r#". = {"message": "<" + pri + ">1 " + ts + " " + host + " " + app + " - - - " + (string(.message) ?? "")}"#,
                ];
                transforms.insert(format!("{filter}_syslog"), json!({ "type": "remap", "inputs": [filter], "source": source.join("\n") }));
                let host = if to.host.contains(':') { format!("[{}]", to.host) } else { to.host.clone() };
                let mut sink = json!({
                    "type": "socket", "inputs": [format!("{filter}_syslog")], "buffer": buffer, "mode": if to.udp { "udp" } else { "tcp" }, "address": format!("{host}:{}", to.port),
                    "encoding": { "codec": "text" },
                });
                if !to.udp {
                    sink["framing"] = json!({ "method": "newline_delimited" });
                }
                if to.tls {
                    sink["tls"] = if d.insecure() { json!({ "enabled": true, "verify_certificate": false, "verify_hostname": false }) } else { json!({ "enabled": true }) };
                }
                transforms.insert(filter.clone(), json!({ "type": "filter", "inputs": ["serve_enrich"], "condition": condition }));
                sinks.insert(format!("{filter}_out"), sink);
                continue;
            }
            _ => {
                let mut sink = json!({ "type": "http", "uri": d.url, "method": "post", "encoding": { "codec": "json" } });
                if let Some(h) = secrets.header.filter(|h| !h.name.is_empty()) {
                    sink["request"] = json!({ "retry_attempts": 10, "headers": { h.name: h.value } });
                }
                sink
            }
        };
        if matches!(d.kind.as_str(), "loki" | "elasticsearch") && has_login {
            sink["auth"] = json!({ "strategy": "basic", "user": login(&secrets.username), "password": login(&secrets.password) });
        }
        let own = sink.as_object_mut().expect("it is an object");
        own.entry("inputs").or_insert_with(|| json!([filter]));
        own.entry("request").or_insert_with(|| json!({ "retry_attempts": 10 }));
        own.insert("buffer".into(), buffer);
        own.insert("batch".into(), json!({ "timeout_secs": 5, "max_events": 1000 }));
        if d.insecure() {
            own.insert("tls".into(), json!({ "verify_certificate": false, "verify_hostname": false }));
        }
        transforms.insert(filter.clone(), json!({ "type": "filter", "inputs": ["serve_enrich"], "condition": condition }));
        sinks.insert(format!("{filter}_out"), sink);
    }
    let columns: Map<String, Value> =
        ["service_id", "organization_id", "project_id", "project", "environment", "service", "type"].into_iter().map(|c| (c.to_owned(), json!("string"))).collect();
    json!({
        "data_dir": "/var/lib/vector",
        "api": { "enabled": false },
        "enrichment_tables": { "serve_services": { "type": "file", "file": { "path": "/etc/vector/services.csv", "encoding": { "type": "csv" } }, "schema": columns } },
        "sources": { "serve_docker": { "type": "docker_logs", "include_labels": ["serve.managed=true"] } },
        "transforms": transforms,
        "sinks": sinks,
    })
}

/// A Splunk server's address, whichever of its own was typed.
pub fn splunk_base(url: &str) -> &str {
    url.split("/services/collector").next().unwrap_or(url).trim_end_matches('/')
}

async fn ensure(m: &Machine, settings: &Value, table: &str) -> anyhow::Result<()> {
    let dir = m.path("log-drains");
    m.write(&format!("{dir}/services.csv"), table, Some(0o600)).await?;
    m.write(&format!("{dir}/vector.json"), format!("{settings:#}\n"), Some(0o600)).await?;
    let d = &m.docker;
    let there = docker::found(d.inspect_container(CONTAINER, None).await)?;
    let current = there.filter(|c| c.config.as_ref().and_then(|c| c.image.as_deref()) == Some(IMAGE));
    if current.is_none() {
        docker::remove_now(d, CONTAINER).await?;
        if !docker::image_exists(d, IMAGE).await? {
            docker::pull(d, IMAGE, None, None, None).await?;
        }
        let body = ContainerCreateBody {
            image: Some(IMAGE.into()),
            cmd: Some(["--config", "/etc/vector/vector.json", "--watch-config"].map(str::to_owned).into()),
            labels: Some(HashMap::from([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), "log-drain".to_owned())])),
            host_config: Some(HostConfig {
                restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: None }),
                binds: Some(vec!["/var/run/docker.sock:/var/run/docker.sock:ro".into(), format!("{dir}:/etc/vector:ro")]),
                memory: Some(256 * 1024 * 1024),
                log_config: Some(HostConfigLogConfig {
                    typ: Some("json-file".into()),
                    config: Some(HashMap::from([("max-size".to_owned(), "5m".to_owned()), ("max-file".to_owned(), "2".to_owned())])),
                }),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        // 409: another one makes it at this moment.
        docker::done(d.create_container(Some(CreateContainerOptionsBuilder::default().name(CONTAINER).build()), body).await, &[409])?;
    }
    docker::done(d.start_container(CONTAINER, None).await, &[304])?;
    Ok(())
}

async fn placed(app: &App, organizations: &[&str]) -> sqlx::Result<Vec<Placed>> {
    #[derive(FromRow)]
    struct Service {
        id: String,
        organization_id: String,
        project_id: String,
        project: String,
        environment: String,
        name: String,
        kind: String,
        server_id: String,
        distribution: Option<Value>,
        database: Option<Value>,
    }
    let rows: Vec<Service> = sqlx::query_as(
        "select s.id, p.organization_id, p.id as project_id, p.name as project, e.name as environment, s.name, s.type as kind, s.server_id, s.distribution, s.database
         from service s join project p on p.id = s.project_id join environment e on e.id = s.environment_id where p.organization_id = any($1)",
    )
    .bind(organizations)
    .fetch_all(&app.db)
    .await?;
    let place = |s: Service| {
        let mut servers: HashSet<String> = crate::dashboard::service_servers(&s.server_id, s.distribution.as_ref()).into_iter().collect();
        // Read replicas may run elsewhere.
        let replicas = s.database.as_ref().filter(|d| d["replica"]["enabled"] == true).and_then(|d| d["replica"]["instances"].as_array().cloned());
        servers.extend(replicas.into_iter().flatten().filter_map(|r| r["serverId"].as_str().map(str::to_owned)));
        Placed { id: s.id, organization_id: s.organization_id, project_id: s.project_id, names: [s.project, s.environment, s.name, s.kind], servers }
    };
    Ok(rows.into_iter().map(place).collect())
}

/// Every ready server runs Vector with the drains that are on, or none when there are none. Only what
/// changed is written, so it may run often.
pub async fn sync(app: &Shared) -> anyhow::Result<()> {
    /// One at a time: a change during a run is seen by the next.
    static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _running = RUNNING.lock().await;
    let mut drains: Vec<Drain> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{DRAIN} where enabled"))).fetch_all(&app.db).await?;
    drains.retain(|d| [&d.project_ids, &d.service_ids].iter().any(|ids| ids.as_ref().is_some_and(|i| !i.is_empty())));
    let organizations: Vec<&str> = drains.iter().map(|d| d.organization_id.as_str()).collect::<HashSet<_>>().into_iter().collect();
    let services = placed(app, &organizations).await?;
    let ids: Vec<String> = sqlx::query_scalar("select id from server where status = 'ready' or is_local").fetch_all(&app.db).await?;
    let on = |id: String| {
        let (drains, services) = (&drains, &services);
        async move {
            let done = async {
                let m: Arc<Machine> = app.machine(&id).await?;
                let row: &Row = &m.row;
                let here: Vec<&Drain> = drains.iter().filter(|d| row.allows(&d.organization_id) && services.iter().any(|s| d.covers(s) && s.servers.contains(&row.id))).collect();
                if here.is_empty() {
                    docker::remove_now(&m.docker, CONTAINER).await?;
                    return m.remove(&m.path("log-drains")).await;
                }
                let known: Vec<&Placed> = services.iter().filter(|s| row.allows(&s.organization_id)).collect();
                let table = table(&known);
                ensure(&m, &settings(&app.cipher, &row.name, &here, &table), &table).await
            };
            if let Err(e) = done.await {
                tracing::warn!("[log drains] {id}: {e:#}");
            }
        }
    };
    futures_util::future::join_all(ids.into_iter().map(on)).await;
    Ok(())
}

/// One line as a drain gets it, for "Send test".
pub fn sample(organization_id: &str) -> Value {
    json!({
        "timestamp": crate::instance::now_iso(), "message": "Test line from Serve: this drain works.", "stream": "stdout", "organization_id": organization_id, "project_id": "test",
        "project": "Serve", "environment": "test", "service_id": "test", "service": "log-drain-test", "service_type": "app", "deployment": null, "kind": "app",
        "container": "serve-log-drain-test", "server": "dashboard",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn vector_gets_what_node_wrote() {
        #[derive(Deserialize)]
        struct Case {
            drain: Value,
            secrets: Value,
            config: Value,
        }
        #[derive(Deserialize)]
        struct Fixture {
            services: Vec<[String; 7]>,
            table: String,
            cases: Vec<Case>,
        }
        let f: Fixture = serde_json::from_str(include_str!("../../tests/log-drains.json")).unwrap();
        let services: Vec<Placed> = f
            .services
            .into_iter()
            .map(|[id, organization_id, project_id, project, environment, service, kind]| Placed {
                id,
                organization_id,
                project_id,
                names: [project, environment, service, kind],
                servers: HashSet::new(),
            })
            .collect();
        assert_eq!(table(&services.iter().collect::<Vec<_>>()), f.table);
        let cipher = crate::common::crypto::Cipher::new("k");
        for c in f.cases {
            let list = |key: &str| c.drain[key].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap().to_owned()).collect());
            let text = |key: &str| c.drain[key].as_str().unwrap_or_default().to_owned();
            let drain = Drain {
                id: text("id"),
                organization_id: text("organizationId"),
                name: String::new(),
                kind: text("kind"),
                url: text("url"),
                secrets: Some(cipher.encrypt(&c.secrets.to_string())),
                project_ids: list("projectIds"),
                service_ids: list("serviceIds"),
                options: Some(c.drain.clone()),
            };
            assert_eq!(settings(&cipher, "main \"1\"", &[&drain], &f.table), c.config, "{}", c.drain);
        }
    }

    #[test]
    fn addresses() {
        assert_eq!(region_url(" EU-west-1").as_deref(), Some("https://logs.eu-west-1.amazonaws.com"));
        assert_eq!(signing_region("https://logs.cn-north-1.amazonaws.com.cn"), "cn-north-1");
        assert_eq!(signing_region("https://vpce-1.logs.eu-west-1.vpce.amazonaws.com"), "eu-west-1");
        assert_eq!(signing_region("http://localstack:4566"), "us-east-1");
        let s = syslog("tls://[::1]:6514").unwrap();
        assert!(s.tls && !s.udp && s.host == "::1" && s.port == 6514);
        assert!(syslog("tcp://host").is_none() && syslog("http://host:1").is_none());
        assert_eq!(splunk_base("https://s.test:8088/services/collector/event"), "https://s.test:8088");
    }
}
