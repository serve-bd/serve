//! PostgreSQL with `pg_basebackup`.

use anyhow::{Context, bail};

use super::{AT, NEW, Pair};
use crate::{
    Shared,
    databases::{
        commands::{Creds, pg_name},
        plan::data_path,
    },
    deploy::Cancel,
};

/// Settings of a role or a database do not change what Serve asks.
pub(super) fn env(c: &Creds) -> Vec<String> {
    let options = "-c search_path=pg_catalog -c default_transaction_read_only=off -c statement_timeout=0";
    [("PGPASSWORD", c.password.as_str()), ("PGUSER", &c.username), ("PGOPTIONS", options)].map(|(k, v)| format!("{k}={v}")).into()
}

/// What must be the same on both to open the files, one a line. Another C library or ICU sorts text in another
/// order, and then the indexes are wrong.
const ABOUT: &str = "SELECT concat_ws(E'\\n', current_setting('server_version_num')::int / 10000, split_part(split_part(version(), ' on ', 2), ',', 1),
  'preloads ' || current_setting('shared_preload_libraries'), (SELECT rolname FROM pg_roles WHERE oid = 10),
  (SELECT string_agg(DISTINCT collprovider::text || pg_collation_actual_version(oid), ',') FROM pg_collation
    WHERE collprovider = 'c' OR collname IN ('und-x-icu', 'en-x-icu', 'de-x-icu', 'zh-x-icu', 'ja-x-icu')))";

/// Why the files of this server cannot be another's, one a line. Nothing: they can.
const OBSTACLES: &str = "SELECT 'its database is one of PostgreSQL''s own' WHERE current_database() IN ('template0', 'template1')
UNION ALL SELECT 'it follows another server' WHERE pg_is_in_recovery() OR EXISTS (SELECT FROM pg_subscription)
UNION ALL SELECT 'it has a tablespace of its own' WHERE (SELECT count(*) FROM pg_tablespace) > 2
UNION ALL SELECT 'a transaction is prepared' WHERE EXISTS (SELECT FROM pg_prepared_xacts)
UNION ALL SELECT 'an unlogged table is not in a copy of the files' WHERE EXISTS (SELECT FROM pg_class WHERE relpersistence = 'u' AND relkind IN ('r', 'm', 'S') AND pg_relation_size(oid) > 0)
UNION ALL SELECT 'its logs are in an unusual folder' WHERE current_setting('log_directory') NOT IN ('log', 'pg_log') AND current_setting('log_directory') NOT LIKE '/%'
UNION ALL SELECT 'its other databases are larger' WHERE (SELECT sum(pg_database_size(oid)) FROM pg_database WHERE datname <> current_database()) > pg_database_size(current_database()) + 1000000000";

/// What a new server holds besides its empty database and the extensions of its image.
const HELD: &str = "SELECT (SELECT count(*) FROM pg_database WHERE NOT datistemplate AND datname NOT IN ('postgres', current_database()))
  + (SELECT count(*) FROM pg_roles WHERE rolname !~ '^pg_' AND oid <> 10)
  + (SELECT count(*) FROM (SELECT oid, relnamespace AS space FROM pg_class UNION ALL SELECT oid, pronamespace FROM pg_proc) o
      WHERE space NOT IN (SELECT oid FROM pg_namespace WHERE nspname ~ '^pg_' OR nspname = 'information_schema')
      AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.objid = o.oid AND d.deptype = 'e'))";

/// Runs the script in SERVE_STEP as the server's user: PostgreSQL does not run as root.
const STEP: &str = r#"if [ "$(id -u)" = 0 ]; then mkdir -p /mnt/new/.serve-copy; chown postgres /mnt/new/.serve-copy; exec su postgres -s /bin/sh -c 'eval "$SERVE_STEP"'; fi; eval "$SERVE_STEP""#;

const COPY: &str = r#"pg_basebackup -w -h 127.0.0.1 -p "$SERVE_PORT" -D "$SERVE_DIR" -X stream -c fast && chmod 700 "$SERVE_DIR""#;

/// Makes the copy ready in its folder, with the new server's own settings. Reads SQL with the login. The old log
/// goes, with what other databases wrote there, and so do files that are not the server's.
const READY: &str = r#"set -e
cd "$SERVE_DIR"
for f in postgresql.conf postgresql.auto.conf pg_hba.conf pg_ident.conf; do cat "$SERVE_OLD/$f" > $f; done
t=/tmp/serve-copy; mkdir $t; echo 'local all all trust' > $t/hba
postgres -D "$PWD" -c listen_addresses= -c unix_socket_directories=$t -c port=5432 -c hba_file=$t/hba -c ssl=off -c archive_mode=off -c logging_collector=off -c shared_preload_libraries= -c autovacuum=off -c max_logical_replication_workers=0 < /dev/null > $t/log 2>&1 &
p=$!
trap 'kill -INT $p 2>/dev/null || true' EXIT
until pg_isready -q -h $t -p 5432; do kill -0 $p 2>/dev/null || { grep -E 'FATAL|PANIC' $t/log >&2 || tail -n 3 $t/log >&2; exit 1; }; sleep 0.2; done
psql -X -q -v ON_ERROR_STOP=1 -h $t -p 5432 -d "$SERVE_MAIN" -o /dev/null
kill -INT $p
wait $p
pg_resetwal -D "$PWD" > /dev/null
rm -rf log pg_log
for f in * .[!.]*; do [ -e "$SERVE_OLD/$f" ] || rm -rf -- "$f"; done"#;

/// Leaves the one database, and one login. Other roles stay, as rules and rights name them, but nobody can sign in
/// with them. Settings of roles and databases are not in a dump either, and may hold secrets.
const ONE: &str = r"SELECT format('ALTER DATABASE %I IS_TEMPLATE false', datname) FROM pg_database WHERE datistemplate AND datname NOT IN ('template0', current_database()) \gexec
SELECT format('DROP DATABASE %I', datname) FROM pg_database WHERE datname NOT IN ('template0', current_database()) \gexec
SELECT 'ALTER DATABASE template0 REFRESH COLLATION VERSION' FROM pg_database d WHERE datname = 'template0' AND to_jsonb(d) ->> 'datcollversion' IS NOT NULL \gexec
CREATE DATABASE template1 TEMPLATE template0 IS_TEMPLATE true;
SELECT 'CREATE DATABASE postgres TEMPLATE template0' WHERE current_database() <> 'postgres' \gexec
SELECT format('ALTER ROLE %I NOLOGIN NOREPLICATION PASSWORD NULL', rolname) FROM pg_authid WHERE rolname !~ '^pg_' AND oid <> 10 \gexec
DELETE FROM pg_db_role_setting;
DO $$ BEGIN
  IF EXISTS (SELECT FROM pg_subscription) OR EXISTS (SELECT FROM pg_database WHERE datname NOT IN ('template0', 'template1', 'postgres', current_database())) THEN
    RAISE 'the copy does not hold just its database';
  END IF;
END $$;
";

pub(super) async fn copy(app: &Shared, cancel: &Cancel, pair: &Pair<'_>) -> anyhow::Result<()> {
    let Pair { from, to, c, a, b } = pair;
    let main = c.database.as_str();
    let (about, new_about) = (a.query(main, ABOUT).await?, b.query(main, ABOUT).await?);
    if about != new_about {
        bail!("the servers are different: {} and {}", about.replace('\n', " "), new_about.replace('\n', " "));
    }
    if about.lines().nth(3) != Some(&c.username) {
        bail!("its user did not make the server");
    }
    // Below where the volume is mounted.
    let folder = "SELECT current_setting('data_directory')";
    let (dir, new_dir) = (a.query(main, folder).await?, b.query(main, folder).await?);
    let (mount, new_mount) = (data_path(from.database()).trim_end_matches('/'), data_path(to.database()).trim_end_matches('/'));
    let below = new_dir.strip_prefix(new_mount).filter(|r| r.is_empty() || r.starts_with('/')).context("the data is not in its usual folder")?;
    if dir.strip_prefix(mount) != Some(below) {
        bail!("the data is not in its usual folder");
    }
    if let Some(why) = a.query(main, OBSTACLES).await?.lines().next() {
        bail!("{why}");
    }
    let (used, known) = (a.query(main, "SELECT extname FROM pg_extension").await?, b.query(main, "SELECT name FROM pg_available_extensions").await?);
    if let Some(missing) = used.lines().find(|e| !known.lines().any(|k| k == *e)) {
        bail!("the new server does not have the extension {missing}");
    }
    // Also one with a pooler: the login that one uses stays with a dump.
    if b.query(main, HELD).await? != "0" {
        bail!("the new database is not empty");
    }
    let size = a.query(main, "SELECT sum(pg_database_size(oid))::bigint FROM pg_database").await?.parse().context("the size is not known")?;
    b.check_space(&new_dir, size).await?;
    let port = a.query(main, "SELECT current_setting('port')").await?;

    let helper = pair.helper(Vec::new()).await?;
    let (place, old, database) = (format!("{AT}/{NEW}{below}"), format!("{AT}{below}"), pg_name(main));
    let step = |script: &str| {
        let mut inside = pair.inside(&helper, &[("SERVE_DIR", &place), ("SERVE_OLD", &old), ("SERVE_MAIN", &database), ("SERVE_PORT", &port), ("SERVE_STEP", script)]);
        inside.env.extend(env(c));
        inside
    };
    let work = async {
        step(COPY).run(STEP).await?;
        let login = "SELECT format('ALTER ROLE %I WITH LOGIN PASSWORD %L VALID UNTIL ''infinity'' CONNECTION LIMIT -1;', rolname, rolpassword) FROM pg_authid WHERE oid = 10";
        let login = b.query(main, login).await?;
        // The old passwords do not stay in the files.
        step(READY).feed(STEP, format!("{ONE}{login}\nVACUUM FULL pg_authid;\n")).await.map(drop)
    };
    let made = work.await;
    pair.end(app, cancel, helper, made).await
}
