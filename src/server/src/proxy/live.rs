//! The proxies on a real server, with a real app behind them. Needs `tests/host.sh up <folder>` and an empty,
//! migrated database: `DATABASE_URL=… SERVE_TEST_SSH=root@127.0.0.1:12222 SERVE_TEST_KEY=<folder>/key
//! cargo test proxy::live -- --ignored`.

use std::{sync::Arc, time::Duration};

use bollard::{
    models::{ContainerCreateBody, HostConfig},
    query_parameters::CreateContainerOptionsBuilder,
};
use reqwest::{StatusCode, redirect::Policy};
use serde_json::{Value, json};

use super::*;
use crate::{App, docker, machine::Machine};

/// Asks the server's proxy for a page of a site: (code, body, headers).
async fn ask(host: &str, path: &str, headers: &[(&str, &str)]) -> (StatusCode, String, reqwest::header::HeaderMap) {
    let client = crate::common::net::builder().redirect(Policy::none()).timeout(Duration::from_secs(5)).build().unwrap();
    // Traefik reads its files a moment after they are written.
    for i in 0.. {
        let mut ask = client.get(format!("http://127.0.0.1:12280{path}")).header("host", host);
        for (k, v) in headers {
            ask = ask.header(*k, *v);
        }
        match ask.send().await {
            Ok(r) => {
                let (status, headers) = (r.status(), r.headers().clone());
                return (status, r.text().await.unwrap(), headers);
            }
            Err(_) if i < 20 => tokio::time::sleep(Duration::from_millis(250)).await,
            Err(e) => panic!("{host}{path}: {e:?}"),
        }
    }
    unreachable!()
}

async fn run(app: &App, query: &'static str, value: Value) {
    sqlx::query(query).bind(value).execute(&app.db).await.unwrap();
}

async fn app_container(m: &Machine, name: &str, deployment: &str) {
    let image = "traefik/whoami:v1.10";
    if !docker::image_exists(&m.docker, image).await.unwrap() {
        docker::pull(&m.docker, image, None, None, None).await.unwrap();
    }
    docker::remove_now(&m.docker, name).await.unwrap();
    let labels = [("serve.managed", "true"), ("serve.service", "web"), ("serve.deployment", deployment), ("serve.kind", "app")];
    let body = ContainerCreateBody {
        image: Some(image.into()),
        labels: Some(labels.map(|(k, v)| (k.to_owned(), v.to_owned())).into()),
        host_config: Some(HostConfig { network_mode: Some("serve-env-e1".into()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    m.docker.create_container(Some(CreateContainerOptionsBuilder::default().name(name).build()), body).await.unwrap();
    m.docker.start_container(name, None).await.unwrap();
}

/// Makes the proxy again with another mark of its settings. Gives its id.
async fn of_another_version(m: &Machine) -> Option<String> {
    let old = render::container(m).await.unwrap().unwrap();
    let config = old.config.unwrap();
    let mut labels = config.labels.unwrap();
    labels.insert("serve.proxy-spec".into(), "of another version".into());
    let body = ContainerCreateBody {
        image: config.image,
        cmd: config.cmd,
        env: config.env,
        labels: Some(labels),
        exposed_ports: config.exposed_ports,
        host_config: old.host_config,
        ..ContainerCreateBody::default()
    };
    docker::remove_now(&m.docker, "serve-proxy").await.unwrap();
    let made = m.docker.create_container(Some(CreateContainerOptionsBuilder::default().name("serve-proxy").build()), body).await.unwrap();
    docker::join(&m.docker, "serve-proxy", "serve-env-e1").await.unwrap();
    m.docker.start_container("serve-proxy", None).await.unwrap();
    Some(made.id)
}

/// The throwaway server with an app `web` that has three names, saved in the database.
pub async fn far_server(app: &App) -> Arc<Machine> {
    let place = std::env::var("SERVE_TEST_SSH").unwrap();
    let (_, address) = place.split_once('@').unwrap();
    let (host, port) = address.rsplit_once(':').unwrap();
    let key = std::fs::read_to_string(std::env::var("SERVE_TEST_KEY").unwrap()).unwrap();
    for query in [
        "insert into organization (id, name, slug) values ('o', 'O', 'o')",
        "insert into project (id, organization_id, name) values ('p', 'o', 'P')",
        "insert into environment (id, project_id, name) values ('e1', 'p', 'production')",
    ] {
        sqlx::query(query).execute(&app.db).await.unwrap();
    }
    sqlx::query("insert into private_key (id, name, public_key, private_key, fingerprint) values ('k', 'k', 'x', $1, 'x')")
        .bind(app.cipher.encrypt(&key))
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("insert into server (id, name, host, port, username, private_key_id, status, data_dir) values ('far', 'far', $1, $2, 'root', 'k', 'ready', '/data/serve')")
        .bind(host)
        .bind(port.parse::<i32>().unwrap())
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "insert into service (id, project_id, environment_id, server_id, name, slug, type, status, runtime, webhook_secret, source)
         values ('web', 'p', 'e1', 'far', 'web', 'web', 'app', 'running', '{\"port\": 80, \"volumes\": [], \"ports\": []}', 'x', '{\"type\": \"image\", \"image\": \"x\"}')",
    )
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query("insert into deployment (id, service_id, trigger, status) values ('d1', 'web', 'manual', 'success')").execute(&app.db).await.unwrap();
    sqlx::query("update service set current_deployment_id = 'd1'").execute(&app.db).await.unwrap();
    for (id, name, to) in [("a", "a.test", None), ("b", "www.a.test", None), ("c", "old.test", Some("https://new.test/x/"))] {
        sqlx::query("insert into domain (id, service_id, hostname, https, force_https, redirect_to) values ($1, 'web', $2, false, false, $3)")
            .bind(id)
            .bind(name)
            .bind(to)
            .execute(&app.db)
            .await
            .unwrap();
    }
    let m = app.machine("far").await.unwrap();
    docker::create_network(&m.docker, bollard::models::NetworkCreateRequest { name: "serve-env-e1".into(), ..Default::default() }, docker::environment_subnet).await.unwrap();
    app_container(&m, "web-1", "d1").await;
    m
}

#[tokio::test]
#[ignore = "needs a server and a database"]
async fn every_proxy() {
    let app = App::for_tests(&std::env::var("DATABASE_URL").unwrap());
    let m = far_server(&app).await;

    for kind in ["nginx", "caddy", "traefik"] {
        // Traefik's word for "for good", when someone only reads.
        let moved = if kind == "traefik" { 301 } else { 308 };
        sqlx::query("update server set proxy_kind = $1 where id = 'far'").bind(kind).execute(&app.db).await.unwrap();
        run(&app, "update service set proxy = $1", Value::Null).await;
        sync_server(&app, "far").await.unwrap_or_else(|e| panic!("{kind}: {e:#}"));
        assert!(apply::wait_healthy(&m, Kind::read(kind), Duration::from_secs(20)).await, "{kind} is not healthy");
        tokio::time::sleep(Duration::from_millis(800)).await;

        let (status, body, _) = ask("a.test", "/hello?x=1", &[]).await;
        assert!(status == 200 && body.contains("GET /hello?x=1") && body.contains("Host: a.test") && body.to_lowercase().contains("x-forwarded-for: "), "{kind}: {status} {body}");
        let (status, body, _) = ask("nobody.test", "/", &[]).await;
        assert!(status == 404 && body.contains("Nothing is deployed here"), "{kind}: {status} {body}");
        let (status, _, headers) = ask("old.test", "/p?q=1", &[]).await;
        assert_eq!((status.as_u16(), headers["location"].to_str().unwrap()), (moved, "https://new.test/x/p?q=1"), "{kind}");

        // The site's own settings.
        let hash = |cost| bcrypt::hash("secret", cost).unwrap();
        let options = json!({
            "wwwRedirect": "to-apex", "securityHeaders": true, "headers": [{ "name": "X-Own", "value": "1" }], "corsOrigins": ["https://ok.test"],
            "redirects": [{ "from": "/from", "to": "/to" }],
            "basicAuth": { "username": "u", "passwordHash": "$apr1$abcdefgh$x5H.nQHHzXSo.w7vHh93B1", "bcryptHash": hash(4) },
        });
        run(&app, "update service set proxy = $1", options).await;
        sync_service(&app, "web", None).await.unwrap_or_else(|e| panic!("{kind}: {e:#}"));
        tokio::time::sleep(Duration::from_millis(800)).await;
        let (status, _, headers) = ask("www.a.test", "/w", &[]).await;
        assert_eq!((status.as_u16(), headers["location"].to_str().unwrap()), (moved, "http://a.test/w"), "{kind}");
        assert_eq!(ask("a.test", "/", &[]).await.0, 401, "{kind}");
        let (status, _, headers) = ask("a.test", "/from", &[]).await;
        assert!(status == moved && headers["location"].to_str().unwrap().ends_with("/to"), "{kind}: {status} {headers:?}");

        // Without a password again, to see the rest.
        let options = json!({ "securityHeaders": true, "headers": [{ "name": "X-Own", "value": "1" }], "corsOrigins": ["https://ok.test"], "maxBodySize": "1m" });
        run(&app, "update service set proxy = $1", options).await;
        sync_service(&app, "web", None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let (status, _, headers) = ask("a.test", "/", &[("origin", "https://ok.test")]).await;
        assert!(status == 200 && headers["x-own"] == "1" && headers["x-content-type-options"] == "nosniff", "{kind}: {status} {headers:?}");
        assert_eq!(headers["access-control-allow-origin"], "https://ok.test", "{kind}");

        // Maintenance: the page for all, the app for those on the list.
        run(&app, "update service set maintenance = $1", json!({ "enabled": true, "title": "Back <soon>", "message": "", "retryAfterMinutes": 5, "allow": [] })).await;
        sync_service(&app, "web", None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let (status, body, headers) = ask("a.test", "/", &[]).await;
        assert!(status == 503 && body.contains("Back &lt;soon&gt;") && headers["retry-after"] == "300", "{kind}: {status} {body}");
        run(&app, "update service set maintenance = $1", json!({ "enabled": true, "title": "", "message": "", "allow": ["0.0.0.0/0"] })).await;
        sync_service(&app, "web", None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(ask("a.test", "/", &[]).await.0, 200, "{kind}");
        run(&app, "update service set maintenance = $1", Value::Null).await;

        // A site that is wrong is refused, and the one before goes on.
        let wrong = json!({ "nginx": "server { nonsense; }", "caddy": "http://a.test {\n\tnonsense\n}", "traefik": "http:\n  routers:\n    x:\n      rule: Nonsense(`a`)\n      service: nope\n" });
        run(&app, "update service set proxy_custom = $1", wrong).await;
        let refused = sync_service(&app, "web", None).await.unwrap_err();
        assert!(refused.downcast_ref::<apply::Refused>().is_some(), "{kind}: {refused:#}");
        run(&app, "update service set proxy_custom = $1", Value::Null).await;
        assert_eq!(ask("a.test", "/", &[]).await.0, 200, "{kind} after a wrong site");
        sync_service(&app, "web", None).await.unwrap();

        // So are settings of the proxy itself.
        if kind != "traefik" {
            let extension = if kind == "nginx" { "conf" } else { "caddy" };
            let wrong = json!({ kind: { "files": [{ "name": format!("bad.{extension}"), "content": "nonsense {" }] } });
            assert!(change_settings(&app, "far", "proxy_config", Some(&wrong)).await.is_err(), "{kind}");
            let saved: Value = sqlx::query_scalar("select proxy_config from server where id = 'far'").fetch_one(&app.db).await.unwrap();
            assert_eq!(saved, json!({}));
            assert_eq!(ask("a.test", "/", &[]).await.0, 200, "{kind} after wrong settings");
        }

        // Stopped apps show the page; so does a stopped proxy show nothing.
        sqlx::query("update service set status = 'stopped'").execute(&app.db).await.unwrap();
        sync_service(&app, "web", None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let (status, body, _) = ask("a.test", "/", &[("accept", "text/html")]).await;
        assert!(status.is_server_error() && body.contains("This app is not running"), "{kind}: {status} {body}");
        sqlx::query("update service set status = 'running'").execute(&app.db).await.unwrap();
        sync_service(&app, "web", None).await.unwrap();
        set_stopped(&app, "far", true).await.unwrap();
        assert!(reqwest::get("http://127.0.0.1:12280/").await.is_err(), "{kind}");
        ensure(&app, &m).await.unwrap();
        assert!(reqwest::get("http://127.0.0.1:12280/").await.is_err(), "{kind} started on its own");
        set_stopped(&app, "far", false).await.unwrap();
        assert_eq!(ask("a.test", "/", &[]).await.0, 200, "{kind} after it was stopped");

        // Nothing changes when nothing changed.
        let began = render::container(&m).await.unwrap().unwrap().id;
        sync_server(&app, "far").await.unwrap();
        assert_eq!(render::container(&m).await.unwrap().unwrap().id, began, "{kind} was made again for nothing");

        // Nor when another version of Serve made it, which counted its settings in another way.
        let theirs = of_another_version(&m).await;
        sync_server(&app, "far").await.unwrap();
        assert_eq!(render::container(&m).await.unwrap().unwrap().id, theirs, "{kind} was made again after an update");
    }

    // A port of the machine in a file of one's own.
    sqlx::query("update server set proxy_kind = 'nginx' where id = 'far'").execute(&app.db).await.unwrap();
    m.run("(while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\nfrom the machine' | nc -l -s 127.0.0.1 -p 3900; done) >/dev/null 2>&1 &").await.unwrap();
    let own =
        json!({ "nginx": { "files": [{ "name": "mine.conf", "content": "server { listen 80; server_name mine.test; location / { proxy_pass http://127.0.0.1:3900; } }" }] } });
    change_settings(&app, "far", "proxy_config", Some(&own)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(ask("mine.test", "/", &[]).await.1, "from the machine");

    // A port someone else has.
    docker::remove_now(&m.docker, "serve-proxy").await.unwrap();
    m.run("(while true; do nc -l -p 80; done) >/dev/null 2>&1 &").await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let busy = ensure(&app, &m).await.unwrap_err();
    assert!(explain(&busy).starts_with("Port 80 is already used on far"), "{busy:#}");
    m.run("pkill -f 'nc -l'").await.unwrap();

    remove_service(&app, "web", &["far".into()]).await.unwrap();
    assert!(!m.list(&m.path("proxy/sites")).await.unwrap().iter().any(|f| f.starts_with("svc-")));
}
