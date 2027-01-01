//! Brings the database to this version: the SQL files of drizzle/, in the order of its journal. What ran is kept in the
//! table that drizzle made, so an instance from before goes on where it is.

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Deserialize;
use sqlx::{Connection, PgConnection, PgPool};

use crate::crypto::sha256_hex;

#[derive(Deserialize)]
struct Journal {
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    when: i64,
    tag: String,
}

fn folder() -> PathBuf {
    std::env::var_os("SERVE_MIGRATIONS_DIR").map_or_else(|| "drizzle".into(), PathBuf::from)
}

/// Between two statements of a file.
const BREAK: &str = "--> statement-breakpoint";

pub async fn run(db: &PgPool) -> anyhow::Result<()> {
    let mut c = db.acquire().await.context("The database does not answer")?;
    let n = apply(&mut c, &folder()).await?;
    tracing::info!("{n} migrations applied");
    Ok(())
}

async fn apply(c: &mut PgConnection, folder: &Path) -> anyhow::Result<usize> {
    let read = |file: &str| std::fs::read_to_string(folder.join(file)).with_context(|| format!("Cannot read {}", folder.join(file).display()));
    let journal: Journal = serde_json::from_str(&read("meta/_journal.json")?)?;
    let mut tx = c.begin().await?;
    // The server and the worker may start at once.
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve:migrations'))").execute(&mut *tx).await?;
    sqlx::raw_sql("create schema if not exists drizzle; create table if not exists drizzle.__drizzle_migrations (id serial primary key, hash text not null, created_at bigint)")
        .execute(&mut *tx)
        .await?;
    let last: Option<i64> = sqlx::query_scalar("select max(created_at) from drizzle.__drizzle_migrations").fetch_one(&mut *tx).await?;
    let new: Vec<&Entry> = journal.entries.iter().filter(|e| last.is_none_or(|l| e.when > l)).collect();
    for e in &new {
        let text = read(&format!("{}.sql", e.tag))?;
        for part in text.split(BREAK).filter(|p| !p.trim().is_empty()) {
            sqlx::raw_sql(sqlx::AssertSqlSafe(part.to_owned())).execute(&mut *tx).await.with_context(|| format!("The migration {} failed", e.tag))?;
        }
        sqlx::query("insert into drizzle.__drizzle_migrations (hash, created_at) values ($1, $2)").bind(sha256_hex(&text)).bind(e.when).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(new.len())
}

#[cfg(test)]
mod live {
    use super::*;

    /// Needs an empty database: DATABASE_URL.
    #[tokio::test]
    #[ignore = "needs a database"]
    async fn from_nothing() {
        let mut c = PgConnection::connect(&std::env::var("DATABASE_URL").unwrap()).await.unwrap();
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../drizzle");
        let n = apply(&mut c, &folder).await.unwrap();
        assert!(n > 100);
        assert_eq!(apply(&mut c, &folder).await.unwrap(), 0);
        sqlx::query("select id, data_dir from server").execute(&mut c).await.unwrap();
    }
}
