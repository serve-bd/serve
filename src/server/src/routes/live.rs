//! Shells, files, logs and pages on a real server. Needs what `proxy::live` needs.

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use tower::ServiceExt;

use crate::{App, Shared, docker, proxy};

struct Site {
    router: Router,
    cookie: String,
}

impl Site {
    async fn new(app: &Shared) -> Self {
        for query in [
            "insert into \"user\" (id, name, email) values ('u', 'U', 'u@example.test')",
            "insert into member (id, organization_id, user_id, role) values ('m', 'o', 'u', 'owner')",
            "insert into session (id, token, user_id, expires_at, active_organization_id) values ('s', 'tok', 'u', now() + interval '1 day', 'o')",
            "insert into setting (key, value) values ('rootOrganizationId', '\"o\"') on conflict (key) do update set value = excluded.value",
        ] {
            sqlx::query(query).execute(&app.db).await.unwrap();
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(app.auth_secret.as_bytes()).unwrap();
        mac.update(b"tok");
        let signed = crate::common::net::component(&format!("tok.{}", STANDARD.encode(mac.finalize().into_bytes())));
        Self { router: super::routes(app.clone()).with_state(app.clone()), cookie: format!("better-auth.session_token={signed}") }
    }

    async fn ask(&self, method: &str, path: &str, body: impl Into<Body>) -> axum::response::Response {
        let req = Request::builder().method(method).uri(path).header(header::COOKIE, &self.cookie).header(header::CONTENT_TYPE, "application/json").body(body.into()).unwrap();
        self.router.clone().oneshot(req).await.unwrap()
    }

    async fn text(&self, method: &str, path: &str, body: impl Into<Body>) -> (StatusCode, String) {
        let res = self.ask(method, path, body).await;
        let status = res.status();
        (status, String::from_utf8_lossy(&to_bytes(res.into_body(), usize::MAX).await.unwrap()).into_owned())
    }

    async fn json(&self, method: &str, path: &str, body: &Value) -> Value {
        let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
        let (status, text) = self.text(method, path, body).await;
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Reads a stream until it has a text.
    async fn until(&self, path: &str, wanted: &str) -> String {
        let res = self.ask("GET", path, Body::empty()).await;
        assert_eq!(res.status(), 200, "{path}");
        let (mut all, mut parts) = (String::new(), res.into_body().into_data_stream());
        let read = async {
            while let Some(Ok(p)) = parts.next().await {
                all += &String::from_utf8_lossy(&p);
                let plain: String =
                    all.lines().filter_map(|l| l.strip_prefix("data: ")).filter_map(|d| STANDARD.decode(d).ok()).map(|d| String::from_utf8_lossy(&d).into_owned()).collect();
                if all.contains(wanted) || plain.contains(wanted) {
                    return true;
                }
            }
            false
        };
        let found = tokio::time::timeout(Duration::from_secs(20), read).await;
        assert!(found == Ok(true), "{path} never said {wanted}: {all}");
        all
    }
}

#[tokio::test]
#[ignore = "needs a server and a database"]
async fn whole() {
    let app = Arc::new(App::for_tests(&std::env::var("DATABASE_URL").unwrap()));
    let m = proxy::live::far_server(&app).await;
    let site = Site::new(&app).await;
    // An app with a shell, a volume and some output.
    sqlx::query(
        "insert into service (id, project_id, environment_id, server_id, name, slug, type, status, runtime, webhook_secret, source)
         values ('box', 'p', 'e1', 'far', 'box', 'box', 'app', 'running', '{\"volumes\": [], \"ports\": []}', 'x', '{\"type\": \"image\", \"image\": \"x\"}')",
    )
    .execute(&app.db)
    .await
    .unwrap();
    docker::remove_now(&m.docker, "box-aaaaaa-1").await.unwrap();
    let command =
        "echo first; echo bad >&2; mkdir -p /data/sub; echo hello > /data/a.txt; ln -sf /data/a.txt /data/link; i=0; while true; do i=$((i+1)); echo tick $i; sleep 1; done";
    let out = m
        .run(&format!(
            "docker run -d --name box-aaaaaa-1 -l serve.managed=true -l serve.service=box -l serve.kind=app -v boxdata:/data -e SECRET=x alpine:3.22.6 sh -c {}",
            crate::machine::sh(command)
        ))
        .await
        .unwrap();
    assert_eq!(out.code, 0, "{}", out.stderr);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let none = Value::Null;

    // Pages.
    let live = site.json("GET", "/api/services/box/live", &none).await;
    assert_eq!((&live["containers"][0]["name"], &live["containers"][0]["state"]), (&json!("box-aaaaaa-1"), &json!("running")));
    let id = live["containers"][0]["id"].as_str().unwrap();
    let c = site.json("GET", &format!("/api/services/box/containers/{id}"), &none).await;
    assert!(c["envKeys"].as_array().unwrap().contains(&json!("SECRET")) && c["resources"]["memory"].as_u64().unwrap() > 0 && c["mounts"][0]["source"] == "boxdata", "{c}");
    assert_eq!(site.text("GET", "/api/services/web/containers/".to_owned().as_str().trim_end_matches('/'), "").await.0, 404);
    assert_eq!(site.text("GET", &format!("/api/services/web/containers/{id}"), "").await.0, 404);
    let ports = site.json("GET", "/api/app/domains/web", &none).await;
    assert_eq!((&ports["listening"][""][0]["port"], ports["proxyState"].as_str().is_some()), (&json!(80), true), "{ports}");
    for part in ["health", "overview", "resources", "hostname", "usage", "disk", "mesh", "tailscale"] {
        let v = site.json("GET", &format!("/api/app/server/far/{part}"), &none).await;
        assert!(part == "tailscale" || !v.is_null(), "{part}: {v}");
        if part == "usage" {
            assert!(v["volumes"]["count"].as_u64().unwrap() > 0 && v["images"]["size"].as_u64().unwrap() > 0 && v["failed"] == json!([]), "{v}");
        }
        if part == "overview" {
            assert!(v["host"]["docker"].is_string() && v["host"]["upSince"].is_string() && v["health"]["reachable"] == true, "{v}");
        }
    }
    let stats = site.json("GET", "/api/servers/far/resources/stats", &none).await;
    assert!(stats["stats"].as_object().unwrap().values().any(|s| s["memory"].as_u64().unwrap() > 0), "{stats}");
    assert!(site.json("GET", "/api/servers/far/metrics", &none).await["now"]["memory"]["total"].as_u64().unwrap() > 0);
    let storage = site.json("GET", "/api/app/storage/box", &none).await;
    assert_eq!((&storage[0]["key"], &storage[0]["detail"]), (&json!("volume:boxdata"), &json!("/data")));

    // Logs, with both streams and each line once.
    let logs = site.until("/api/services/box/logs", "tick 4").await;
    assert!(logs.contains("\"m\":\"first\"") && logs.contains("\"e\":true,") | logs.contains("\"e\":true}") && logs.matches("\"m\":\"tick 1\"").count() == 1, "{logs}");
    let last = logs.rsplit("\"t\":\"").next().unwrap().split('"').next().unwrap();
    let again = site.until(&format!("/api/services/box/logs?resume=1&since={id}:{last}"), "tick").await;
    assert!(!again.contains("first") && !again.contains(last), "{again}");
    site.until("/api/services/nope/logs", "no longer exists").await;

    // Commands.
    let targets = site.json("GET", "/api/services/box/exec", &none).await;
    assert_eq!(targets["targets"][0]["key"], "box-aaaaaa-1");
    let (_, text) = site.text("POST", "/api/services/box/exec", json!({ "command": "echo one; echo two >&2; exit 3" }).to_string()).await;
    assert!(text.contains("one\n") && text.contains("two\n") && text.ends_with("\n\u{0}3"), "{text:?}");
    // One that nobody waits for is stopped.
    drop(site.ask("POST", "/api/services/box/exec", json!({ "command": "sleep 4321" }).to_string()).await.into_body().into_data_stream().next());
    let res = site.ask("POST", "/api/services/box/exec", json!({ "command": "echo x; sleep 4322" }).to_string()).await;
    let mut parts = res.into_body().into_data_stream();
    parts.next().await.unwrap().unwrap();
    drop(parts);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (_, text) = site.text("POST", "/api/services/box/exec", json!({ "command": "ps" }).to_string()).await;
    assert!(!text.contains("sleep 4322") && !text.contains("sleep 4321"), "{text}");

    // A terminal in a container, one in an image without a shell, and one on the server.
    for (at, type_, wanted) in
        [("services/box", "echo $((40+2))x; stty size\n", "42x"), ("services/web", "ls -d whoami; echo $((40+2))x\n", "42x"), ("servers/far", "echo $((40+2))x\n", "42x")]
    {
        let open = site.json("POST", &format!("/api/{at}/terminal"), &json!({ "cols": 101, "rows": 31 })).await;
        let path = format!("/api/{at}/terminal/{}", open["id"].as_str().unwrap());
        assert_eq!(site.text("POST", &path, json!({ "type": "resize", "cols": 111, "rows": 41 }).to_string()).await.0, 204);
        assert_eq!(site.text("POST", &path, json!({ "type": "input", "data": type_ }).to_string()).await.0, 204);
        let all = site.until(&path, wanted).await;
        if at == "services/box" {
            site.until(&path, "41 111").await;
            // What came before is there again for a page that connects again.
            assert!(all.contains("id: "));
            assert!(site.until(&format!("{path}?since=1"), wanted).await.contains("id: 2"));
        }
        assert_eq!(site.text("DELETE", &path, "").await.0, 204);
        assert_eq!(site.text("GET", &path, "").await.0, 404, "{at}");
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(docker::of_kind(&m.docker, "debug-shell").await.unwrap().len(), 0);

    // Files of a container and of the server.
    for (at, dir) in [("services/box", "/data"), ("servers/far", "/var/lib/docker/volumes/boxdata/_data")] {
        let path = |op: &str, p: &str| format!("/api/{at}/files?op={op}&path={dir}{p}");
        let list = site.json("GET", &path("list", ""), &none).await;
        let names: Vec<&str> = list["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["sub", "a.txt", "link"], "{list}");
        let read = site.json("GET", &path("read", "/a.txt"), &none).await;
        assert_eq!(read["content"], "hello\n");
        let place = format!("/api/{at}/files");
        let change = |v: Value| site.text("POST", &place, v.to_string());
        let (status, text) = change(json!({ "op": "save", "path": format!("{dir}/a.txt"), "content": "hello\n", "hash": read["hash"] })).await;
        assert_eq!(status, 200, "{text}");
        // Someone else's change is not written over.
        assert_eq!(change(json!({ "op": "save", "path": format!("{dir}/a.txt"), "content": "z", "hash": "0" })).await.0, 412);
        let big = vec![7u8; 3_000_000];
        let put = |more: &str| format!("/api/{at}/files?path={dir}/sub/big'%20x.bin{more}");
        let (status, text) = site.text("PUT", &put(""), big.clone()).await;
        assert_eq!(status, 200, "{text}");
        assert_eq!(site.text("PUT", &put(""), big.clone()).await.0, 409);
        assert_eq!(site.text("PUT", &put("&replace=1"), big.clone()).await.0, 200);
        let res = site.ask("GET", &format!("/api/{at}/files?op=download&path={dir}/sub/big'%20x.bin"), "").await;
        assert!(res.headers()["content-disposition"].to_str().unwrap().contains("big' x.bin") && res.headers()["content-length"] == "3000000");
        assert_eq!(to_bytes(res.into_body(), usize::MAX).await.unwrap(), big);
        let tar = to_bytes(site.ask("GET", &path("download", "/sub"), "").await.into_body(), usize::MAX).await.unwrap();
        assert!(tar.starts_with(&[0x1f, 0x8b]));
        assert_eq!(change(json!({ "op": "mkdir", "path": format!("{dir}/new") })).await.0, 200);
        assert_eq!(site.text("PUT", &format!("/api/{at}/files?path={dir}/new&extract=1"), tar).await.0, 200);
        assert_eq!(site.json("GET", &path("list", "/new/sub"), &none).await["entries"][0]["size"], 3_000_000);
        assert_eq!(change(json!({ "op": "move", "from": format!("{dir}/new"), "to": format!("{dir}/moved") })).await.0, 200);
        for gone in ["moved", "sub/big' x.bin"] {
            assert_eq!(change(json!({ "op": "delete", "path": format!("{dir}/{gone}") })).await.0, 200);
        }
        let (status, text) = site.text("GET", &path("read", "/no"), "").await;
        assert_eq!(status, 404, "{text}");
    }
    let (status, text) = site.text("GET", "/api/services/box/volumes/archive?path=/data", "").await;
    assert!(status == 200 && text.contains("hello"));
    assert_eq!(site.text("GET", "/api/services/box/volumes/archive?path=/data/../etc", "").await.0, 400);

    // The proxy's page, and requests as they come.
    proxy::ensure(&app, &m).await.unwrap();
    proxy::sync_server(&app, "far").await.unwrap();
    let page = site.json("GET", "/api/app/server/far/proxy", &none).await;
    assert!(
        page["status"]["running"] == true
            && page["test"]["ok"] == true
            && page["definition"].as_str().unwrap().contains("container_name: serve-proxy")
            && !page["files"].as_array().unwrap().is_empty(),
        "{page}"
    );
    sqlx::query("update service set request_log = '{\"enabled\": true, \"statuses\": [2, 4], \"ips\": true}' where id = 'web'").execute(&app.db).await.unwrap();
    let ask = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _ = crate::common::net::builder().build().unwrap().get("http://127.0.0.1:12280/some/path?x=1").header("host", "a.test").send().await;
        }
    };
    let seen = tokio::select! {
        seen = site.until("/api/services/web/request-log/stream", "/some/path") => seen,
        () = ask => unreachable!(),
    };
    assert!(seen.contains("event: ready") && seen.contains("\"answeredBy\":\"far") && seen.contains("\"id\":-1"), "{seen}");
    docker::remove_now(&m.docker, "box-aaaaaa-1").await.unwrap();
}

/// What changed is told to those that it concerns.
#[tokio::test]
#[ignore = "needs a server and a database"]
async fn events() {
    let app = Arc::new(App::for_tests(&std::env::var("DATABASE_URL").unwrap()));
    for query in ["insert into organization (id, name, slug) values ('o', 'O', 'o')", "insert into project (id, organization_id, name) values ('p', 'o', 'P')"] {
        sqlx::query(query).execute(&app.db).await.unwrap();
    }
    let site = Site::new(&app).await;
    let change = async {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            for (org, project) in [("x", "nope"), ("o", "yes")] {
                let e = json!({ "t": "service", "op": "UPDATE", "org": org, "project": project, "service": "s" });
                sqlx::query("select pg_notify('serve_events', $1)").bind(e.to_string()).execute(&app.db).await.unwrap();
            }
        }
    };
    let seen = tokio::select! {
        seen = site.until("/api/events", "\"project\":\"yes\"") => seen,
        () = change => unreachable!(),
    };
    assert!(seen.contains("event: change") && !seen.contains("nope"), "{seen}");
}
