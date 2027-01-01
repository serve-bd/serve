//! Deploys to a real server. Run it like `proxy::live`: `cargo test deploy::live -- --ignored`.

use serde_json::{Value, json};

use super::{Cancel, run};
use crate::{App, Shared, common::ids::new_id, docker, machine::Machine, proxy};

pub struct Done {
    pub id: String,
    pub status: String,
    pub error: String,
    pub logs: String,
}

pub async fn set(app: &App, id: &str, column: &'static str, value: Value) {
    sqlx::query(sqlx::AssertSqlSafe(format!("update service set {column} = $2 where id = $1"))).bind(id).bind(value).execute(&app.db).await.unwrap();
}

/// Adds a service to the test's environment.
pub async fn service(app: &App, id: &str, kind: &str, source: Value, runtime: Value) {
    sqlx::query(
        "insert into service (id, project_id, environment_id, server_id, name, slug, type, status, runtime, webhook_secret, source) values ($1, 'p', 'e1', 'far', $1, $1, $2, 'idle', $3, 'x', $4)",
    )
    .bind(id)
    .bind(kind)
    .bind(runtime)
    .bind(source)
    .execute(&app.db)
    .await
    .unwrap();
}

pub async fn queued(app: &App, service: &str, trigger: &str, rollback_of: Option<&str>) -> String {
    let id = new_id();
    sqlx::query("insert into deployment (id, service_id, trigger, status, rollback_of) values ($1, $2, $3, 'queued', $4)")
        .bind(&id)
        .bind(service)
        .bind(trigger)
        .bind(rollback_of)
        .execute(&app.db)
        .await
        .unwrap();
    id
}

pub async fn read(app: &App, id: String) -> Done {
    let (status, error, logs): (String, Option<String>, String) =
        sqlx::query_as("select status, error, logs from deployment where id = $1").bind(&id).fetch_one(&app.db).await.unwrap();
    println!("---- {status}\n{logs}");
    Done { id, status, error: error.unwrap_or_default(), logs }
}

pub async fn deploy(app: &Shared, service: &str, rollback_of: Option<&str>) -> Done {
    let id = queued(app, service, if rollback_of.is_some() { "rollback" } else { "manual" }, rollback_of).await;
    run::run(app, &id, Cancel::default()).await.unwrap();
    read(app, id).await
}

pub async fn good(app: &Shared, service: &str) -> Done {
    let done = deploy(app, service, None).await;
    assert_eq!((done.status.as_str(), done.error.as_str()), ("success", ""), "{}", done.logs);
    done
}

pub async fn bad(app: &Shared, service: &str, why: &str) -> Done {
    let done = deploy(app, service, None).await;
    assert!(done.status == "failed" && done.error.contains(why), "{} {}\n{}", done.status, done.error, done.logs);
    done
}

/// The names and environments of a service's running containers.
pub async fn running(m: &Machine, service: &str) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for c in docker::of_service(&m.docker, service, false).await.unwrap() {
        let info = m.docker.inspect_container(&c.id.unwrap(), None).await.unwrap();
        out.push((info.name.unwrap().trim_start_matches('/').to_owned(), info.config.unwrap().env.unwrap_or_default()));
    }
    out.sort();
    out
}

/// A site behind the proxy. The proxy's old workers answer for a moment after a change.
async fn ask(host: &str) -> String {
    let client = crate::common::net::builder().pool_max_idle_per_host(0).build().unwrap();
    let mut said = String::new();
    for _ in 0..20 {
        said = client.get("http://127.0.0.1:12280/").header("host", host).send().await.unwrap().text().await.unwrap();
        if said.contains("Hostname:") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    said
}

pub async fn status(app: &App, id: &str) -> String {
    sqlx::query_scalar("select status from service where id = $1").bind(id).fetch_one(&app.db).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn apps() {
    let app: Shared = App::for_tests(&std::env::var("DATABASE_URL").unwrap()).into();
    let m = proxy::live::far_server(&app).await;
    docker::remove_now(&m.docker, "web-1").await.unwrap();
    proxy::sync_server(&app, "far").await.unwrap();

    // An image, two replicas, a variable per replica, and the site behind the proxy.
    set(&app, "web", "source", json!({ "type": "image", "image": "traefik/whoami:v1.10" })).await;
    set(&app, "web", "runtime", json!({ "port": null, "replicas": 2, "volumes": [{ "kind": "file", "source": "a.conf", "mountPath": "/a.conf", "content": "hi" }], "ports": [], "healthcheckPath": "/", "drainSeconds": 0 })).await;
    for (key, value) in [("WHO", "n${{replica.number}} of ${{replica.count}}"), ("SECRET_KEY", "very-secret-value")] {
        sqlx::query("insert into env_var (id, service_id, key, value) values ($1, 'web', $1, $2)").bind(key).bind(app.cipher.encrypt(value)).execute(&app.db).await.unwrap();
    }
    let first = good(&app, "web").await;
    assert!(first.logs.contains("Using detected port 80") && first.logs.contains("Proxy updated"));
    let now = running(&m, "web").await;
    assert!(now.len() == 2 && now[0].1.contains(&"WHO=n1 of 2".into()) && now[1].1.contains(&"WHO=n2 of 2".into()) && now[0].1.contains(&"PORT=80".into()), "{now:?}");
    let page = ask("a.test").await;
    assert!(page.contains("Hostname:"), "{page}");
    assert_eq!(status(&app, "web").await, "running");

    // The next version takes over; the logs of the old one stay.
    set(&app, "web", "runtime", json!({ "port": 80, "replicas": 1, "volumes": [], "ports": [], "command": null, "drainSeconds": 1, "postDeployCommand": "x" })).await;
    let second = good(&app, "web").await;
    assert!(second.logs.contains("Draining 2 old containers for 1s") && second.logs.contains("Warning: the post-deploy command"));
    let kept: i64 = sqlx::query_scalar("select count(*) from removed_container where service_id = 'web' and deployment_id = $1 and logs like '%Starting up on port%'")
        .bind(&first.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!((running(&m, "web").await.len(), kept), (1, 2));

    // One that fails leaves the old one running.
    set(&app, "web", "runtime", json!({ "port": 81, "replicas": 1, "volumes": [], "ports": [], "healthcheckTimeout": 10 })).await;
    bad(&app, "web", "Healthcheck timed out after 10s. Make sure the app listens on 0.0.0.0:81").await;
    set(&app, "web", "runtime", json!({ "port": 80, "replicas": 1, "volumes": [], "ports": [{ "host": 8099, "container": 80, "protocol": "tcp" }] })).await;
    bad(&app, "web", "Only services of the Root organization may use published host ports").await;
    let now = running(&m, "web").await;
    assert!(now.len() == 1 && now[0].0.starts_with(&format!("web-{}", &second.id[..6])) && status(&app, "web").await == "running", "{now:?}");

    // Back to the first version.
    set(&app, "web", "runtime", json!({ "port": 80, "replicas": 1, "volumes": [], "ports": [] })).await;
    let back = deploy(&app, "web", Some(&first.id)).await;
    assert_eq!(back.status, "success");

    // With host ports the old one stops first, and comes back when the new one fails.
    sqlx::query("insert into setting (key, value) values ('rootOrganizationId', '\"o\"')").execute(&app.db).await.unwrap();
    let ports = json!([{ "host": 8099, "container": 80, "protocol": "tcp" }]);
    set(&app, "web", "runtime", json!({ "port": 80, "replicas": 1, "volumes": [], "ports": ports })).await;
    good(&app, "web").await;
    set(&app, "web", "runtime", json!({ "port": 80, "replicas": 1, "volumes": [], "ports": ports, "entrypoint": ["/nope"] })).await;
    let failed = bad(&app, "web", "").await;
    assert!(failed.logs.contains("Restarting the previous version") && running(&m, "web").await.len() == 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn builds() {
    let app: Shared = App::for_tests(&std::env::var("DATABASE_URL").unwrap()).into();
    let m = proxy::live::far_server(&app).await;
    // Built from a Dockerfile, with a build variable, an argument and a volume the image declares.
    let file = "FROM alpine:3.22.6\nARG WORD\nARG OWN\nRUN --mount=type=cache,target=/c echo \"$WORD $OWN\" > /made && grep -q 'hello there' /made\nVOLUME /data\nCMD [\"sh\",\"-c\",\"cat /made; echo $GREETING; date >> /data/log; sleep 1000\"]\n";
    service(&app, "built", "app", json!({ "type": "dockerfile", "content": file }), json!({ "replicas": 1, "volumes": [], "ports": [], "stopTimeout": 1 })).await;
    set(&app, "built", "build", json!({ "builder": "auto", "buildArgs": [{ "key": "OWN", "value": "there" }], "noCacheOnce": true })).await;
    sqlx::query(
        "insert into env_var (id, service_id, key, value, build_time, runtime) values ('w', 'built', 'WORD', $1, true, false), ('g', 'built', 'GREETING', $2, false, true)",
    )
    .bind(app.cipher.encrypt("hello"))
    .bind(app.cipher.encrypt("${{web.SERVE_PRIVATE_DOMAIN}}"))
    .execute(&app.db)
    .await
    .unwrap();
    let made = good(&app, "built").await;
    assert!(made.logs.contains("Building without cache") && made.logs.contains("kept in volume serve-built-data"), "{}", made.logs);
    assert!(running(&m, "built").await[0].1.contains(&"GREETING=web".into()));
    let again = good(&app, "built").await;
    assert!(again.logs.contains("it keeps data in /data, which two copies must not use at once"));
    let (_, days) = docker::exec(&m.docker, &running(&m, "built").await[0].0, &["wc", "-l", "/data/log"], &[]).await.unwrap();
    assert!(days.trim().starts_with('2'), "{days}");
    set(&app, "built", "runtime", json!({ "replicas": 1, "volumes": [], "ports": [], "stopTimeout": 1, "preDeployCommand": "echo $GREETING-before; exit 3" })).await;
    let refused = bad(&app, "built", "The pre-deploy command exited with code 3. The previous version keeps running.").await;
    assert!(refused.logs.contains("web-before"));
    set(&app, "built", "source", json!({ "type": "dockerfile", "content": "FROM alpine:3.22.6\nRUN echo it-broke && exit 7" })).await;
    let broken = bad(&app, "built", "docker build exited with code 1").await;
    assert!(broken.error.contains("it-broke"), "{}", broken.error);

    // Someone stops a build.
    set(&app, "built", "source", json!({ "type": "dockerfile", "content": "FROM alpine:3.22.6\nRUN echo waiting && sleep 60" })).await;
    let id = queued(&app, "built", "manual", None).await;
    let cancel = Cancel::default();
    let work = tokio::spawn({
        let (app, id, cancel) = (app.clone(), id.clone(), cancel.clone());
        async move { run::run(&app, &id, cancel).await }
    });
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    cancel.cancel();
    work.await.unwrap().unwrap();
    let stopped = read(&app, id).await;
    assert!(stopped.status == "cancelled" && status(&app, "built").await == "running" && running(&m, "built").await.len() == 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn stacks() {
    let app: Shared = App::for_tests(&std::env::var("DATABASE_URL").unwrap()).into();
    let m = proxy::live::far_server(&app).await;
    docker::remove_now(&m.docker, "web-1").await.unwrap();
    proxy::sync_server(&app, "far").await.unwrap();
    service(&app, "st-1", "compose", Value::Null, json!({ "volumes": [], "ports": [] })).await;
    let file = |tag: &str| {
        format!(
            "services:\n  site:\n    image: traefik/whoami:{tag}\n    environment:\n      WORD: ${{WORD}}\n    depends_on:\n      job:\n        condition: service_completed_successfully\n  job:\n    image: alpine:3.22.6\n    command: ['true']\n  built:\n    build:\n      context: .\n      dockerfile_inline: |\n        FROM alpine:3.22.6\n        CMD sleep 1000\n"
        )
    };
    let compose = |tag: &str| json!({ "mode": "inline", "content": file(tag) });
    set(&app, "st-1", "compose", compose("v1.10")).await;
    sqlx::query("insert into domain (id, service_id, hostname, port, compose_service, https, force_https) values ('s', 'st-1', 'stack.test', 80, 'site', false, false)")
        .execute(&app.db)
        .await
        .unwrap();
    bad(&app, "st-1", "a variable that is not set: WORD").await;
    sqlx::query("insert into env_var (id, service_id, key, value, literal) values ('w', 'st-1', 'WORD', $1, true)")
        .bind(app.cipher.encrypt("it's $5 \"ok\""))
        .execute(&app.db)
        .await
        .unwrap();
    let first = good(&app, "st-1").await;
    let now = running(&m, "st-1").await;
    assert!(now.len() == 2 && now.iter().any(|(_, env)| env.contains(&"WORD=it's $5 \"ok\"".into())), "{now:?}");
    assert!(ask("stack.test").await.contains("Hostname:"));
    let (_, seen) = docker::exec(&m.docker, &now.iter().find(|n| n.0.contains("built")).unwrap().0, &["wget", "-qO-", "http://st-1-site/"], &[]).await.unwrap();
    assert!(seen.contains("Hostname:"), "{seen}");

    set(&app, "st-1", "compose", compose("v1.9")).await;
    good(&app, "st-1").await;
    let images = async || {
        let all = docker::of_service(&m.docker, "st-1", false).await.unwrap();
        all.into_iter().filter_map(|c| c.image).collect::<Vec<_>>().join(" ")
    };
    assert!(images().await.contains("whoami:v1.9"));
    let back = deploy(&app, "st-1", Some(&first.id)).await;
    assert!(back.status == "success" && images().await.contains(&format!("serve/compose/st-1:{}-site", first.id)), "{}", images().await);

    // Not for organizations beside Root.
    set(&app, "st-1", "compose", json!({ "mode": "inline", "content": "services:\n  a:\n    image: alpine\n    privileged: true\n", "hostAccess": true })).await;
    bad(&app, "st-1", "options only admins of the Root organization may set up").await;
    assert_eq!(status(&app, "st-1").await, "running");

    // Isolated: only the proxy reaches it.
    let mut alone = compose("v1.10");
    alone["isolated"] = json!(true);
    set(&app, "st-1", "compose", alone).await;
    good(&app, "st-1").await;
    assert!(ask("stack.test").await.contains("Hostname:"));
    let run = super::Run { app: app.clone(), log: super::log::Log::nowhere(), cancel: Cancel::default() };
    super::compose::down(&run, &m, "st-1", true).await.unwrap();
    assert!(running(&m, "st-1").await.is_empty());
}

/* Databases: one test per engine, `deploy::live::database_postgres` */

/// Makes a database with this engine and gives its password.
pub async fn database(app: &App, id: &str, kind: &str, version: &str, more: Value) {
    service(app, id, "database", Value::Null, json!({ "volumes": [], "ports": [] })).await;
    let user = if matches!(kind, "redis" | "valkey") { "default" } else { "app" };
    let mut cfg =
        json!({ "engine": kind, "version": version, "username": user, "database": "app", "password": app.cipher.encrypt("pass-word_123"), "token": app.cipher.encrypt("a-token") });
    more.as_object().unwrap().iter().for_each(|(k, v)| cfg[k] = v.clone());
    set(app, id, "database", cfg).await;
}

pub async fn change(app: &App, id: &str, patch: Value) {
    sqlx::query("update service set database = database || $2 where id = $1").bind(id).bind(patch).execute(&app.db).await.unwrap();
}

/// Runs a command in a container until it works.
pub async fn within(m: &Machine, container: &str, command: &str, wanted: &str) {
    let mut said = String::new();
    for _ in 0..60 {
        match docker::exec(&m.docker, container, &["sh", "-c", command], &[]).await {
            Ok((0, out)) if out.contains(wanted) => return,
            other => said = format!("{other:?}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let logs = docker::last_lines(&m.docker, container, 25).await.unwrap_or_default();
    panic!("{container}: {command}\n{said}\n{logs}");
}

async fn follows(app: &App, id: &str) {
    let mut last = Vec::new();
    for _ in 0..90 {
        let s = crate::dashboard::Service::load(&app.db, id).await.unwrap().unwrap();
        last = crate::databases::addons::statuses(app, &s).await.unwrap();
        if !last.is_empty() && last.iter().all(|s| s.state == "following") {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    panic!("{last:?}");
}

pub async fn far(app: &App) -> std::sync::Arc<Machine> {
    let m = proxy::live::far_server(app).await;
    sqlx::query("insert into setting (key, value) values ('rootOrganizationId', '\"o\"')").execute(&app.db).await.unwrap();
    m
}

pub fn app() -> Shared {
    App::for_tests(&std::env::var("DATABASE_URL").unwrap()).into()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn database_postgres() {
    let app = app();
    let m = far(&app).await;
    let public = json!({ "port": 15433, "domain": null });
    let more = json!({
        "tls": { "enabled": true, "mode": "require" }, "publicPort": 15432, "publicAllow": ["10.0.0.0/8"], "customConfig": "max_connections = 77", "initScripts": [{ "name": "a.sql", "content": "create table first (x int)" }],
        "pooler": { "enabled": true, "mode": "transaction", "poolSize": 5, "maxClients": 50, "public": public }, "replica": { "enabled": true, "instances": [{ "id": "1", "serverId": "far" }] },
    });
    database(&app, "pg", "postgres", "17-alpine", more).await;
    let done = good(&app, "pg").await;
    for line in ["TLS on (required for clients)", "Port 15432 accepts only 10.0.0.0/8", "Connection pooler running at pg-pooler:5432", "Read replica 1 starting"] {
        assert!(done.logs.contains(line), "{line}");
    }
    let sql = |q: &str| format!("PGPASSWORD=pass-word_123 psql -At -U app -d app -c \"{q}\"");
    within(&m, "pg", &sql("create table t as select generate_series(1, 1000) as n; select count(*) from first; show max_connections"), "0\n77").await;
    within(&m, "pg", "PGPASSWORD=pass-word_123 psql -At 'postgresql://app@pg-pooler:5432/app' -c 'select sum(n) from t'", "500500").await;
    follows(&app, "pg").await;
    within(&m, "pg-replica-1", "PGPASSWORD=pass-word_123 psql -At -h 127.0.0.1 -U app -d app -c 'select count(*) from t'", "1000").await;
    let rules = docker::exec(&m.docker, "pg", &["true"], &[]).await;
    assert!(rules.is_ok());
    assert!(m.run("iptables-nft -S SERVE-DB-ALLOW; iptables-legacy -S SERVE-DB-ALLOW").await.unwrap().stdout.contains("--ctorigdstport 15432"));

    // The next version gets a copy.
    change(&app, "pg", json!({ "version": "18-alpine" })).await;
    let done = good(&app, "pg").await;
    assert!(done.logs.contains("Upgrading the data from PostgreSQL 17 to 18") && done.logs.contains("1,000 rows"), "{}", done.logs);
    within(&m, "pg", &sql("select count(*) from t; show server_version_num"), "1000\n18").await;
    let kept: i64 = sqlx::query_scalar("select count(*) from kept_database where version = '17-alpine' and volume = 'serve-pg-data' and owned").fetch_one(&app.db).await.unwrap();
    assert_eq!(kept, 1);
    // Never back.
    change(&app, "pg", json!({ "version": "17-alpine" })).await;
    bad(&app, "pg", "PostgreSQL 17 cannot open it").await;
    within(&m, "pg", &sql("select count(*) from t"), "1000").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn database_mysql() {
    let app = app();
    let m = far(&app).await;
    database(&app, "my", "mysql", "8.4", json!({ "charset": "utf8mb4", "customConfig": "max_connections = 77", "tls": { "enabled": true } })).await;
    good(&app, "my").await;
    let sql = |q: &str| format!("MYSQL_PWD=pass-word_123 mysql -uroot -N app -e \"{q}\"");
    within(&m, "my", &sql("create table t (n int primary key); insert into t values (1), (2); select @@max_connections"), "77").await;
    change(&app, "my", json!({ "version": "9.7" })).await;
    let done = good(&app, "my").await;
    assert!(done.logs.contains("Upgrading the data from MySQL 8.4 to 9.7") && done.logs.contains("Both versions hold the same: 1 table, 2 rows"), "{}", done.logs);
    change(&app, "my", json!({ "replica": { "enabled": true, "instances": [{ "id": "1", "serverId": "far" }] } })).await;
    good(&app, "my").await;
    follows(&app, "my").await;
    within(&m, "my", &sql("insert into t values (3)"), "").await;
    within(&m, "my-replica-1", &sql("select sum(n) from t"), "6").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn database_mariadb() {
    let app = app();
    let m = far(&app).await;
    database(&app, "ma", "mariadb", "11", json!({ "replica": { "enabled": true, "primed": true, "instances": [{ "id": "1", "serverId": "far" }] } })).await;
    good(&app, "ma").await;
    let sql = |q: &str| format!("MYSQL_PWD=pass-word_123 mariadb -uroot -N app -e \"{q}\"");
    within(&m, "ma", &sql("create table t (n int primary key); insert into t values (1), (2)"), "").await;
    follows(&app, "ma").await;
    within(&m, "ma-replica-1", &sql("select sum(n) from t"), "3").await;
    change(&app, "ma", json!({ "version": "12" })).await;
    let done = good(&app, "ma").await;
    assert!(done.logs.contains("Both versions hold the same: 1 table, 2 rows") && done.logs.contains("copying it again"), "{}", done.logs);
    follows(&app, "ma").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn database_mongodb() {
    let app = app();
    let m = far(&app).await;
    database(&app, "mo", "mongodb", "7", json!({})).await;
    good(&app, "mo").await;
    let js = |q: &str| format!("mongosh --quiet -u app -p pass-word_123 --authenticationDatabase admin app --eval '{q}'");
    within(&m, "mo", &js("db.t.insertMany([{ n: 1 }, { n: 2 }]); print(db.t.countDocuments())"), "2").await;
    change(&app, "mo", json!({ "version": "8" })).await;
    let done = good(&app, "mo").await;
    assert!(done.logs.contains("Both versions hold the same: 1 collection, 2 documents"), "{}", done.logs);
    change(&app, "mo", json!({ "tls": { "enabled": true, "mode": "require" }, "replica": { "enabled": true, "primed": true, "instances": [{ "id": "1", "serverId": "far" }] } }))
        .await;
    let done = good(&app, "mo").await;
    assert!(done.logs.contains("Started the replica set"), "{}", done.logs);
    follows(&app, "mo").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn database_others() {
    let app = app();
    let m = far(&app).await;
    database(
        &app,
        "re",
        "redis",
        "8-alpine",
        json!({ "tls": { "enabled": true }, "customConfig": "maxmemory 64mb", "replica": { "enabled": true, "instances": [{ "id": "1", "serverId": "far" }] } }),
    )
    .await;
    database(&app, "va", "valkey", "9-alpine", json!({})).await;
    database(&app, "inf", "influxdb", "2.10-alpine", json!({ "username": "admin" })).await;
    database(&app, "ch", "clickhouse", "26.3-alpine", json!({ "tls": { "enabled": true }, "publicPort": 18443, "publicBind": "127.0.0.1" })).await;
    futures_util::future::join_all(["re", "va", "inf", "ch"].map(|id| {
        let app = app.clone();
        async move { good(&app, id).await }
    }))
    .await;
    let cli = "REDISCLI_AUTH=pass-word_123 redis-cli --no-auth-warning --tls --insecure";
    within(&m, "re", &format!("{cli} set a 5"), "OK").await;
    follows(&app, "re").await;
    within(&m, "re-replica-1", &format!("{cli} get a; {cli} config get maxmemory"), "67108864").await;
    within(&m, "va", "VALKEYCLI_AUTH=pass-word_123 valkey-cli --no-auth-warning ping", "PONG").await;
    within(&m, "ch", "wget -qO- --no-check-certificate https://127.0.0.1:8443/ping", "Ok").await;
    within(&m, "inf", "INFLUX_TOKEN=a-token influx bucket list --org main", "app").await;
}
