//! Brings the database to this version: the SQL files of migrations/, which are part of this program.

use anyhow::Context;
use sqlx::{Connection, PgConnection, PgPool, migrate::Migrator};

use crate::common::crypto::sha256_hex;

static MIGRATIONS: Migrator = sqlx::migrate!();

/// The newest file, like "0112_updated_at". A worker that reports another one runs other code.
pub fn newest() -> String {
    MIGRATIONS.iter().next_back().map(|m| format!("{:04}_{}", m.version, m.description.replace(' ', "_"))).unwrap_or_default()
}

pub async fn run(db: &PgPool) -> anyhow::Result<()> {
    let mut c = db.acquire().await.context("The database does not answer")?;
    let n = apply(&mut c).await?;
    tracing::info!("{n} migrations applied");
    Ok(())
}

/// All of them or none: an update that fails leaves the database as it was for the version before.
async fn apply(c: &mut PgConnection) -> anyhow::Result<i64> {
    let migrator = Migrator {
        migrations: MIGRATIONS.migrations.clone(),
        // An older version of Serve runs on a newer database: an update that does not start goes back.
        ignore_missing: true,
        // The lock below holds until the end of the transaction.
        locking: false,
        ..Migrator::DEFAULT
    };
    let mut tx = c.begin().await?;
    // The server and the worker may start at once.
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve:migrations'))").execute(&mut *tx).await?;
    if let Some(done) = by_node(&mut tx).await? {
        migrator.run_direct(Some(done), &mut *tx, true).await?;
    }
    let count = "select count(*) from _sqlx_migrations";
    let is_new = sqlx::query_scalar("select to_regclass('_sqlx_migrations') is null").fetch_one(&mut *tx).await?;
    let before: i64 = if is_new { 0 } else { sqlx::query_scalar(count).fetch_one(&mut *tx).await? };
    migrator.run_direct(None, &mut *tx, false).await?;
    let after: i64 = sqlx::query_scalar(count).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(after - before)
}

/// The last file that ran already, when the database was made by Serve up to 0.6.26. That was written in Node, and noted
/// the hash of each file in a table of its own.
async fn by_node(c: &mut PgConnection) -> anyhow::Result<Option<i64>> {
    let is_node: bool = sqlx::query_scalar("select to_regclass('_sqlx_migrations') is null and to_regclass('drizzle.__drizzle_migrations') is not null").fetch_one(&mut *c).await?;
    if !is_node {
        return Ok(None);
    }
    let hashes: Vec<String> = sqlx::query_scalar("select hash from drizzle.__drizzle_migrations").fetch_all(&mut *c).await?;
    let last = MIGRATIONS.iter().filter(|m| hashes.contains(&sha256_hex(m.sql.as_str()))).map(|m| m.version).max();
    anyhow::ensure!(hashes.is_empty() || last.is_some(), "This database was not made by a version of Serve that this one knows.");
    Ok(last)
}

#[cfg(test)]
mod tests {
    #[test]
    fn newest() {
        let name = super::newest();
        assert!(name.len() > 5 && name[..4].parse::<u32>().is_ok_and(|n| n >= 112), "{name}");
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Needs an empty database: DATABASE_URL.
    #[tokio::test]
    #[ignore = "needs a database"]
    async fn from_nothing_and_from_node() {
        let mut c = PgConnection::connect(&std::env::var("DATABASE_URL").unwrap()).await.unwrap();
        let all = MIGRATIONS.iter().count() as i64;
        assert_eq!(apply(&mut c).await.unwrap(), all);
        assert_eq!(apply(&mut c).await.unwrap(), 0);
        sqlx::query("select id, data_dir from server").execute(&mut c).await.unwrap();

        // As Serve 0.6.26 left it: everything but the files after 0111, noted by their hashes.
        sqlx::raw_sql("drop schema public cascade; create schema public; create schema drizzle; create table drizzle.__drizzle_migrations (id serial primary key, hash text not null, created_at bigint)")
            .execute(&mut c)
            .await
            .unwrap();
        for m in MIGRATIONS.iter().filter(|m| m.version <= 111) {
            sqlx::raw_sql(sqlx::AssertSqlSafe(m.sql.as_str().to_owned())).execute(&mut c).await.unwrap();
            sqlx::query("insert into drizzle.__drizzle_migrations (hash, created_at) values ($1, $2)")
                .bind(sha256_hex(m.sql.as_str()))
                .bind(m.version)
                .execute(&mut c)
                .await
                .unwrap();
        }
        assert_eq!(apply(&mut c).await.unwrap(), all - 112);
        assert_eq!(apply(&mut c).await.unwrap(), 0);
    }
}
