//! Backups of real databases. Run it like `deploy::live`: `cargo test backups::live -- --ignored`.

use serde_json::{Value, json};

use super::{Backup, import, restore::contents, take::take, verify::verify};
use crate::{
    Shared,
    common::ids::new_id,
    deploy::{
        Cancel,
        live::{app, change, database, far, good, service, set, within},
    },
};

async fn print(app: &Shared, id: &str) {
    let log: Option<Option<String>> = sqlx::query_scalar("select log from backup where id = $1").bind(id).fetch_optional(&app.db).await.unwrap();
    println!("---- {id}\n{}", log.flatten().unwrap_or_default());
}

async fn load(app: &Shared, id: &str) -> Backup {
    Backup::load(&app.db, id).await.unwrap().unwrap()
}

/// Backs up a service, or a part of a stack.
async fn backed_up(app: &Shared, service: &str, target: Option<&str>, databases: Value) -> String {
    let id = new_id();
    sqlx::query("insert into backup (id, service_id, target, databases) values ($1, $2, $3, $4)")
        .bind(&id)
        .bind(service)
        .bind(target)
        .bind(Some(databases).filter(|d| !d.is_null()))
        .execute(&app.db)
        .await
        .unwrap();
    let done = take(app, &Cancel::default(), &id, None, &Value::Null).await;
    print(app, &id).await;
    done.unwrap();
    let b = load(app, &id).await;
    assert!(b.status == "success" && b.file().is_some_and(|f| f.exists()) && b.checksum.is_some());
    id
}

/// Restores through the job, with a safety backup that stays.
async fn put_back(app: &Shared, id: &str, more: Value) -> anyhow::Result<()> {
    let done = import::import(app, &Cancel::default(), id, &more).await;
    print(app, id).await;
    done
}

/// A file someone uploaded.
async fn uploaded(app: &Shared, service: &str, name: &str, text: &str) -> String {
    let file = super::file_of(service, name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, text).unwrap();
    let id = new_id();
    sqlx::query("insert into backup (id, service_id, trigger, status, filename) values ($1, $2, 'import', 'running', $3)")
        .bind(&id)
        .bind(service)
        .bind(name)
        .execute(&app.db)
        .await
        .unwrap();
    id
}

async fn proven(app: &Shared, id: &str, wanted: &str) {
    let done = verify(app, &Cancel::default(), id).await;
    print(app, id).await;
    done.unwrap();
    let said: String = sqlx::query_scalar("select verify_detail from backup where id = $1 and verify_status = 'passed'").bind(id).fetch_one(&app.db).await.unwrap();
    assert_eq!(said, wanted);
}

async fn count(app: &Shared, wanted: i64, of: &str) {
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from backup where {of}"))).fetch_one(&app.db).await.unwrap();
    assert_eq!(n, wanted, "{of}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn postgres() {
    let app = app();
    let m = far(&app).await;
    database(&app, "bpg", "postgres", "17-alpine", json!({ "backupRetention": 2, "backupVerify": true })).await;
    good(&app, "bpg").await;
    let on = |db: &str, q: &str| format!("PGPASSWORD=pass-word_123 psql -qAt -U app -d '{db}' -c \"{q}\"");
    within(&m, "bpg", &on("app", "create table t as select generate_series(1, 1000) as n"), "").await;
    within(&m, "bpg", &on("app", "create table u (x int primary key); insert into u values (1)"), "").await;

    // The main database.
    let main = backed_up(&app, "bpg", None, Value::Null).await;
    assert!(load(&app, &main).await.filename.unwrap().ends_with(".dump"));
    let held = contents(&app, &Cancel::default(), &main, None).await.unwrap();
    assert_eq!((held.databases[0].label.as_str(), &held.databases[0].tables), ("app", &vec!["public.t".to_owned(), "public.u".to_owned()]));
    proven(&app, &main, "2 tables").await;
    within(&m, "bpg", &on("app", "delete from t; delete from u; create table later (x int)"), "").await;
    within(&m, "bpg", &on("app", "create database gone"), "").await;

    // One table: the rest stays as it is.
    put_back(&app, &main, json!({ "tables": ["public.u"] })).await.unwrap();
    within(&m, "bpg", &on("app", "select (select count(*) from t), (select count(*) from u), (select count(*) from later)"), "0|1|0").await;
    // All of it: what came later is gone.
    put_back(&app, &main, json!({ "backupFirst": true })).await.unwrap();
    within(&m, "bpg", &on("app", "select (select count(*) from t), to_regclass('later') is null"), "1000|t").await;
    within(&m, "bpg", &on("postgres", "select count(*) from pg_database where datname in ('gone', 'serve_restore') or datname like 'serve_restore%'"), "0").await;
    count(&app, 1, "trigger = 'pre-import'").await;
    // Beside it, under another name.
    put_back(&app, &main, json!({ "databases": [""], "renames": { "": "second one".replace(' ', "_") } })).await.unwrap();
    within(&m, "bpg", &on("second_one", "select count(*) from t"), "1000").await;

    // Every database with its users, encrypted.
    let phrase = app.cipher.encrypt("a passphrase");
    change(&app, "bpg", json!({ "backupPassphrase": phrase, "backupUsers": true, "backupDatabases": ["*", "!skipped"], "backupLowPriority": true })).await;
    within(&m, "bpg", &on("app", "create role joe login password 'joe-secret'; grant select on t to joe"), "").await;
    within(&m, "bpg", &on("app", "create database skipped"), "").await;
    let every = backed_up(&app, "bpg", None, Value::Null).await;
    let b = load(&app, &every).await;
    assert!(b.filename.unwrap().ends_with(".sql.gz.enc") && b.databases.unwrap() == json!(["app", "postgres", "second_one"]));
    within(&m, "bpg", &on("app", "drop table t; drop owned by joe; drop role joe"), "").await;
    change(&app, "bpg", json!({ "backupPassphrase": app.cipher.encrypt("another") })).await;
    let why = put_back(&app, &every, json!({ "users": true })).await.unwrap_err().to_string();
    assert!(why.contains("encrypted with another passphrase"), "{why}");
    put_back(&app, &every, json!({ "users": true, "passphrase": phrase })).await.unwrap();
    within(&m, "bpg", "PGPASSWORD=joe-secret psql -qAt -h 127.0.0.1 -U joe -d app -c 'select count(*) from t'", "1000").await;
    within(&m, "bpg", &on("postgres", "select count(*) from pg_database where datname = 'skipped'"), "0").await;
    change(&app, "bpg", json!({ "backupPassphrase": null, "backupDatabases": null, "backupUsers": false })).await;

    // A file with a mistake in it: everything is put back.
    let broken = uploaded(&app, "bpg", "broken.sql", "-- PostgreSQL database dump\nCREATE TABLE public.fresh (x int);\nSELECT nothing_like_this();\n").await;
    let why = put_back(&app, &broken, json!({})).await.unwrap_err().to_string();
    assert!(why.contains("nothing_like_this"), "{why}");
    within(&m, "bpg", &on("app", "select (select count(*) from t), to_regclass('fresh') is null"), "1000|t").await;
    // One of another engine changes nothing, and neither does a damaged one.
    let other = uploaded(&app, "bpg", "other.sql", "-- MySQL dump 10.13\nCREATE TABLE `x` (id int);\n").await;
    assert!(put_back(&app, &other, json!({})).await.unwrap_err().to_string().contains("This is a MySQL or MariaDB dump"));
    std::fs::write(load(&app, &main).await.file().unwrap(), b"PGDMP damaged").unwrap();
    assert!(put_back(&app, &main, json!({})).await.unwrap_err().to_string().contains("damaged"));
    within(&m, "bpg", &on("app", "select count(*) from t"), "1000").await;
    // Into a chosen database.
    let plain = uploaded(&app, "bpg", "plain.sql", "-- PostgreSQL database dump\nCREATE TABLE public.fresh (x int);\nCOPY public.fresh (x) FROM stdin;\n7\n\\.\n").await;
    put_back(&app, &plain, json!({ "intoDatabase": "third" })).await.unwrap();
    within(&m, "bpg", &on("third", "select sum(x) from fresh"), "7").await;

    // Only the newest two of a kind stay; what was imported stays too.
    for _ in 0..3 {
        backed_up(&app, "bpg", None, Value::Null).await;
    }
    count(&app, 2, "trigger = 'manual' and status = 'success' and databases is null and verify_status is null").await;
    count(&app, 1, "verify_status = 'passed'").await;
    count(&app, 1, "status = 'success' and filename = 'plain.sql'").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn mysql() {
    let app = app();
    let m = far(&app).await;
    for (id, kind, version) in [("bmy", "mysql", "8.4"), ("bma", "mariadb", "11")] {
        database(&app, id, kind, version, json!({ "backupUsers": true, "backupDatabases": ["*"] })).await;
        good(&app, id).await;
        let sql = |q: &str| format!("MYSQL_PWD=pass-word_123 {kind} -uroot -N -e \"{q}\"");
        within(
            &m,
            id,
            &sql("create table app.t (n int primary key); insert into app.t values (1), (2); create table app.u (n int); create database shop; create table shop.o (n int)"),
            "",
        )
        .await;
        within(&m, id, &sql("create user 'joe'@'%' identified by 'joe-secret'; grant select on shop.* to 'joe'@'%'"), "").await;
        let every = backed_up(&app, id, None, Value::Null).await;
        let held = contents(&app, &Cancel::default(), &every, None).await.unwrap();
        assert_eq!(held.databases.iter().map(|d| (d.name.as_str(), d.tables.len())).collect::<Vec<_>>(), [("app", 2), ("shop", 1)]);
        proven(&app, &every, "3 tables").await;
        within(&m, id, &sql("drop user 'joe'@'%'; drop database shop; delete from app.t; create database later"), "").await;
        put_back(&app, &every, json!({ "tables": ["t"], "databases": ["app"] })).await.unwrap();
        within(&m, id, &sql("select count(*) from app.t"), "2").await;
        put_back(&app, &every, json!({ "users": true })).await.unwrap();
        within(&m, id, &format!("MYSQL_PWD=joe-secret {kind} -h 127.0.0.1 -ujoe -N -e 'select count(*) from shop.o'"), "0").await;
        within(
            &m,
            id,
            &format!(
                "MYSQL_PWD=pass-word_123 {kind} -h 127.0.0.1 -uapp -N -e \"select sum(n) from app.t; select count(*) from information_schema.schemata where schema_name = 'later'\""
            ),
            "3\n0",
        )
        .await;
        // A dump of a whole server elsewhere, without its users.
        let dump = "-- MySQL dump 10.13\n-- Current Database: `mysql`\nCREATE DATABASE `mysql`;\nUSE `mysql`;\nCREATE TABLE `user` (`x` int);\n-- Current Database: `first`\nCREATE DATABASE `first`;\nUSE `first`;\nCREATE TABLE `a` (`n` int);\nINSERT INTO `a` VALUES (5);\nCREATE DEFINER=`nobody`@`%` VIEW `v` AS select n from a;\n";
        let import = uploaded(&app, id, "whole.sql", dump).await;
        put_back(&app, &import, json!({})).await.unwrap();
        within(&m, id, &format!("MYSQL_PWD=pass-word_123 {kind} -h 127.0.0.1 -uapp -N -e 'select n from first.v'"), "5").await;
        let main: String = sqlx::query_scalar("select database->>'database' from service where id = $1").bind(id).fetch_one(&app.db).await.unwrap();
        assert_eq!(main, "first");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn mongodb() {
    let app = app();
    let m = far(&app).await;
    database(&app, "bmo", "mongodb", "8", json!({})).await;
    good(&app, "bmo").await;
    let js = |q: &str| format!("mongosh --quiet -u app -p pass-word_123 --authenticationDatabase admin app --eval '{q}'");
    let shop = "db.getSiblingDB(\"shop\")";
    within(&m, "bmo", &js(&format!("db.t.insertMany([{{n:1}},{{n:2}}]); {shop}.o.insertOne({{n:5}}); db.getSiblingDB(\"admin\").createUser({{user:\"joe\",pwd:\"joe-secret\",roles:[{{role:\"read\",db:\"shop\"}}]}}).ok")), "1").await;
    let all = backed_up(&app, "bmo", None, Value::Null).await;
    proven(&app, &all, "2 collections").await;
    let some = backed_up(&app, "bmo", None, json!(["shop"])).await;
    let wreck = js(&format!("db.t.drop(); {shop}.o.drop(); db.getSiblingDB(\"admin\").dropUser(\"joe\").ok"));
    within(&m, "bmo", &wreck, "1").await;
    put_back(&app, &all, json!({ "users": true })).await.unwrap();
    let joe = "mongosh --quiet -u joe -p joe-secret --authenticationDatabase admin shop --eval 'db.o.countDocuments()'";
    within(&m, "bmo", joe, "1").await;
    within(&m, "bmo", &js("db.t.countDocuments()"), "2").await;
    within(&m, "bmo", &wreck, "1").await;
    put_back(&app, &some, json!({ "users": true, "databases": ["shop"], "renames": { "shop": "copy" } })).await.unwrap();
    within(&m, "bmo", &js("db.getSiblingDB(\"copy\").o.countDocuments()"), "1").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn key_values() {
    let app = app();
    let m = far(&app).await;
    for (id, kind, version) in [("bre", "redis", "8-alpine"), ("bva", "valkey", "9-alpine")] {
        database(&app, id, kind, version, json!({})).await;
        good(&app, id).await;
        let cli = |q: &str| format!("REDISCLI_AUTH=pass-word_123 {kind}-cli {q}");
        within(&m, id, &cli("SET a one"), "OK").await;
        let b = backed_up(&app, id, None, Value::Null).await;
        proven(&app, &b, "1 keys").await;
        within(&m, id, &cli("SET a two"), "OK").await;
        put_back(&app, &b, json!({})).await.unwrap();
        within(&m, id, &cli("GET a"), "one").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn clickhouse() {
    let app = app();
    let m = far(&app).await;
    database(&app, "bch", "clickhouse", "25.8", json!({ "backupDatabases": ["*"] })).await;
    good(&app, "bch").await;
    let sql = |q: &str| format!("clickhouse-client --user app --password pass-word_123 --multiquery -q \"{q}\"");
    within(&m, "bch", &sql("create table app.t (n Int32) engine = MergeTree order by n; insert into app.t values (1), (2); create database shop; create table shop.o (n Int32) engine = MergeTree order by n"), "").await;
    let b = backed_up(&app, "bch", None, Value::Null).await;
    proven(&app, &b, "2 tables").await;
    within(&m, "bch", &sql("drop table app.t; drop database shop; create database later"), "").await;
    put_back(&app, &b, json!({})).await.unwrap();
    within(&m, "bch", &sql("select sum(n) from app.t; select count() from shop.o; select count() from system.databases where name = 'later'"), "3\n0\n0").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn influxdb() {
    let app = app();
    let m = far(&app).await;
    database(&app, "bin", "influxdb", "2-alpine", json!({ "token": app.cipher.encrypt("a-token-123") })).await;
    good(&app, "bin").await;
    let influx = |q: &str| format!("INFLUX_TOKEN=a-token-123 influx {q}");
    within(&m, "bin", &influx("bucket create -n more --org main --hide-headers >/dev/null && echo ok"), "ok").await;
    let b = backed_up(&app, "bin", None, Value::Null).await;
    proven(&app, &b, "2 buckets").await;
    within(&m, "bin", &influx("bucket delete -n more --org main >/dev/null && echo ok"), "ok").await;
    put_back(&app, &b, json!({})).await.unwrap();
    within(&m, "bin", &influx("bucket list --org main --hide-headers | grep -c more"), "1").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn stacks() {
    let app = app();
    let m = far(&app).await;
    let file = "services:\n  db:\n    image: postgres:17-alpine\n    environment: { POSTGRES_PASSWORD: inner, POSTGRES_USER: me }\n    volumes: [data:/var/lib/postgresql/data]\n  cache:\n    image: redis:8-alpine\n    command: redis-server --requirepass quiet\n  files:\n    image: alpine:3.22.6\n    command: sleep 1000\n    init: true\n    volumes: [stuff:/stuff]\nvolumes: { data: {}, stuff: {} }\n";
    service(&app, "bst", "compose", Value::Null, json!({ "volumes": [], "ports": [] })).await;
    set(&app, "bst", "compose", json!({ "content": file })).await;
    good(&app, "bst").await;
    let names: Vec<(String, String)> = crate::docker::of_service(&m.docker, "bst", false)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (c.labels.unwrap()["com.docker.compose.service"].clone(), c.names.unwrap()[0].trim_start_matches('/').to_owned()))
        .collect();
    let name = |of: &str| names.iter().find(|(s, _)| s == of).unwrap().1.clone();
    let mounted = super::volumes::of_service(&m, "bst").await.unwrap();
    let stuff = mounted.iter().find(|v| v.source.ends_with("stuff")).unwrap();
    assert!(mounted.len() >= 2 && stuff.containers == ["files"], "{mounted:?}");
    let volume = format!("volume:{}", stuff.source);
    set(&app, "bst", "compose_backups", json!({ "db:db": { "retention": 1 }, "db:cache": {}, &volume: { "passphrase": app.cipher.encrypt("x") } })).await;

    let sql = |q: &str| format!("psql -qAt -U me -c \"{q}\"");
    within(&m, &name("db"), &sql("select 1"), "1").await;
    within(&m, &name("db"), &sql("create table t as select 1 as n"), "").await;
    within(&m, &name("files"), "echo one > /stuff/a; mkdir /stuff/.hidden; echo x > '/stuff/.hidden/b c'", "").await;
    within(&m, &name("cache"), "redis-cli -a quiet --no-auth-warning set k v", "OK").await;
    let db = backed_up(&app, "bst", Some("db:db"), Value::Null).await;
    let cache = backed_up(&app, "bst", Some("db:cache"), Value::Null).await;
    let files = backed_up(&app, "bst", Some(&volume), Value::Null).await;
    within(&m, &name("db"), &sql("drop table t"), "").await;
    within(&m, &name("cache"), "redis-cli -a quiet --no-auth-warning del k", "1").await;
    within(&m, &name("files"), "rm -rf /stuff/.hidden; echo two > /stuff/a; echo new > /stuff/new", "").await;
    put_back(&app, &db, json!({})).await.unwrap();
    within(&m, &name("db"), &sql("select n from t"), "1").await;
    put_back(&app, &cache, json!({})).await.unwrap();
    within(&m, &name("cache"), "redis-cli -a quiet --no-auth-warning get k", "v").await;
    put_back(&app, &files, json!({})).await.unwrap();
    within(&m, &name("files"), "ls -A /stuff; cat /stuff/a '/stuff/.hidden/b c'", ".hidden\na\none\nx").await;
    assert_eq!(load(&app, &files).await.restore_stopped, None);
    // Something that is no packed folder changes nothing.
    std::fs::write(load(&app, &db).await.file().unwrap(), b"x").unwrap();
    assert!(put_back(&app, &db, json!({})).await.is_err());
    within(&m, &name("db"), &sql("select n from t"), "1").await;
}
