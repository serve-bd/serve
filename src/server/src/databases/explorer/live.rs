//! The data page, the logins and the branches of real databases. Run it like `deploy::live`:
//! `cargo test explorer::live -- --ignored`.

use serde_json::{Value, json};

use super::open::Open;
use crate::{
    Shared,
    actions::Failure,
    dashboard::Service,
    databases::{
        branches::{self, Branch, Make},
        container,
        users::{Access, Users, listed},
    },
    deploy::live::{app, database, far, good, within},
    machine::Machine,
};

/// A database that runs, with its page.
struct Data {
    app: Shared,
    m: std::sync::Arc<Machine>,
    s: Service,
}

type Said = Result<Value, String>;

fn said<T>(r: Result<T, Failure>) -> Result<T, String> {
    r.map_err(|e| anyhow::Error::from(e).to_string())
}

impl Data {
    async fn start(engine: &str, version: &str) -> Self {
        let app = app();
        let m = far(&app).await;
        // Tests that run at the same time share the server.
        let id = format!("x{engine}");
        database(&app, &id, engine, version, json!({})).await;
        good(&app, &id).await;
        let s = Service::load(&app.db, &id).await.unwrap().unwrap();
        Self { app, m, s }
    }

    fn open(&self) -> Open<'_> {
        Open::new(&self.app, &self.s)
    }

    async fn overview(&self) -> Value {
        said(self.open().overview(None).await).unwrap()
    }

    async fn structure(&self, of: Value) -> Said {
        said(self.open().structure(&serde_json::from_value(of).unwrap()).await)
    }

    async fn rows(&self, of: Value) -> Said {
        said(self.open().rows(&serde_json::from_value(of).unwrap()).await)
    }

    async fn ask(&self, q: Value) -> Said {
        let q = serde_json::from_value(q).unwrap();
        let body = said(self.open().prepared(&q, "serve_rc_1"))?;
        let v = said(self.open().query(&body, "serve_rc_1").await)?;
        match v["error"].as_str() {
            Some(e) => Err(e.to_owned()),
            None => Ok(v["result"].clone()),
        }
    }

    async fn edit(&self, of: Value) -> Result<(), String> {
        said(self.open().edit(&serde_json::from_value(of).unwrap()).await)
    }

    async fn save(&self, of: Value) -> Result<(), String> {
        said(self.open().save(serde_json::from_value(of).unwrap()).await)
    }

    async fn ran(&self, script: &str) {
        let c = container::creds(&self.app, &self.s);
        let id = container::of(&self.m.docker, &self.s).await.unwrap();
        container::run(&self.m.docker, &id, script, "The script", &c.password, 60).await.unwrap();
    }

    async fn branch(&self, name: &str, op: &str, clean: bool) -> Option<Branch> {
        let id = match branches::Branch::all_of(&self.app, &self.s.id).await.unwrap().into_iter().find(|b| b.name == name) {
            Some(b) => b.id,
            None => branches::create(&self.app, &self.s, name, Make { clean, ..Make::default() }).await.unwrap().id,
        };
        branches::work(&self.app, &json!({ "branchId": id, "op": op })).await.unwrap();
        let b = Branch::find(&self.app, &id).await.unwrap();
        let why: Option<Option<String>> = sqlx::query_scalar("select error from database_branch where id = $1").bind(&id).fetch_optional(&self.app.db).await.unwrap();
        assert_eq!(why.flatten(), None);
        b
    }
}

fn cells(rows: &Value) -> String {
    rows["rows"].to_string()
}

/// What the SQL engines have in common: `quote` writes a name.
async fn tables(d: &Data, of: Value) {
    let page = |more: Value| {
        let mut all = of.clone();
        more.as_object().unwrap().iter().for_each(|(k, v)| all[k] = v.clone());
        all
    };
    let q = |sql: &str, read_only: bool| json!({ "database": "app", "query": sql, "readOnly": read_only });
    let v = d.overview().await;
    assert!(v["tables"].as_array().unwrap().iter().any(|t| t["name"] == "people" && t["kind"] != "view"), "{v}");
    assert!(v["databases"].as_array().unwrap().iter().any(|t| t["name"] == "app"), "{v}");
    let s = d.structure(of.clone()).await.unwrap();
    assert_eq!((s["columns"][0]["name"].as_str(), s["columns"][0]["primaryKey"].as_bool()), (Some("id"), Some(true)), "{s}");
    assert!(d.structure(page(json!({ "table": "nope" }))).await.unwrap_err().contains("There is no table named nope"));

    let all = d.rows(page(json!({ "order": ["id"] }))).await.unwrap();
    assert_eq!((all["total"].as_i64(), all["rows"].as_array().unwrap().len()), (Some(120), 50), "{all}");
    assert_eq!(all["rows"][1][1], "it's \"two\"\n\\ é", "{all}");
    assert_eq!(all["rows"][2][1], Value::Null, "{all}");
    let last = d.rows(page(json!({ "page": 2, "order": ["id"] }))).await.unwrap();
    assert_eq!(last["rows"].as_array().unwrap().len(), 20, "{last}");
    let first = |v: Said| v.unwrap()["rows"][0][0].clone();
    assert_eq!(first(d.rows(page(json!({ "sort": { "column": "id", "desc": true } }))).await), "120");
    for (op, value, total) in [("eq", "it's \"two\"\n\\ é", 1), ("contains", "S \"TWO", 1), ("null", "", 1), ("notnull", "", 119), ("ne", "p5", 118)] {
        let found = d.rows(page(json!({ "filter": { "column": "name", "op": op, "value": value } }))).await.unwrap();
        assert_eq!(found["total"], total, "{op}: {found}");
    }
    let found = d.rows(page(json!({ "filter": { "column": "id", "op": "gt", "value": "118" } }))).await.unwrap();
    assert_eq!(found["total"], 2);

    let one = d.ask(q("select id, name from people where id = 1", true)).await.unwrap();
    assert_eq!((one["columns"].to_string(), cells(&one)), (r#"["id","name"]"#.into(), r#"[["1","p1"]]"#.into()), "{one}");
    assert!(d.ask(q("select nothing from people", true)).await.unwrap_err().contains("nothing"));
    assert!(d.ask(q("delete from people where id = 1", true)).await.is_err());
    assert_eq!(d.rows(of.clone()).await.unwrap()["total"], 120);
}

/// Changing rows, where they have keys.
async fn edits(d: &Data, of: Value) {
    let with = |more: Value| {
        let mut all = of.clone();
        more.as_object().unwrap().iter().for_each(|(k, v)| all[k] = v.clone());
        all
    };
    let id = |n: u32| json!([{ "column": "id", "value": n.to_string() }]);
    let named = async |n: u32| d.rows(with(json!({ "filter": { "column": "id", "op": "eq", "value": n.to_string() } }))).await.unwrap()["rows"][0][1].clone();
    d.edit(with(json!({ "key": id(1), "column": "name", "value": "new 'one' \\", "original": "p1" }))).await.unwrap();
    assert_eq!(named(1).await, "new 'one' \\");
    d.edit(with(json!({ "key": id(1), "column": "name", "value": null }))).await.unwrap();
    assert_eq!(named(1).await, Value::Null);
    assert!(d.edit(with(json!({ "key": id(1), "column": "name", "value": "x", "original": "p1" }))).await.unwrap_err().contains("changed or went"));
    assert!(d.edit(with(json!({ "key": id(999), "column": "name", "value": "x" }))).await.unwrap_err().contains("No row has this key"));
    assert!(d.edit(with(json!({ "key": id(1), "column": "id", "value": "x" }))).await.unwrap_err().contains("primary key"));
    assert!(d.edit(with(json!({ "key": id(1), "column": "nope", "value": "x" }))).await.unwrap_err().contains("no column named nope"));

    let changes = |stale: &str| {
        with(json!({
            "updates": [{ "key": id(4), "values": { "name": "four" }, "original": { "name": "p4" } }],
            "inserts": [{ "values": { "id": "500", "name": "added $serve$ ; --" } }],
            "deletes": [{ "key": id(6), "original": { "name": stale } }],
        }))
    };
    let why = d.save(changes("other")).await.unwrap_err();
    assert!(why.contains("deleted row 1 changed or went"), "{why}");
    assert_eq!(named(4).await, "p4");
    d.save(changes("p6")).await.unwrap();
    assert_eq!((named(4).await, named(500).await), (json!("four"), json!("added $serve$ ; --")));
    assert_eq!(d.rows(of.clone()).await.unwrap()["total"], 120);
    // One that the database refuses undoes the rest.
    let why = d.save(with(json!({ "updates": [{ "key": id(4), "values": { "name": "again" } }], "inserts": [{ "values": { "id": "500" } }] }))).await.unwrap_err();
    assert!(why.starts_with("Nothing was saved.") && why.to_lowercase().contains("duplicate"), "{why}");
    assert_eq!(named(4).await, "four");
}

/// Logins: `works` is a command that reads as this login, `writes` one that changes.
async fn logins(d: &Data, reads: impl Fn(&str, &str) -> String, writes: impl Fn(&str, &str) -> String) {
    let c = container::creds(&d.app, &d.s);
    let u = Users(&c);
    let databases = ["app".to_owned()];
    d.ran(&u.create("app_reader", "secret-word-1", Access::Read, &databases)).await;
    within(&d.m, &d.s.id, &reads("app_reader", "secret-word-1"), "120").await;
    within(&d.m, &d.s.id, &format!("{} >/dev/null 2>&1 || echo refused", writes("app_reader", "secret-word-1")), "refused").await;
    d.ran(&u.set_access("app_reader", Access::Write, &databases)).await;
    within(&d.m, &d.s.id, &format!("{} >/dev/null && echo wrote", writes("app_reader", "secret-word-1")), "wrote").await;
    d.ran(&u.set_password("app_reader", "secret-word-2")).await;
    within(&d.m, &d.s.id, &reads("app_reader", "secret-word-2"), "120").await;
    within(&d.m, &d.s.id, &format!("{} >/dev/null 2>&1 || echo refused", reads("app_reader", "secret-word-1")), "refused").await;
    let id = container::of(&d.m.docker, &d.s).await.unwrap();
    assert!(listed(&d.m.docker, &id, &c, "It").await.unwrap().users.contains(&"app_reader".to_owned()));
    d.ran(&u.remove("app_reader")).await;
    assert!(!listed(&d.m.docker, &id, &c, "It").await.unwrap().users.contains(&"app_reader".to_owned()));
}

/// A branch is a copy with a login of its own.
async fn branch(d: &Data, reads: impl Fn(&Branch, &str) -> String, writes: impl Fn(&Branch, &str) -> String) {
    let password = |b: &Branch| d.app.cipher.decrypt(&b.password).unwrap();
    let b = d.branch("try", "create", false).await.unwrap();
    assert_eq!(b.status, "ready");
    within(&d.m, &d.s.id, &reads(&b, &password(&b)), "120").await;
    within(&d.m, &d.s.id, &format!("{} >/dev/null && echo wrote", writes(&b, &password(&b))), "wrote").await;
    // Filled again from the original.
    let b = d.branch("try", "reset", false).await.unwrap();
    within(&d.m, &d.s.id, &reads(&b, &password(&b)), "120").await;
    assert!(d.branch("try", "delete", false).await.is_none());
    within(&d.m, &d.s.id, &format!("{} >/dev/null 2>&1 || echo refused", reads(&b, &password(&b))), "refused").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn postgres() {
    let d = Data::start("postgres", "17-alpine").await;
    let write = |sql: &str| json!({ "database": "app", "query": sql, "readOnly": false });
    let made = d
        .ask(write(
            "create table people (id int primary key, name text, big bigint default 9007199254740993, j jsonb default '{\"a\": 1}', raw bytea);
             insert into people (id, name) select n, 'p' || n from generate_series(1, 120) n;
             update people set name = E'it''s \"two\"\\n\\\\ é' where id = 2; update people set name = null where id = 3;
             create view seen as select 1 as x; create schema \"o'dd\"; create table \"o'dd\".\"T;b\" (x int); do $$ begin perform 1; end $$; create table empty (x int)",
        ))
        .await
        .unwrap();
    assert_eq!(made["kind"], "done");
    let of = json!({ "database": "app", "schema": "public", "table": "people" });
    tables(&d, of.clone()).await;
    assert_eq!(d.ask(write("update people set big = 1 where id < 4")).await.unwrap()["affected"], 3);
    assert_eq!(d.structure(json!({ "database": "app", "schema": "o'dd", "table": "T;b" })).await.unwrap()["columns"][0]["type"], "integer");
    assert_eq!(d.rows(json!({ "database": "app", "schema": "public", "table": "empty" })).await.unwrap()["columns"], json!(["x"]));
    // What must not get out of read only.
    for sql in [
        "commit",
        "copy people to program 'id'",
        "\\! id",
        "select pg_catalog.set_config('transaction_read_only', 'off', false); delete from people",
        "do $$ begin delete from people; end $$",
    ] {
        let _ = d.ask(json!({ "database": "app", "query": sql })).await;
    }
    assert_eq!(d.rows(of.clone()).await.unwrap()["total"], 120);
    let psql_words = d.ask(json!({ "database": "app", "query": "select ':USER' as a, 1 as b \\! id" })).await;
    assert!(psql_words.unwrap_err().contains("syntax error"));
    let long = d.ask(json!({ "database": "app", "query": "select generate_series(1, 5000) as n" })).await.unwrap();
    assert_eq!((long["rows"].as_array().unwrap().len(), long["truncated"].as_bool()), (1000, Some(true)));
    edits(&d, of).await;
    let psql = |user: &str, password: &str, db: &str, sql: &str| // The image trusts 127.0.0.1 without a password.
        format!("PGPASSWORD='{password}' psql -h $(hostname -i) -qAt -U '{user}' -d '{db}' -c \"{sql}\"");
    logins(&d, |u, p| psql(u, p, "app", "select count(*) from people"), |u, p| psql(u, p, "app", "update people set big = 2")).await;
    branch(&d, |b, p| psql(&b.username, p, &b.database, "select count(*) from people"), |b, p| psql(&b.username, p, &b.database, "delete from people")).await;
}

async fn my(engine: &str, version: &str) {
    let d = Data::start(engine, version).await;
    let write = |sql: &str| json!({ "database": "app", "query": sql, "readOnly": false });
    d.ask(write(
        "create table people (id int primary key, name varchar(200), big bigint default 9007199254740993, raw varbinary(9));
         insert into people (id, name) with recursive n as (select 1 as i union all select i + 1 from n where i < 120) select i, concat('p', i) from n;
         update people set name = 'it''s \"two\"\\n\\\\ é' where id = 2; update people set name = null where id = 3; # done
         create view seen as select 1 as x",
    ))
    .await
    .unwrap();
    let of = json!({ "database": "app", "table": "people" });
    tables(&d, of.clone()).await;
    assert_eq!(d.ask(write("update people set big = 1 where id < 4")).await.unwrap()["affected"], 3);
    for sql in ["commit", "\\! id", "set session transaction read write", "delete from people; commit"] {
        let _ = d.ask(json!({ "database": "app", "query": sql })).await;
    }
    assert_eq!(d.rows(of.clone()).await.unwrap()["total"], 120);
    edits(&d, of).await;
    let sql = |user: &str, password: &str, db: &str, sql: &str| format!("MYSQL_PWD='{password}' {engine} -h 127.0.0.1 -N -u '{user}' '{db}' -e \"{sql}\"");
    logins(&d, |u, p| sql(u, p, "app", "select count(*) from people"), |u, p| sql(u, p, "app", "update people set big = 2")).await;
    branch(&d, |b, p| sql(&b.username, p, &b.database, "select count(*) from people"), |b, p| sql(&b.username, p, &b.database, "delete from people")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn mysql() {
    my("mysql", "8.4").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn mariadb() {
    my("mariadb", "11.8").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn clickhouse() {
    let d = Data::start("clickhouse", "25.8-alpine").await;
    let write = |sql: &str| json!({ "database": "app", "query": sql, "readOnly": false });
    d.ask(write("create table people (id UInt32, name Nullable(String), big UInt64 default 9007199254740993) engine = MergeTree order by id")).await.unwrap();
    d.ask(write(
        "insert into people (id, name) select number + 1, multiIf(number = 1, 'it\\'s \"two\"\\n\\\\ é', number = 2, null, concat('p', toString(number + 1))) from numbers(120)",
    ))
    .await
    .unwrap();
    let of = json!({ "database": "app", "table": "people" });
    tables(&d, of.clone()).await;
    assert!(
        d.edit(json!({ "database": "app", "table": "people", "key": [{ "column": "id", "value": "1" }], "column": "name", "value": "x" }))
            .await
            .unwrap_err()
            .contains("ALTER TABLE")
    );
    assert_eq!(d.ask(json!({ "database": "app", "query": "select 1 as x format CSV" })).await.unwrap(), json!({ "kind": "text", "text": "1\n" }));
    let ch = |user: &str, password: &str, db: &str, sql: &str| format!("clickhouse-client -u '{user}' --password '{password}' -d '{db}' -q \"{sql}\"");
    logins(&d, |u, p| ch(u, p, "app", "select count() from people"), |u, p| ch(u, p, "app", "alter table people update name = 'x' where id = 1")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn mongodb() {
    let d = Data::start("mongodb", "8").await;
    let q = |op: &str, query: &str, read_only: bool| json!({ "database": "app", "collection": "people", "operation": op, "query": query, "readOnly": read_only, "field": "kind" });
    let list: Vec<Value> = (1..=120)
        .map(|n| json!({ "_id": n, "name": format!("p{n}"), "kind": n % 2, "at": { "$date": "2026-01-02T03:04:05Z" }, "big": { "$numberLong": "9007199254740993" } }))
        .collect();
    let made = d.ask(q("insert", &json!(list).to_string(), false)).await.unwrap();
    assert_eq!((made["affected"].as_i64(), made["message"].as_str()), (Some(120), Some("120 documents inserted")));
    let v = d.overview().await;
    assert_eq!((v["tables"][0]["name"].as_str(), v["tables"][0]["rows"].as_i64()), (Some("people"), Some(120)), "{v}");
    let of = json!({ "database": "app", "table": "people" });
    let s = d.structure(of.clone()).await.unwrap();
    assert_eq!((s["columns"][0]["name"].as_str(), s["indexes"][0]["primary"].as_bool()), (Some("_id"), Some(true)), "{s}");
    let page = d.rows(json!({ "database": "app", "table": "people", "page": 1, "mongoFilter": "{\"kind\": 1}", "mongoSort": "{\"_id\": -1}" })).await.unwrap();
    assert_eq!((page["total"].as_i64(), page["documents"].as_array().unwrap().len()), (Some(60), 10), "{page}");
    assert!(page["documents"][9].as_str().unwrap().contains("\"$numberLong\": \"9007199254740993\""));
    assert!(d.rows(json!({ "database": "app", "table": "people", "mongoFilter": "{ nope" })).await.is_err());
    assert_eq!(d.ask(q("count", "{\"kind\": 0}", true)).await.unwrap()["value"], "60");
    assert_eq!(d.ask(q("distinct", "{}", true)).await.unwrap()["documents"].as_array().unwrap().len(), 2);
    assert_eq!(d.ask(q("aggregate", "[{\"$match\": {\"_id\": 7}}]", true)).await.unwrap()["documents"].as_array().unwrap().len(), 1);
    assert!(d.ask(q("aggregate", "[{\"$out\": \"x\"}]", true)).await.unwrap_err().contains("$out"));
    assert!(d.ask(q("delete", "{}", true)).await.is_err());

    let page = d.rows(json!({ "database": "app", "table": "people", "mongoFilter": "{\"_id\": 5}" })).await.unwrap();
    let edit = |text: &str| serde_json::from_value(json!({ "database": "app", "collection": "people", "id": "5", "version": page["versions"][0], "document": text })).unwrap();
    said(d.open().replace(&edit("{\"_id\": 5, \"name\": \"five\"}")).await).unwrap();
    assert!(said(d.open().replace(&edit("{\"_id\": 5, \"name\": \"six\"}")).await).unwrap_err().contains("changed since"));
    let sh =
        |user: &str, password: &str, auth: &str, db: &str, js: &str| format!("mongosh --quiet -u '{user}' -p '{password}' --authenticationDatabase '{auth}' '{db}' --eval '{js}'");
    logins(&d, |u, p| sh(u, p, "admin", "app", "print(db.people.countDocuments())"), |u, p| sh(u, p, "admin", "app", "db.people.insertOne({x: 1}); db.people.deleteOne({x: 1})"))
        .await;
    branch(
        &d,
        |b, p| sh(&b.username, p, &b.database, &b.database, "print(db.people.countDocuments())"),
        |b, p| sh(&b.username, p, &b.database, &b.database, "db.people.deleteMany({})"),
    )
    .await;
}

async fn key_values(engine: &str, version: &str) {
    let d = Data::start(engine, version).await;
    let run = async |line: &str, read_only: bool| d.ask(json!({ "database": "", "query": line, "readOnly": read_only })).await;
    for line in [
        "set text \"it's \\xff\"",
        "set plain \"a \\\"b\\\" é\"",
        "hset map f v g w",
        "rpush list a b c",
        "sadd set m",
        "zadd rank 1.5 m",
        "xadd log 1-1 a 1",
        "expire map 5000",
        "eval \"for i = 1, 300 do redis.call('set', 'n:' .. i, i) end\" 0",
    ] {
        run(line, false).await.unwrap();
    }
    assert_eq!(d.overview().await["databases"], json!([{ "name": "0", "size": 307 }]));
    let (mut found, mut cursor) = (0, "0".to_owned());
    loop {
        let page = said(d.open().keys("0", "n:*", &cursor).await).unwrap();
        found += page["keys"].as_array().unwrap().len();
        cursor = page["cursor"].as_str().unwrap().to_owned();
        if cursor == "0" {
            break;
        }
    }
    assert_eq!(found, 300);
    let key = async |name: &str| said(d.open().key("0", name, "0").await).unwrap();
    assert_eq!(key("text").await["entries"], json!([["\"it\\x27s \\xff\""]]));
    assert_eq!(key("plain").await["entries"], json!([["a \"b\" é"]]));
    let map = key("map").await;
    assert_eq!((map["entries"].clone(), map["type"].as_str(), map["ttl"].as_i64() > Some(0)), (json!([["f", "v"], ["g", "w"]]), Some("hash"), true));
    assert_eq!(key("list").await["entries"], json!([["0", "a"], ["1", "b"], ["2", "c"]]));
    assert_eq!(key("rank").await["entries"], json!([["m", "1.5"]]));
    assert_eq!(key("log").await["entries"], json!([["1-1", "{\"a\":\"1\"}"]]));
    assert_eq!(run("get plain", true).await.unwrap()["value"], "\"a \\\"b\\\" é\"");
    assert!(run("info server", true).await.unwrap()["text"].as_str().unwrap().contains("version"));
    assert!(run("hget text x", true).await.unwrap_err().contains("WRONGTYPE"));
    assert!(run("flushall", true).await.unwrap_err().contains("not allowed"));

    let cli = |b: &Branch, p: &str, line: &str| format!("{engine}-cli --no-auth-warning -a '{p}' -n {} {line}", b.database);
    let b = d.branch("try", "create", false).await.unwrap();
    within(&d.m, &d.s.id, &cli(&b, "pass-word_123", "dbsize"), "307").await;
    within(&d.m, &d.s.id, &cli(&b, "pass-word_123", "flushdb"), "OK").await;
    let b = d.branch("try", "reset", false).await.unwrap();
    within(&d.m, &d.s.id, &cli(&b, "pass-word_123", "dbsize"), "307").await;
    assert!(d.branch("try", "delete", false).await.is_none());
    within(&d.m, &d.s.id, &cli(&b, "pass-word_123", "dbsize"), "0").await;
    within(&d.m, &d.s.id, &format!("{engine}-cli --no-auth-warning -a pass-word_123 dbsize"), "307").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn redis() {
    key_values("redis", "8-alpine").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn valkey() {
    key_values("valkey", "8-alpine").await;
}
