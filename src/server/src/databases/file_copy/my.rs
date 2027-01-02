//! MariaDB with `mariadb-backup`, and MySQL with its clone plugin.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context, bail};

use super::{NEW, Pair, mounted};
use crate::{
    Shared,
    databases::{
        container::{my_client, my_text},
        engines::sh,
        plan::data_path,
        upgrade::Side,
    },
    deploy::Cancel,
    docker,
};

/// What differs between the two.
struct Kind {
    /// The tables with the accounts and their rights.
    accounts: &'static [&'static str],
    /// More than a dump takes: logs of statements, samples of values, and passwords of other servers.
    private: &'static [&'static str],
    /// Engines whose tables are whole in the copy.
    engines: &'static str,
    dump: &'static str,
    /// Starts the copy, from its folder.
    start: &'static str,
}

const MARIADB: Kind = Kind {
    accounts: &["global_priv", "db", "tables_priv", "columns_priv", "procs_priv", "proxies_priv", "roles_mapping"],
    private: &["general_log", "slow_log", "column_stats", "servers"],
    engines: "'InnoDB', 'Aria', 'MyISAM', 'MRG_MyISAM', 'CSV', 'ARCHIVE'",
    dump: "mariadb-dump -uroot --no-create-info --skip-triggers --skip-lock-tables mysql",
    start: r#"set -e
cd /mnt/new/.serve-copy
# What was written meanwhile goes in now: slow with the little memory it takes by itself.
m=$(awk '/^MemAvailable/ { print ($2 > 4194304) ? "1G" : "128M" }' /proc/meminfo)
mariadb-backup --prepare --use-memory="${m:-128M}" --target-dir=. < /dev/null > /tmp/serve-copy.log 2>&1 || { tail -n 3 /tmp/serve-copy.log >&2; exit 1; }
chown -R mysql:mysql .
cli=mariadb
set -- mariadbd --defaults-file="$PWD/backup-my.cnf" --skip-slave-start"#,
};

/// The plugins, components and functions are among its accounts: the clone plugin is one of the first server's.
const MYSQL: Kind = Kind {
    accounts: &[
        "user",
        "db",
        "tables_priv",
        "columns_priv",
        "procs_priv",
        "proxies_priv",
        "global_grants",
        "role_edges",
        "default_roles",
        "password_history",
        "plugin",
        "component",
        "func",
        "servers",
    ],
    private: &[],
    engines: "'InnoDB'",
    dump: "mysqldump -uroot --set-gtid-purged=OFF --no-tablespaces --no-create-info --skip-triggers --skip-lock-tables --skip-add-locks --skip-disable-keys mysql",
    start: r#"set -e
cd /mnt/copy/data
cli=mysql
set -- mysqld --no-defaults --skip-log-bin --innodb-page-size="$SERVE_PAGE" --innodb-data-file-path="$SERVE_FILE" --lower-case-table-names="$SERVE_CASE""#,
};

/// Copies MariaDB's files. It reaches the server over its own 127.0.0.1.
const BACKUP: &str =
    r#"mariadb-backup --backup --host=127.0.0.1 --user=root --target-dir=/mnt/new/.serve-copy > /tmp/serve-copy.log 2>&1 || { tail -n 3 /tmp/serve-copy.log >&2; exit 1; }"#;

/// Copies MySQL's files: only an empty server with the same settings can ask for them. Reads the SQL that does.
/// InnoDB skips files below a folder with a dot, so the new server's volume has this one's folder in /mnt/copy too.
const CLONE: &str = r#"set -e
export MYSQL_PWD=
d=/tmp/serve-clone; mkdir $d; chown mysql:mysql $d /mnt/copy
set -- --no-defaults --user=mysql --datadir=$d/data --innodb-page-size="$SERVE_PAGE" --innodb-data-file-path="$SERVE_FILE" --lower-case-table-names="$SERVE_CASE" --character-set-server="$SERVE_CHARSET" --collation-server="$SERVE_COLLATION"
mysqld "$@" --initialize-insecure < /dev/null > $d.log 2>&1 || { tail -n 3 $d.log >&2; exit 1; }
mysqld "$@" --skip-networking --skip-log-bin --socket=$d/sock --pid-file=$d/pid --plugin-load-add=mysql_clone.so < /dev/null > $d.log 2>&1 &
p=$!
trap 'kill $p 2>/dev/null || true' EXIT
until mysqladmin -uroot --socket=$d/sock ping --silent < /dev/null > /dev/null 2>&1; do kill -0 $p 2>/dev/null || { tail -n 3 $d.log >&2; exit 1; }; sleep 0.2; done
mysql -uroot --socket=$d/sock
mysqladmin -uroot --socket=$d/sock shutdown < /dev/null
wait $p
rm -rf $d"#;

/// Makes the copy ready after `start`. Reads SQL with the accounts.
const READY: &str = r#"
s=/tmp/serve-copy.sock
"$@" --datadir="$PWD" --user=mysql --skip-networking --socket=$s --pid-file=/tmp/serve-copy.pid --event-scheduler=OFF < /dev/null > /tmp/serve-copy.log 2>&1 &
p=$!
trap 'kill $p 2>/dev/null || true; rm -f /tmp/serve-copy.*' EXIT
admin=${cli}admin; [ $cli = mysql ] || admin=$cli-admin
until $admin -uroot --socket=$s ping --silent < /dev/null > /dev/null 2>&1; do kill -0 $p 2>/dev/null || { tail -n 3 /tmp/serve-copy.log >&2; exit 1; }; sleep 0.2; done
c="$cli -uroot --socket=$s --default-character-set=utf8mb4"
$c -N -B -r -e "SELECT CONCAT('DROP DATABASE \`', REPLACE(SCHEMA_NAME, '\`', '\`\`'), '\`;') FROM information_schema.SCHEMATA WHERE BINARY SCHEMA_NAME NOT IN ($SERVE_KEEP)" < /dev/null | $c
[ "$($c -N -B -r -e "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME NOT IN ($SERVE_SYSTEM)" < /dev/null)" = "$SERVE_MAIN" ] || { echo "the copy does not hold just its database" >&2; exit 1; }
# Ends with the shutdown: the next one to sign in may need the new passwords already.
$c mysql
wait $p
rm -rf backup-my.cnf xtrabackup_* mariadb_backup_* '#clone'
# MySQL's is one folder deeper.
[ "${PWD##*/}" != data ] || { cd /mnt/new/.serve-copy; mv data/* .; rmdir data; }"#;

/// A list for SQL.
fn listed(names: &[&str]) -> String {
    names.iter().map(|n| my_text(n)).collect::<Vec<_>>().join(", ")
}

/// Why the files of this server cannot be another's, one a line. Nothing: they can.
fn obstacles(main: &str, user: &str, system: &str, engines: &str) -> String {
    let (main, user) = (my_text(main), my_text(&format!("{user}@%")));
    let size = "SELECT COALESCE(SUM(DATA_LENGTH + INDEX_LENGTH), 0) FROM information_schema.TABLES WHERE";
    format!(
        "SELECT 'a table is not whole in its files' FROM information_schema.TABLES WHERE TABLE_SCHEMA = {main} AND TABLE_TYPE <> 'VIEW' AND ENGINE NOT IN ({engines}) LIMIT 1;
SELECT CONCAT('a view, routine, trigger or event runs as ', DEFINER) FROM (
  SELECT DEFINER FROM information_schema.VIEWS WHERE TABLE_SCHEMA = {main}
  UNION SELECT DEFINER FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {main}
  UNION SELECT DEFINER FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {main}
  UNION SELECT DEFINER FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {main}
) d WHERE DEFINER NOT IN ('root@localhost', 'root@%', {user}) LIMIT 1;
SELECT 'its other databases are larger' FROM DUAL WHERE ({size} TABLE_SCHEMA NOT IN ({system}, {main})) > ({size} TABLE_SCHEMA = {main}) + 1000000000;
SELECT 'InnoDB keeps files elsewhere' FROM DUAL WHERE COALESCE(@@innodb_data_home_dir, '') NOT IN ('', '.', './', @@datadir)
  OR @@innodb_undo_directory NOT IN ('.', './', @@datadir) OR @@innodb_log_group_home_dir NOT IN ('.', './', @@datadir);"
    )
}

/// 12.3 of 12.3.4-MariaDB.
fn release(version: &str) -> Option<(&str, &str)> {
    let mut parts = version.split('.');
    Some((parts.next()?, parts.next()?))
}

/// The settings that must be the same to open the files, one a line, with names for the scripts.
const SETTINGS: [(&str, &str); 3] = [("SERVE_PAGE", "@@innodb_page_size"), ("SERVE_FILE", "@@innodb_data_file_path"), ("SERVE_CASE", "@@lower_case_table_names")];

/// One clone at a time is all a server gives, and each takes the plugin away again.
fn one_at_a_time(container: &str) -> Arc<tokio::sync::Mutex<()>> {
    static ALL: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Mutex::default);
    let mut all = ALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|_, l| Arc::strong_count(l) > 1);
    all.entry(container.to_owned()).or_default().clone()
}

pub(super) async fn copy(app: &Shared, cancel: &Cancel, pair: &Pair<'_>) -> anyhow::Result<()> {
    let Pair { from, to, c, a, b } = pair;
    let maria = c.engine == "mariadb";
    let kind = if maria { MARIADB } else { MYSQL };
    let system = c.system_databases().unwrap_or_default();
    let list = listed(system);

    let client = my_client(c, false).split_once(' ').map(|(_, c)| c.to_owned()).context("the client has no command")?;
    let tool = if maria { "command -v mariadb-backup > /dev/null || { echo 'the image has no mariadb-backup' >&2; exit 1; }; " } else { "" };
    let about = format!("{tool}{client} -e 'SELECT VERSION(), @@datadir'");
    let (said, new_said) = (a.run(&about).await?, b.run(&about).await?);
    let parts = |t: &str| t.trim().split_once('\t').map(|(v, d)| (v.to_owned(), d.trim_end_matches('/').to_owned()));
    let ((version, dir), (new_version, new_dir)) = parts(&said).zip(parts(&new_said)).context("the version is not known")?;
    if release(&version).is_none() || release(&version) != release(&new_version) {
        bail!("{version} and {new_version} are different versions");
    }
    if dir != data_path(from.database()).trim_end_matches('/') || new_dir != data_path(to.database()).trim_end_matches('/') {
        bail!("the data is not in its usual folder");
    }
    let why = a.feed(&client, obstacles(&c.database, &c.username, &list, kind.engines)).await?;
    if let Some(why) = why.lines().find(|l| !l.is_empty()) {
        bail!("{why}");
    }
    let elsewhere = if maria {
        a.run(&format!("find {} -maxdepth 2 \\( -name '*.isl' -o -type l \\) | head -n 1", sh(&dir))).await?
    } else {
        a.feed(&client, "SELECT FILE_NAME FROM information_schema.FILES WHERE FILE_NAME LIKE '/%' LIMIT 1;").await?
    };
    if !elsewhere.trim().is_empty() {
        bail!("a table is in another folder");
    }
    // One that holds more than its empty database, from a script of its first start, keeps that with a dump.
    let held = format!(
        "SELECT (SELECT COUNT(*) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME NOT IN ({list})) + (SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA NOT IN ({list})) + (SELECT COUNT(*) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA NOT IN ({list}));"
    );
    if b.feed(&client, held).await?.trim() != "1" {
        bail!("the new database is not empty");
    }
    let size = a.run(&format!("du -sk --exclude='mysql-bin.*' --exclude='binlog.*' {} | cut -f1", sh(&dir))).await?.trim().parse::<u64>().context("the size is not known")?;
    b.check_space(&new_dir, size * 1024).await?;

    // Until it has its own accounts, the copy knows the passwords of the first server.
    let keep = listed(&[system, &[&c.database]].concat());
    let mut env = vec![("MYSQL_PWD", c.password.as_str()), ("SERVE_MAIN", &c.database), ("SERVE_SYSTEM", &list), ("SERVE_KEEP", &keep)];
    let settings = if maria { String::new() } else { same_settings(&client, a, b).await? };
    env.extend(SETTINGS.iter().map(|(name, _)| *name).chain(["SERVE_CHARSET", "SERVE_COLLATION"]).zip(settings.lines()));
    let source = mounted(a, &dir).await?;
    let folder =
        pair.b.docker.inspect_container(&b.container, None).await?.mounts.into_iter().flatten().find(|m| m.destination.as_deref() == Some(&new_dir)).and_then(|m| m.source);
    let binds = if maria { vec![format!("{source}:{dir}:ro")] } else { folder.iter().map(|f| format!("{f}/{NEW}:/mnt/copy")).collect() };
    let helper = pair.helper(binds).await?;
    let inside = pair.inside(&helper, &env);
    let work = async {
        if maria {
            inside.run(BACKUP).await?;
        } else {
            clone(&client, a, &inside, &c.password).await?;
        }
        let accounts = b.run(&format!("{} {}", kind.dump, kind.accounts.join(" "))).await?;
        let gone: String = kind.private.iter().map(|t| format!("TRUNCATE TABLE {t};\n")).chain(kind.accounts.iter().map(|t| format!("DELETE FROM {t};\n"))).collect();
        inside.feed(&format!("{}{READY}", kind.start), format!("{gone}{accounts}\nSHUTDOWN;\n")).await.map(drop)
    };
    let made = work.await;
    pair.end(app, cancel, helper, made).await
}

/// MySQL's settings the copy needs, when the new server has the same and the first one follows no other.
async fn same_settings(client: &str, a: &Side, b: &Side) -> anyhow::Result<String> {
    if a.feed(client, "SELECT COUNT(*) FROM performance_schema.replication_connection_configuration;").await?.trim() != "0" {
        bail!("it follows another server");
    }
    let sql = format!("{client} -r -e \"SELECT CONCAT_WS('\\n', {})\"", SETTINGS.map(|(_, v)| v).join(", "));
    let (mine, new) = (a.run(&sql).await?, b.run(&sql).await?);
    if mine != new {
        bail!("its InnoDB settings are different");
    }
    Ok(mine + &a.run(&format!("{client} -r -e \"SELECT CONCAT_WS('\\n', @@character_set_server, @@collation_server)\"")).await?)
}

/// Gives the first server the clone plugin for the time it takes, unless it has it.
async fn clone(client: &str, a: &Side, inside: &Side, password: &str) -> anyhow::Result<()> {
    let one = one_at_a_time(&a.container);
    let _one = a.cancel.or(async { Ok(one.lock().await) }).await?;
    let had = a.feed(client, "SELECT COUNT(*) FROM information_schema.PLUGINS WHERE PLUGIN_NAME = 'clone' AND PLUGIN_STATUS = 'ACTIVE';").await?.trim() != "0";
    // Not stopped in the middle, or nobody takes it away.
    let whole = Side { cancel: Cancel::default(), ..a.clone() };
    if !had {
        whole.feed(client, "SET SESSION sql_log_bin = 0; INSTALL PLUGIN clone SONAME 'mysql_clone.so';").await?;
        // After a stop it would wait five minutes for the other side. Versions before 8.0.24 have no such setting.
        let _ = whole.feed(client, "SET GLOBAL clone_donor_timeout_after_network_failure = 0;").await;
    }
    let work = async {
        let port = a.feed(client, "SELECT @@port;").await?.trim().parse::<u16>().context("the port is not known")?;
        let sql = format!(
            "SET GLOBAL clone_valid_donor_list = '127.0.0.1:{port}'; CLONE INSTANCE FROM 'root'@'127.0.0.1':{port} IDENTIFIED BY {} DATA DIRECTORY = '/mnt/copy/data';",
            my_text(password)
        );
        inside.feed(CLONE, sql).await.map(drop)
    };
    let done = work.await;
    if done.is_err() {
        // It may still copy, and a plugin that is used cannot go.
        let _ = docker::remove_now(&inside.docker, &inside.container).await;
    }
    if !had {
        let mut gone = Ok(String::new());
        for _ in 0..30 {
            gone = whole.feed(client, "SET SESSION sql_log_bin = 0; UNINSTALL PLUGIN clone;").await;
            if gone.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if let Err(e) = gone {
            tracing::warn!("The clone plugin stays in a MySQL server after a copy: {e:#}");
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_quoted() {
        assert_eq!(listed(&["mysql", "it's"]), "'mysql', 'it''s'");
        assert!(obstacles("a'b", "app", "'mysql'", "'InnoDB'").contains("TABLE_SCHEMA = 'a''b'") && obstacles("a", "o'k", "", "").contains("'o''k@%'"));
        assert_eq!(release("12.3.4-MariaDB-ubu2404"), Some(("12", "3")));
    }
}
