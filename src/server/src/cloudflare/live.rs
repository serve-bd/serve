//! Tunnels and certificates against a small copy of Cloudflare and a test authority (Pebble), on the throwaway
//! server: `cargo test cloudflare::live -- --ignored`, with what proxy::live needs.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use bollard::models::{ContainerCreateBody, HostConfig};
use serde_json::{Value, json};

use super::tunnels;
use crate::{
    App, docker,
    domains::{
        certificates,
        dns::{self, Client, Kind, MARK, Moved, Zone},
    },
    proxy,
};

/// Records by id, the last routes of a tunnel, and what was deleted.
#[derive(Default)]
struct Fake {
    records: Vec<Value>,
    routes: Value,
    deleted: Vec<String>,
    made: usize,
}

type Shared = Arc<Mutex<Fake>>;

fn said(result: Value) -> Response {
    Json(json!({ "success": true, "errors": [], "result": result, "result_info": { "page": 1, "total_pages": 1 } })).into_response()
}

async fn cloudflare(State(fake): State<Shared>, method: Method, uri: Uri, Query(q): Query<HashMap<String, String>>, body: String) -> Response {
    let mut fake = fake.lock().unwrap();
    let body: Value = serde_json::from_str(&body).unwrap_or_default();
    let parts: Vec<&str> = uri.path().trim_matches('/').split('/').collect();
    match (method.as_str(), parts.as_slice()) {
        ("GET", ["zones"]) => said(json!([{ "id": "z", "name": "a.test", "status": "active", "account": { "id": "acc", "name": "Acc" } }])),
        ("GET", ["accounts"]) => said(json!([{ "id": "acc", "name": "Acc" }])),
        ("GET", ["zones", "z", "dns_records"]) => said(fake.records.iter().filter(|r| q.get("name").is_none_or(|n| r["name"] == n.as_str())).cloned().collect()),
        ("POST", ["zones", "z", "dns_records"]) => {
            fake.made += 1;
            let mut r = body;
            r["id"] = json!(format!("r{}", fake.made));
            fake.records.push(r.clone());
            said(r)
        }
        ("PATCH", ["zones", "z", "dns_records", id]) => {
            let Some(r) = fake.records.iter_mut().find(|r| r["id"] == *id) else { return StatusCode::NOT_FOUND.into_response() };
            for (k, v) in body.as_object().unwrap() {
                r[k] = v.clone();
            }
            said(r.clone())
        }
        ("DELETE", ["zones", "z", "dns_records", id]) => {
            let before = fake.records.len();
            fake.records.retain(|r| r["id"] != *id);
            if fake.records.len() == before {
                return (StatusCode::NOT_FOUND, Json(json!({ "success": false, "errors": [{ "message": "Record does not exist." }] }))).into_response();
            }
            said(json!({ "id": id }))
        }
        ("POST", ["accounts", "acc", "cfd_tunnel"]) => said(json!({ "id": "cf-tunnel", "token": "not-a-real-token" })),
        ("GET", ["accounts", "acc", "cfd_tunnel", _]) => {
            said(json!({ "id": "cf-tunnel", "status": "healthy", "connections": [{ "colo_name": "ams01" }, { "colo_name": "ams01" }, { "colo_name": "fra02" }] }))
        }
        ("PUT", ["accounts", "acc", "cfd_tunnel", _, "configurations"]) => {
            fake.routes = body["config"]["ingress"].clone();
            said(json!({}))
        }
        ("DELETE", ["accounts", "acc", "cfd_tunnel", rest @ ..]) => {
            fake.deleted.push(rest.join("/"));
            said(json!({}))
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Serves the copy, and DNS answers that name one address for everything.
async fn start() -> Shared {
    let fake = Shared::default();
    let app = Router::new()
        .route(
            "/dns",
            get(async |Query(q): Query<HashMap<String, String>>| Json(if q["type"] == "A" { json!({ "Answer": [{ "type": 1, "data": "203.0.113.5" }] }) } else { json!({}) })),
        )
        .route("/{*rest}", any(async |s: State<Shared>, m: Method, u: Uri, q: Query<HashMap<String, String>>, _: Path<String>, b: String| cloudflare(s, m, u, q, b).await))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // Only the tests here read these, one after another.
    unsafe {
        std::env::set_var("SERVE_CLOUDFLARE_API", &base);
        std::env::set_var("SERVE_DNS_QUERY_URL", format!("{base}/dns"));
    }
    fake
}

async fn rules(fake: &Shared) {
    let c = Client::new(Kind::Cloudflare, "t".into());
    let zone = Zone { id: "z".into(), name: "a.test".into(), active: true, account: Some(("acc".into(), "Acc".into())) };
    assert_eq!(c.zone_of("*.x.A.test").await.unwrap(), Some(zone.clone()));
    assert_eq!(c.zone_of("xa.test").await.unwrap(), None);
    let all = |f: &Shared| {
        f.lock().unwrap().records.iter().map(|r| format!("{} {} {}", r["type"].as_str().unwrap(), r["name"].as_str().unwrap(), r["content"].as_str().unwrap())).collect::<Vec<_>>()
    };
    // Made once, then changed.
    let first = c.point(&zone, "w.a.test", "1.1.1.1", true, MARK).await.unwrap().unwrap();
    assert!(first.proxied);
    let second = c.point(&zone, "w.a.test", "2.2.2.2", false, MARK).await.unwrap().unwrap();
    assert_eq!((second.id == first.id, second.proxied, all(fake)), (true, false, vec!["A w.a.test 2.2.2.2".into()]));
    // Someone else's is never touched.
    fake.lock().unwrap().records.push(json!({ "id": "own", "type": "A", "name": "own.a.test", "content": "9.9.9.9", "comment": null, "proxied": false }));
    assert!(c.point(&zone, "own.a.test", "1.1.1.1", false, MARK).await.unwrap_err().to_string().contains("already has a A record (9.9.9.9)"));
    assert!(c.point_at_tunnel(&zone, "own.a.test", "t", MARK).await.is_err());
    assert_eq!(c.point(&zone, "own.a.test", "9.9.9.9", false, MARK).await.unwrap(), None);
    // A move follows whoever's record leads to the old server.
    assert_eq!(c.move_to(&zone, "own.a.test", "9.9.9.9", "3.3.3.3", MARK).await.unwrap(), Moved::Changed(None));
    assert_eq!(c.move_to(&zone, "own.a.test", "9.9.9.9", "4.4.4.4", MARK).await.unwrap(), Moved::Untouched);
    assert!(matches!(c.move_to(&zone, "new.a.test", "1.1.1.1", "4.4.4.4", MARK).await.unwrap(), Moved::Created(_)));
    // A tunnel takes the place of Serve's own record.
    c.point_at_tunnel(&zone, "w.a.test", "cf", MARK).await.unwrap();
    assert_eq!(all(fake), ["A own.a.test 3.3.3.3", "A new.a.test 4.4.4.4", "CNAME w.a.test cf.cfargotunnel.com"]);
    let list = |ips: &[&str]| ips.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    c.point_at_all(&zone, "db.a.test", &list(&["5.5.5.5", "6.6.6.6"]), "db").await.unwrap();
    c.point_at_all(&zone, "db.a.test", &list(&["6.6.6.6", "7.7.7.7"]), "db").await.unwrap();
    assert_eq!(all(fake)[3..], ["A db.a.test 6.6.6.6", "A db.a.test 7.7.7.7"]);
    c.remove(&zone, "r999").await.unwrap();
    fake.lock().unwrap().records.clear();
}

#[tokio::test]
#[ignore = "needs a server and a database"]
async fn tunnels_and_certificates() {
    let fake = start().await;
    rules(&fake).await;

    let app = Arc::new(App::for_tests(&std::env::var("DATABASE_URL").unwrap()));
    let m = crate::proxy::live::far_server(&app).await;
    for query in [
        "insert into cloudflare_credential (id, organization_id, secret) values ('c', 'o', $1)",
        "insert into cloudflare_account (id, organization_id, name, credential_id) values ('acc', 'o', $1, 'c')",
    ] {
        sqlx::query(query).bind(app.cipher.encrypt("token")).execute(&app.db).await.unwrap();
    }
    sqlx::query("update domain set wants_tunnel = true where hostname = 'a.test'").execute(&app.db).await.unwrap();
    sqlx::query("update server set public_ip = '203.0.113.5' where id = 'far'").execute(&app.db).await.unwrap();
    proxy::sync_server(&app, "far").await.unwrap();

    let t = tunnels::create(&app, "o", "acc", "far").await.unwrap();
    assert_eq!(tunnels::create(&app, "o", "acc", "far").await.unwrap().id, t.id);
    let there = async || docker::found(m.docker.inspect_container(&t.container(), None).await).unwrap();
    assert!(there().await.is_some());
    let back = tunnels::reattach(&app, &t, false, None).await.unwrap();
    assert_eq!(back.reconnected, ["a.test"], "{:?}", back.failed);
    assert_eq!(fake.lock().unwrap().records[0]["content"], "cf-tunnel.cfargotunnel.com");
    assert_eq!(fake.lock().unwrap().routes, json!([{ "hostname": "a.test", "service": "http://serve-proxy:80" }, { "service": "http_status:404" }]));
    assert_eq!(tunnels::refresh(&app, &t).await.unwrap(), "healthy");
    let message: String = sqlx::query_scalar("select status_message from cloudflare_tunnel").fetch_one(&app.db).await.unwrap();
    assert_eq!(message, "Connected through ams01, fra02");
    // The proxy believes visitors' addresses from the tunnel's network only.
    let real = m.read_text(&m.path("proxy/sites/custom/00-real-ip.conf")).await.unwrap();
    assert!(real.contains("real_ip_header CF-Connecting-IP"), "{real}");
    // nginx lets its old workers go a moment after a reload.
    tokio::time::sleep(Duration::from_millis(800)).await;
    // Past the tunnel nobody reaches a name that wants it.
    let direct = crate::common::net::builder().build().unwrap().get("http://127.0.0.1:12280/").header("host", "a.test").send().await.unwrap();
    assert_eq!(direct.status(), 403);
    docker::remove_now(&m.docker, &t.container()).await.unwrap();
    tunnels::connect_all(&app, &t).await.unwrap();
    assert!(there().await.is_some());
    tunnels::delete(&app, &t.id).await.unwrap();
    assert!(there().await.is_none());
    assert_eq!(fake.lock().unwrap().deleted, ["cf-tunnel/connections", "cf-tunnel"]);

    // A certificate by HTTP: no account has b.test.
    let place = pebble(&m).await;
    unsafe { std::env::set_var("SERVE_ACME_SERVER", place) };
    sqlx::query("insert into setting (key, value) values ('acmeEmail', '\"me@example.org\"')").execute(&app.db).await.unwrap();
    sqlx::query("insert into domain (id, service_id, hostname) values ('b.test', 'web', 'b.test')").execute(&app.db).await.unwrap();
    proxy::sync_service(&app, "web", None).await.unwrap();
    let id = certificates::ensure_for(&app, "b.test", "o", false).await.unwrap().unwrap();
    certificates::issue(&app, &id).await.unwrap();
    let c = certificates::Certificate::find(&app, &id).await.unwrap().unwrap();
    assert_eq!((c.status.as_str(), c.last_error.as_deref(), c.provider.as_str()), ("active", None, "letsencrypt-http"), "{}", c.logs);
    assert!(c.expires_at.is_some() && c.logs.contains("Certificate valid until"), "{}", c.logs);
    assert_eq!(certificates::ensure_for(&app, "b.test", "o", false).await.unwrap().as_ref(), Some(&id));
    let (cert, key) = certificates::files(&app, &c).await.unwrap();
    assert!(cert.starts_with("-----BEGIN CERTIFICATE") && key.contains("PRIVATE KEY"));
    // The proxy answers with it.
    let web =
        crate::common::net::builder().danger_accept_invalid_certs(true).resolve("b.test", "127.0.0.1:12243".parse().unwrap()).timeout(Duration::from_secs(5)).build().unwrap();
    let answer = web.get("https://b.test:12243/").send().await.unwrap();
    assert_eq!(answer.status(), 200);

    // One that cannot work fails before the authority is asked.
    sqlx::query("update server set public_ip = '198.51.100.1' where id = 'far'").execute(&app.db).await.unwrap();
    let failed = certificates::request(&app, "o", "far", "x", &["c.test".into()], "letsencrypt-http", None, 1).await.unwrap();
    assert!(certificates::issue(&app, &failed).await.unwrap_err().to_string().contains("c.test points to 203.0.113.5, not to far (198.51.100.1)"));
    let c = certificates::Certificate::find(&app, &failed).await.unwrap().unwrap();
    assert_eq!(c.status, "failed");
    certificates::retire(&app, &id).await.unwrap();
    assert!(certificates::Certificate::find(&app, &id).await.unwrap().is_some(), "it is in use");
    sqlx::query("delete from domain").execute(&app.db).await.unwrap();
    certificates::retire(&app, &id).await.unwrap();
    assert!(certificates::Certificate::find(&app, &id).await.unwrap().is_none());
    assert_eq!(dns::status(&app, "z.test", Some("203.0.113.5"), dns::Expected::default()).await["status"], "ok");
    docker::remove_now(&m.docker, "pebble").await.unwrap();
}

/// Starts a test authority on the server that finds b.test at the proxy: the address of its directory.
async fn pebble(m: &crate::machine::Machine) -> String {
    let address = async |name: &str, network: &str| {
        let info = m.docker.inspect_container(name, None).await.unwrap();
        info.network_settings.unwrap().networks.unwrap()[network].ip_address.clone().unwrap()
    };
    let config = json!({ "pebble": {
        "listenAddress": "0.0.0.0:14000", "managementListenAddress": "0.0.0.0:15000", "certificate": "test/certs/localhost/cert.pem", "privateKey": "test/certs/localhost/key.pem",
        "httpPort": 80, "tlsPort": 443, "ocspResponderURL": "", "externalAccountBindingRequired": false,
    } });
    m.write("/tmp/pebble/config.json", config.to_string(), None).await.unwrap();
    docker::remove_now(&m.docker, "pebble").await.unwrap();
    docker::need_image(&m.docker, "ghcr.io/letsencrypt/pebble:latest").await.unwrap();
    let body = ContainerCreateBody {
        image: Some("ghcr.io/letsencrypt/pebble:latest".into()),
        cmd: Some(vec!["-config".into(), "/config/config.json".into()]),
        env: Some(vec!["PEBBLE_VA_NOSLEEP=1".into(), "PEBBLE_WFE_NONCEREJECT=0".into()]),
        host_config: Some(HostConfig {
            binds: Some(vec!["/tmp/pebble:/config:ro".into()]),
            extra_hosts: Some(vec![format!("b.test:{}", address(&m.proxy_container(), &m.network()).await)]),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    let options = bollard::query_parameters::CreateContainerOptionsBuilder::default().name("pebble").build();
    m.docker.create_container(Some(options), body).await.unwrap();
    docker::join(&m.docker, "pebble", &m.network()).await.unwrap();
    m.docker.start_container("pebble", None).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    format!("https://{}:14000/dir", address("pebble", "bridge").await)
}
