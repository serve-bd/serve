//! Run it like `deploy::live`: `cargo test databases::file_copy -- --ignored`.

use serde_json::{Value, json};

use super::{Cancel, Service, copy};
use crate::{
    Shared,
    databases::copy::copy as copied,
    deploy::live::{app, database, far, good, within},
    docker,
};

/// A database with things in it, and an empty one for its copy with a password of its own.
async fn two(app: &Shared, name: &str, (engine, version): (&str, &str), more: Value, more_of_copy: Value, sql: &str) -> (Service, Service, String) {
    let to = format!("{name}-pr1");
    database(app, name, engine, version, more).await;
    let mut own = json!({ "password": app.cipher.encrypt("other-word_9") });
    more_of_copy.as_object().unwrap().iter().for_each(|(k, v)| own[k] = v.clone());
    database(app, &to, engine, version, own).await;
    tokio::join!(good(app, name), good(app, &to));
    let m = app.machine("far").await.unwrap();
    let client = match engine {
        "postgres" => "psql -X -q -v ON_ERROR_STOP=1 -U app -d app".to_owned(),
        cli => format!("MYSQL_PWD=pass-word_123 {cli} -uroot app"),
    };
    within(&m, name, &format!("{client} <<'SQL'\n{sql}\nSQL"), "").await;
    let load = async |id: &str| Service::load(&app.db, id).await.unwrap().unwrap();
    (load(name).await, load(&to).await, to)
}

const MARIADB: (&str, &str) = ("mariadb", "12");
const SHOP: &str = "create table t (n int primary key, mail varchar(40)); insert into t values (1, 'a@x'), (2, 'b@x')";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn by_files() {
    let app = app();
    let m = far(&app).await;
    let whole = async {
        let more = json!({ "tls": { "enabled": true, "mode": "require" }, "customConfig": "slow_query_log=1\nlog_output=TABLE\nlong_query_time=0", "replica": { "enabled": false, "primed": true } });
        let sql = format!(
            "{SHOP}; create definer='app'@'%' view v as select n from t; create procedure p() select 1; create event e on schedule every 1 day do delete from t where n = 99; \
             create database `Other-1`; create table `Other-1`.secret (n int); create user 'joe'@'%' identified by 'joe'; grant all on *.* to 'joe'@'%'; analyze table t persistent for all"
        );
        let (from, to, name) = two(&app, "fa", MARIADB, more.clone(), more, &sql).await;
        copied(&app, &Cancel::default(), "fa", &name, None, Some("update t set mail = 'hidden'")).await.unwrap();
        assert_eq!(copy(&app, &Cancel::default(), &from, &to).await.unwrap_err().to_string(), "the new database is not empty");
        let root = |q: &str| format!("MYSQL_PWD=other-word_9 mariadb -uroot -N app -e \"{q}\"");
        within(&m, &name, &root("select group_concat(n, mail order by n) from t"), "1hidden,2hidden").await;
        within(&m, &name, &root("select count(*) from v; call p(); select event_name from information_schema.events"), "2\n1\ne").await;
        within(&m, &name, "MYSQL_PWD=other-word_9 mariadb -h 127.0.0.1 -uapp -N app -e 'insert into t values (3, 1); select count(*) from t'", "3").await;
        let held = docker::exec(
            &m.docker,
            &name,
            &["sh", "-c", &root("select group_concat(schema_name order by 1) from information_schema.schemata; select group_concat(distinct user order by 1) from mysql.global_priv; select count(*) from mysql.slow_log where sql_text like '%joe%'; select count(*) from mysql.column_stats")],
            &[],
        )
        .await
        .unwrap();
        assert_eq!(held.1.trim(), "app,information_schema,mysql,performance_schema,sys\napp,healthcheck,mariadb.sys,root\n0\n0");
        for (password, user) in [("pass-word_123", "root"), ("pass-word_123", "app"), ("joe", "joe")] {
            let old = docker::exec(&m.docker, &name, &["sh", "-c", &format!("MYSQL_PWD={password} mariadb -h 127.0.0.1 -u{user} -e 'select 1'")], &[]).await.unwrap();
            assert!(old.0 != 0 && old.1.contains("Access denied"), "{old:?}");
        }
        // By its files, with nothing left of the work, and the original as it was.
        let left = docker::exec(&m.docker, &name, &["sh", "-c", "ls -A /var/lib/mysql /tmp | grep -iE 'serve|backup' ; stat -c %U /var/lib/mysql/ibdata1"], &[]).await.unwrap();
        assert_eq!(left.1.trim(), "mysql");
        within(&m, "fa", "MYSQL_PWD=pass-word_123 mariadb -uroot -N app -e 'select mail from t where n = 1'; ls /tmp | grep -c serve || true", "a@x\n0").await;
        assert!(started(&app, &name).await > started(&app, "fa").await);
    };
    // A table in memory is not in the files: a dump takes it.
    let memory = async {
        let (from, to, name) = two(&app, "fb", MARIADB, json!({}), json!({}), &format!("{SHOP}; create table q (n int) engine = memory; insert into q values (7)")).await;
        assert_eq!(copy(&app, &Cancel::default(), &from, &to).await.unwrap_err().to_string(), "a table is not whole in its files");
        copied(&app, &Cancel::default(), "fb", &name, None, None).await.unwrap();
        within(&m, &name, "MYSQL_PWD=other-word_9 mariadb -uroot -N app -e 'select n from q; select count(*) from t'", "7\n2").await;
        // One that was cut off while the new server was stopped.
        within(&m, &name, "mkdir /var/lib/mysql/.serve-copy", "").await;
        m.docker.stop_container(&name, None).await.unwrap();
        super::tidy_up(&app, &to).await;
        within(&m, &name, "MYSQL_PWD=other-word_9 mariadb -uroot -N app -e 'select count(*) from t'; ls -A /var/lib/mysql | grep -c serve || true", "2\n0").await;
    };
    // Settings that cannot open the files: the new server gets its own back, and then a dump.
    let refused = async {
        let (from, to, name) = two(&app, "fc", MARIADB, json!({}), json!({ "customConfig": "innodb_page_size=8k" }), SHOP).await;
        let why = copy(&app, &Cancel::default(), &from, &to).await.unwrap_err().to_string();
        assert!(why.contains("does not start"), "{why}");
        copied(&app, &Cancel::default(), "fc", &name, None, None).await.unwrap();
        within(
            &m,
            &name,
            "MYSQL_PWD=other-word_9 mariadb -uroot -N app -e 'select count(*) from t; select @@innodb_page_size'; ls -A /var/lib/mysql | grep -c serve || true",
            "2\n8192\n0",
        )
        .await;
    };
    tokio::join!(whole, memory, refused);
}

async fn started(app: &Shared, name: &str) -> String {
    let m = app.machine("far").await.unwrap();
    let state = m.docker.inspect_container(name, None).await.unwrap().state.unwrap();
    state.started_at.unwrap_or_default()
}

/// What a command in a container says. It must work.
async fn says(app: &Shared, name: &str, command: &str) -> String {
    let m = app.machine("far").await.unwrap();
    let (code, out) = docker::exec(&m.docker, name, &["sh", "-c", command], &[]).await.unwrap();
    assert_eq!(code, 0, "{name}: {command}\n{out}");
    out.trim().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn by_files_mysql() {
    let app = app();
    let m = far(&app).await;
    let mine = |q: &str| format!("MYSQL_PWD=other-word_9 mysql -uroot -N app -e \"{q}\"");
    let whole = async |name: &str, version: &str| {
        let more = json!({ "tls": { "enabled": true, "mode": "require" }, "customConfig": "slow_query_log=1\nlog_output=TABLE\nlong_query_time=0", "charset": "latin1", "collation": "latin1_swedish_ci" });
        let sql = format!(
            "{SHOP}; create definer='app'@'%' view v as select n from t; create procedure p() select 1; create event e on schedule every 1 day do delete from t where n = 99;
             create database `Other-1`; create table `Other-1`.secret (n int); create user 'joe'@'%' identified by 'joe'; grant all on *.* to 'joe'@'%';"
        );
        let (from, to, copy_of) = two(&app, name, ("mysql", version), more.clone(), more, &sql).await;
        copied(&app, &Cancel::default(), name, &copy_of, None, Some("update t set mail = 'hidden'")).await.unwrap();
        assert_eq!(copy(&app, &Cancel::default(), &from, &to).await.unwrap_err().to_string(), "the new database is not empty");
        assert_eq!(
            says(&app, &copy_of, &mine("select group_concat(n, mail order by n) from t; select count(*) from v; call p(); select event_name from information_schema.events")).await,
            "1hidden,2hidden\n2\n1\ne"
        );
        within(&m, &copy_of, "MYSQL_PWD=other-word_9 mysql -h 127.0.0.1 -uapp -N app -e 'insert into t values (3, 1); select count(*) from t'", "3").await;
        let held = "select group_concat(schema_name order by 1) from information_schema.schemata; select group_concat(distinct user order by 1) from mysql.user; select count(*) from mysql.slow_log where sql_text like '%joe%'; select count(*) from mysql.plugin";
        assert_eq!(
            says(&app, &copy_of, &mine(held)).await.to_lowercase(),
            "app,information_schema,mysql,performance_schema,sys\napp,mysql.infoschema,mysql.session,mysql.sys,root\n0\n0"
        );
        for (password, user) in [("pass-word_123", "root"), ("pass-word_123", "app"), ("joe", "joe")] {
            let old = docker::exec(&m.docker, &copy_of, &["sh", "-c", &format!("MYSQL_PWD={password} mysql -h 127.0.0.1 -u{user} -e 'select 1'")], &[]).await.unwrap();
            assert!(old.0 != 0 && old.1.contains("Access denied"), "{old:?}");
        }
        assert_eq!(says(&app, &copy_of, "ls -A /var/lib/mysql /tmp | grep -iE 'serve-|clone|^data$|other' || true").await, "");
        // The original is as it was, without the plugin.
        let was = "MYSQL_PWD=pass-word_123 mysql -uroot -N app -e \"select mail from t where n = 1; select count(*) from mysql.plugin; select count(*) from information_schema.plugins where plugin_name = 'clone'\"";
        assert_eq!(says(&app, name, was).await, "a@x\n0\n0");
        assert!(started(&app, &copy_of).await > started(&app, name).await);
    };
    // Its rows are not in a clone.
    let myisam = async {
        let (from, to, copy_of) =
            two(&app, "my", ("mysql", "8.4"), json!({}), json!({}), &format!("{SHOP}; create table q (n int) engine = myisam; insert into q values (7)")).await;
        assert_eq!(copy(&app, &Cancel::default(), &from, &to).await.unwrap_err().to_string(), "a table is not whole in its files");
        copied(&app, &Cancel::default(), "my", &copy_of, None, None).await.unwrap();
        assert_eq!(says(&app, &copy_of, &mine("select n from q; select count(*) from t")).await, "7\n2");
        // Two at once from one server, which gives one clone at a time.
        says(&app, "my", "MYSQL_PWD=pass-word_123 mysql -uroot app -e 'drop table q'").await;
        for n in ["my-pr2", "my-pr3"] {
            database(&app, n, "mysql", "8.4", json!({ "password": app.cipher.encrypt("other-word_9") })).await;
            good(&app, n).await;
        }
        let one = async |n: &str| copy(&app, &Cancel::default(), &from, &Service::load(&app.db, n).await.unwrap().unwrap()).await.unwrap();
        tokio::join!(one("my-pr2"), one("my-pr3"));
        for n in ["my-pr2", "my-pr3"] {
            assert_eq!(says(&app, n, &mine("select count(*) from t")).await, "2");
        }
        // Stopped in the middle: nothing stays in either server.
        let fill = "create table big (id int primary key auto_increment, a text); insert into big (a) select repeat(md5(rand()), 100) from information_schema.columns c limit 3000;"
            .to_owned() + &"insert into big (a) select reverse(a) from big;".repeat(6);
        says(&app, "my", &format!("MYSQL_PWD=pass-word_123 mysql -uroot app -e '{fill}'")).await;
        database(&app, "my-pr4", "mysql", "8.4", json!({ "password": app.cipher.encrypt("other-word_9") })).await;
        good(&app, "my-pr4").await;
        let (stop, last) = (Cancel::default(), Service::load(&app.db, "my-pr4").await.unwrap().unwrap());
        let later = async {
            within(&m, "my-pr4", "test -e /var/lib/mysql/.serve-copy/data/app", "").await;
            stop.cancel();
        };
        assert!(tokio::join!(copy(&app, &stop, &from, &last), later).0.is_err());
        let plugin = "MYSQL_PWD=pass-word_123 mysql -uroot -N -e \"select count(*) from information_schema.plugins where plugin_name = 'clone'\"";
        assert_eq!(says(&app, "my", plugin).await, "0");
        assert_eq!(says(&app, "my-pr4", "ls -A /var/lib/mysql | grep serve- | grep -v pem || true").await, "");
        copy(&app, &Cancel::default(), &from, &last).await.unwrap();
        assert_eq!(
            says(&app, "my-pr4", &mine("select count(*) from big")).await,
            says(&app, "my", &mine("select count(*) from big").replace("other-word_9", "pass-word_123")).await
        );
    };
    tokio::join!(whole("m80", "8.0"), whole("m84", "8.4"), whole("m97", "9.7"), whole("m26", "26"), myisam);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server and a database"]
async fn by_files_postgres() {
    const SQL: &str = "create extension citext; create table t (n int primary key, mail citext); insert into t values (1, 'a@x'), (2, 'b@x'); create index on t (mail);
create role joe login superuser password 'joe'; create table joes (n int); alter table joes owner to joe; grant select on t to joe; alter table joes enable row level security; create policy p on joes to joe using (true);
alter database app set app.secret = 'x'; alter role app set search_path = nowhere; alter system set work_mem = '5MB'; create database \"Other-1\"; create table postgres_only (n int);
\\c postgres\ncreate table public.secret (n int);\n\\c template1\ncreate table public.secret (n int);";
    let app = app();
    let m = far(&app).await;
    let mine = |q: &str| format!("psql -X -At -U app -d app -c \"{q}\"");
    let whole = async |name: &str, version: &str, more: Value| {
        let (from, to, copy_of) = two(&app, name, ("postgres", version), more.clone(), more, SQL).await;
        // With TLS required, its rules let a copy in from the second start on.
        m.docker.restart_container(name, None).await.unwrap();
        within(&m, name, &mine("select count(*) from public.t"), "2").await;
        copied(&app, &Cancel::default(), name, &copy_of, None, Some("update t set mail = 'hidden' || n")).await.unwrap();
        assert_eq!(copy(&app, &Cancel::default(), &from, &to).await.unwrap_err().to_string(), "the new database is not empty");
        let held = "select string_agg(n || mail, ',' order by n) from public.t where mail like 'HIDDEN%'; select string_agg(datname, ',' order by datname) from pg_database";
        assert_eq!(says(&app, &copy_of, &mine(held)).await, "1hidden1,2hidden2\napp,postgres,template0,template1", "{version}");
        let left = "select string_agg(rolname || rolcanlogin || (rolpassword is null), ',' order by rolname) from pg_authid where rolname !~ '^pg_'; select count(*) from pg_db_role_setting; show work_mem; select count(*) from pg_policy; insert into t values (3, 'c')";
        assert_eq!(says(&app, &copy_of, &mine(left)).await, "appttruefalse,joefalsetrue\n0\n4MB\n1\nINSERT 0 1".replace("appt", "app"), "{version}");
        for database in ["postgres", "template1"] {
            assert_eq!(says(&app, &copy_of, &format!("psql -X -At -U app -d {database} -c \"select count(*) from pg_class where relname = 'secret'\"")).await, "0");
        }
        // Over its own network, where a password is asked.
        for (password, user, works) in [("other-word_9", "app", true), ("pass-word_123", "app", false), ("joe", "joe", false)] {
            let said = docker::exec(
                &m.docker,
                &copy_of,
                &["sh", "-c", &format!("PGPASSWORD={password} psql -X -At -h $(hostname -i | cut -d' ' -f1) -U {user} -d app -c 'select 1' 2>&1")],
                &[],
            )
            .await
            .unwrap();
            assert_eq!(said.0 == 0, works, "{user} {said:?}");
        }
        assert_eq!(
            says(&app, &copy_of, "ls -A /var/lib/postgresql/data; ls -A /tmp; stat -c '%U %a' $PGDATA; grep -rlE 'Other-1|joes_secret' $PGDATA/log 2>/dev/null || true").await,
            "pgdata\npostgres 700",
            "{version}"
        );
        assert_eq!(
            says(&app, name, "psql -X -At -U app -d app -c 'select mail from public.t where n = 1; select count(*) from pg_replication_slots; select count(*) from pg_database'")
                .await,
            "a@x\n0\n5"
        );
        assert!(started(&app, &copy_of).await > started(&app, name).await);
        // It starts again with the files as they are.
        m.docker.restart_container(&copy_of, None).await.unwrap();
        within(&m, &copy_of, &mine("select count(*) from public.t"), "3").await;
    };
    let unlogged = async {
        let (from, to, copy_of) = two(
            &app,
            "pu",
            ("postgres", "18-alpine"),
            json!({}),
            json!({}),
            "create table t (n int); insert into t values (1); create unlogged table u (n int); insert into u values (7);",
        )
        .await;
        assert_eq!(copy(&app, &Cancel::default(), &from, &to).await.unwrap_err().to_string(), "an unlogged table is not in a copy of the files");
        copied(&app, &Cancel::default(), "pu", &copy_of, None, None).await.unwrap();
        assert_eq!(says(&app, &copy_of, &mine("select (select n from t), (select n from u)")).await, "1|7");
        // One that was cut off while the new server was stopped.
        says(&app, &copy_of, "mkdir /var/lib/postgresql/data/.serve-copy").await;
        m.docker.stop_container(&copy_of, None).await.unwrap();
        super::tidy_up(&app, &to).await;
        within(&m, &copy_of, "ls -A /var/lib/postgresql/data && psql -X -At -U app -d app -c 'select count(*) from u'", "pgdata\n1").await;
    };
    // Its settings name a file the copy does not have: it stays as it was, and a dump fills it.
    let refused = async {
        let script = "echo \"include 'more.conf'\" >> $PGDATA/postgresql.conf; echo 'work_mem = 7MB' > $PGDATA/more.conf";
        let own = json!({ "initScripts": [{ "name": "a.sh", "content": script }] });
        let (from, to, copy_of) = two(&app, "pr", ("postgres", "18-alpine"), json!({}), own, "create table t (n int); insert into t values (1);").await;
        let why = copy(&app, &Cancel::default(), &from, &to).await.unwrap_err().to_string();
        assert!(why.contains("configuration file"), "{why}");
        copied(&app, &Cancel::default(), "pr", &copy_of, None, None).await.unwrap();
        assert_eq!(says(&app, &copy_of, &format!("ls -A /var/lib/postgresql/data && {}", mine("select count(*) from t; show work_mem"))).await, "pgdata\n1\n7MB");
    };
    let plain = json!({});
    let tls = json!({ "tls": { "enabled": true, "mode": "require" } });
    let debian = json!({ "image": "postgres:17", "customConfig": "logging_collector = on\nlog_statement = all\nshared_preload_libraries = pg_stat_statements" });
    tokio::join!(whole("p15", "15-alpine", plain.clone()), whole("p18", "18-alpine", tls), whole("p19", "19-alpine", plain), whole("p17", "17-alpine", debian), unlogged, refused);
}
