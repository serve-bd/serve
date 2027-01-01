//! Setting up a real server, a new key for it, and one that connects out. Needs what `proxy::live` needs, the metrics
//! agent in src/agent/dist, and that the throwaway server reaches this machine.

use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use sqlx::types::Json;

use super::{join, join::Token, keys, relay, rotate, setup, updates};
use crate::{App, Shared, machine::Row, monitoring::agent, proxy::live::far_server};

async fn agent_of(app: &App, id: &str) -> Value {
    sqlx::query_scalar::<_, Option<Value>>("select agent from server where id = $1").bind(id).fetch_one(&app.db).await.unwrap().unwrap_or_default()
}

async fn save_key(app: &App, id: &str, pair: &keys::Pair, rotation: Option<Value>) {
    sqlx::query("insert into private_key (id, name, public_key, private_key, fingerprint, rotation) values ($1, $1, $2, $3, $4, $5)")
        .bind(id)
        .bind(&pair.public)
        .bind(app.cipher.encrypt(&pair.private))
        .bind(&pair.fingerprint)
        .bind(rotation)
        .execute(&app.db)
        .await
        .unwrap();
}

async fn count(app: &App, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&app.db).await.unwrap()
}

#[tokio::test]
#[ignore = "needs a server and a database"]
async fn whole_life() {
    let app: Shared = Arc::new(App::for_tests(&std::env::var("DATABASE_URL").unwrap()));
    far_server(&app).await;
    sqlx::query("update server set metrics_enabled = true").execute(&app.db).await.unwrap();
    setup::run(&app, "far", false).await.unwrap();
    let (log, info, status): (String, Json<Value>, String) = sqlx::query_as("select setup_log, info, status from server where id = 'far'").fetch_one(&app.db).await.unwrap();
    println!("{log}");
    assert!(status == "ready" && log.contains("Pinned host key") && log.contains("Metrics agent running") && log.contains("==> Server is ready"));
    assert!(info["cpus"].is_i64() && info["memory"].is_i64() && info["dockerId"].is_string() && !info["docker"].as_str().unwrap().is_empty());
    assert!(setup::probe(&app, "far").await.unwrap());

    // The agent cannot reach a dashboard: what it has is collected, once.
    let m = app.machine("far").await.unwrap();
    for _ in 0..40 {
        agent::drain(&app, &m).await.unwrap();
        if count(&app, "select count(*) from metric").await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let a = agent_of(&app, "far").await;
    assert!(agent::is_fresh(&a) && a["via"] == "ssh" && a["snapshot"]["memory"]["total"].as_f64().unwrap() > 0.0, "{a}");
    assert!(agent::ensure(&app, &m, &|_| {}).await.unwrap());
    assert_eq!(agent_of(&app, "far").await["installedAt"], a["installedAt"], "it was made again");

    // One that reaches it pushes.
    let server = axum::serve(
        tokio::net::TcpListener::bind("0.0.0.0:17800").await.unwrap(),
        super::routes::routes().with_state(app.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    );
    tokio::spawn(async move { server.await.unwrap() });
    let env = m.docker.inspect_container("serve-agent", None).await.unwrap().config.unwrap().env.unwrap();
    let token = env.iter().find_map(|e| e.strip_prefix("SERVE_AGENT_TOKEN=")).unwrap().to_owned();
    let host = json!({ "cpu": 1.5, "cores": 2, "memTotal": 10, "memUsed": 5, "disk": 1, "diskTotal": 2, "load": [0.1], "uptime": 9 });
    let now = chrono::Utc::now().timestamp_millis();
    let used = json!([{ "id": "web", "cpu": 1, "memory": 2, "memoryLimit": 3, "rx": 4, "tx": 5 }, { "id": "other", "cpu": 1, "memory": 2, "memoryLimit": 3, "rx": 4, "tx": 5 }]);
    let batch = json!({ "boot": "b2", "version": "1", "samples": [{ "seq": 1, "t": now - 3_600_000, "host": host, "services": used }, { "seq": 2, "t": now, "host": host, "services": used }] });
    let push = async |token: &str, body: String| {
        let res = crate::common::net::builder().build().unwrap().post("http://127.0.0.1:17800/api/agent/metrics").bearer_auth(token).body(body).send().await.unwrap();
        (res.status().as_u16(), res.json::<Value>().await.unwrap_or_default())
    };
    let before = count(&app, "select count(*) from metric").await;
    for _ in 0..2 {
        assert_eq!(push(&token, batch.to_string()).await, (200, json!({ "ack": 2 })));
    }
    assert_eq!(count(&app, "select count(*) from metric").await - before, 4, "the machine and its one app, twice");
    assert_eq!((push("far.x", batch.to_string()).await.0, push(&token, "{}".into()).await.0, push(&token, "x".repeat(9 << 20)).await.0), (401, 400, 413));
    sqlx::query("update server set metrics_enabled = false").execute(&app.db).await.unwrap();
    assert_eq!(push(&token, batch.to_string()).await.0, 410);
    agent::remove(&app, &m).await.unwrap();
    assert!(agent_of(&app, "far").await.is_null());

    // Its packages.
    updates::check(&app, "far").await.unwrap();
    let found: Json<Value> = sqlx::query_scalar("select os_updates from server where id = 'far'").fetch_one(&app.db).await.unwrap();
    assert!(found["manager"] == "apk" && found["error"].is_null(), "{}", *found);

    // A new key, of the kind that a quantum computer does not open.
    let (old, new) = (keys::make("old", false).unwrap(), keys::make("new", true).unwrap());
    save_key(&app, "old", &old, None).await;
    let m = app.machine("far").await.unwrap();
    m.run(&format!("echo 'from=\"*\" {}' >> ~/.ssh/authorized_keys", old.public)).await.unwrap().ok().unwrap();
    sqlx::query("update server set private_key_id = 'old' where id = 'far'").execute(&app.db).await.unwrap();
    save_key(&app, "new", &new, Some(json!({ "fromId": "old", "fromPublicKey": old.public, "removeOld": true, "cleanup": [], "failed": [] }))).await;
    rotate::rotate(&app, "new").await.unwrap();
    let left: Option<Value> = sqlx::query_scalar("select rotation from private_key where id = 'new'").fetch_one(&app.db).await.unwrap();
    assert!(left.is_none(), "{left:?}");
    assert_eq!((count(&app, "select count(*) from private_key where id = 'old'").await, count(&app, "select count(*) from server where private_key_id = 'new'").await), (0, 1));
    let allowed = app.machine("far").await.unwrap().run("cat ~/.ssh/authorized_keys").await.unwrap().stdout;
    assert!(allowed.contains(&format!("from=\"*\" {}", new.public)) && !allowed.contains(&old.public));

    connects_out(&app, &new).await;
    let m = app.machine("out").await.unwrap();
    m.run(&format!("sh -c {}", crate::machine::sh(&keys::forbid(&new.public, None)))).await.ok();
    relay::stop(&app).await;
}

/// The same machine as one that Serve cannot reach by itself.
async fn connects_out(app: &Shared, key: &keys::Pair) {
    let m = app.machine("far").await.unwrap();
    m.run("apk add -q curl coreutils; rm -rf /etc/serve-tunnel").await.unwrap().ok().unwrap();
    let gateway = m.run("ip route | awk '/default/ {print $3}'").await.unwrap().stdout.trim().to_owned();
    sqlx::query("update service set server_id = 'local'").execute(&app.db).await.ok();
    sqlx::query("delete from service").execute(&app.db).await.unwrap();
    sqlx::query("delete from server where id = 'far'").execute(&app.db).await.unwrap();
    let token = Token::new();
    let tunnel = json!({ "relayPort": 42_990, "clientKey": null, "tokenHash": token.hash, "tokenExpiresAt": token.expires_at, "address": gateway, "port": join::port(), "connectedAt": null, "remote": null });
    sqlx::query("insert into server (id, name, host, port, username, private_key_id, status, data_dir, tunnel, metrics_enabled) values ('out', 'out', 'out', 22, 'root', 'new', 'pending', '/data/serve', $1, false)")
        .bind(tunnel)
        .execute(&app.db)
        .await
        .unwrap();
    relay::sync(app).await.unwrap();
    let url = format!("http://{gateway}:17800/api/servers/join/{}", token.token);
    let joined = m.run(&format!("curl -fsSL '{url}' | bash")).await.unwrap();
    assert!(joined.code == 0 && joined.stdout.contains("Connected"), "{joined:?}");
    // It works once.
    assert!(m.run(&format!("curl -fsSL '{url}' | bash")).await.unwrap().stderr.contains("expired or was used"));
    let connected = async |not: &str| {
        for _ in 0..60 {
            let at: Option<String> = sqlx::query_scalar("select tunnel->>'connectedAt' from server where id = 'out'").fetch_one(&app.db).await.unwrap();
            if let Some(at) = at.filter(|a| a != not) {
                return at;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("it did not connect");
    };
    relay::sync(app).await.unwrap();
    let first = connected("").await;
    setup::run(app, "out", false).await.unwrap();
    let row = Row::load(&app.db, "out").await.unwrap();
    assert!(row.status == "ready" && row.host_key.is_some() && count(app, "select count(*) from job where type = 'server.setup'").await == 1);
    let out = app.machine("out").await.unwrap();
    assert_eq!((out.ssh().unwrap().port, out.run("echo through").await.unwrap().stdout.as_str()), (42_990, "through\n"));
    // Sixteen megabytes, and many at once.
    assert_eq!(out.run("head -c 3000000 /dev/zero | tr '\\0' y").await.unwrap().stdout.len(), 3_000_000);
    futures_util::future::join_all((0..30).map(async |_| assert!(out.docker.version().await.is_ok()))).await;

    // No shell, no other key, no way from there into this network.
    let ssh = format!("ssh -i /etc/serve-tunnel/key -p {} -o BatchMode=yes -o StrictHostKeyChecking=no -o ConnectTimeout=5", join::port());
    for (what, command) in [
        ("a shell", format!("{ssh} serve@{gateway} id")),
        (
            "another key",
            format!("ssh-keygen -q -t ed25519 -N '' -f /tmp/other <<< y >/dev/null; {} -N -R 22:localhost:22 serve@{gateway}", ssh.replace("/etc/serve-tunnel/key", "/tmp/other")),
        ),
        ("a way in", format!("(sleep 1; echo) | {ssh} -W 127.0.0.1:5432 serve@{gateway}")),
    ] {
        let done = out.run_with(&command, crate::machine::Options { limit: Some(Duration::from_secs(10)), ..Default::default() }).await;
        // The first and the last take the place of the good connection, which then connects again.
        if let Ok(done) = done {
            assert!(done.code != 0, "{what}: {done:?}");
        }
    }
    // It comes back by itself.
    let again = connected(&first).await;
    println!("connected at {first} and again at {again}");
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(app.machine("out").await.unwrap().run("true").await.is_ok());
    assert!(setup::probe(app, "out").await.unwrap());
    let _ = key;
}
