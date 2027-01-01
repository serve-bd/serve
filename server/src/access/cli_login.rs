//! `serve login`: the CLI shows a short code, someone who is signed in approves it, and the CLI gets a token. The
//! approval is an action (`actions::connect`).

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::FromRow;

use crate::{
    App,
    common::{
        crypto::sha256_hex,
        ids::{new_id, random_of},
    },
};

/// Seconds.
pub const LASTS: i64 = 600;
/// Seconds between two questions of the CLI.
pub const EVERY: i64 = 2;
/// So many may wait at once.
const MOST: i64 = 500;

/// A token that nobody took goes, and so does each sign-in a day after its end.
pub async fn prune(app: &App) -> sqlx::Result<()> {
    let left: Vec<(String, Option<String>)> =
        sqlx::query_as("select id, token from cli_login where status = 'approved' and expires_at < now() and token is not null").fetch_all(&app.db).await?;
    if !left.is_empty() {
        let hashes: Vec<String> = left.iter().filter_map(|(_, t)| app.cipher.decrypt(t.as_deref()?)).map(|t| sha256_hex(&t)).collect();
        // One that waits to be taken has an end. One that the CLI took has none, and stays.
        sqlx::query("delete from api_token where token_hash = any($1) and expires_at is not null").bind(hashes).execute(&app.db).await?;
        sqlx::query("update cli_login set token = null where id = any($1)").bind(left.into_iter().map(|(id, _)| id).collect::<Vec<_>>()).execute(&app.db).await?;
    }
    sqlx::query("delete from cli_login where expires_at < now() - interval '1 day'").execute(&app.db).await.map(drop)
}

/// The computer's name, short and printable.
fn client(name: &str) -> String {
    let name: String = name.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-')).collect();
    let name: String = name.trim().chars().take(64).collect();
    if name.is_empty() { "unknown computer".into() } else { name }
}

/// The secret that the CLI asks with, and the code that a person types. None: too many wait already.
pub async fn start(app: &App, name: &str, version: Option<&str>, ip: Option<String>) -> anyhow::Result<Option<(String, String)>> {
    if let Err(e) = prune(app).await {
        tracing::warn!("Old sign-ins of the CLI: {e}");
    }
    let waiting: i64 = sqlx::query_scalar("select count(*) from cli_login where status = 'pending' and expires_at > now()").fetch_one(&app.db).await?;
    if waiting >= MOST {
        return Ok(None);
    }
    let secret = crate::common::ids::token(43);
    for left in (0..6).rev() {
        // No vowels, so no words, and nothing that looks like something else.
        let code = format!("{}-{}", random_of(b"BCDFGHJKLMNPQRSTVWXZ", 4), random_of(b"23456789", 4));
        let made = sqlx::query(
            "insert into cli_login (id, device_code_hash, user_code, client, version, ip, expires_at) values ($1, $2, $3, $4, $5, $6, now() + make_interval(secs => $7))",
        )
        .bind(new_id())
        .bind(sha256_hex(&secret))
        .bind(&code)
        .bind(client(name))
        .bind(version.map(|v| v.chars().take(40).collect::<String>()))
        .bind(&ip)
        .bind(LASTS as f64)
        .execute(&app.db)
        .await;
        match made {
            Ok(_) => return Ok(Some((secret, code))),
            // The same code is taken: another one.
            Err(_) if left > 0 => {}
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!("the last try returns")
}

/// What the CLI hears: (state, answer). None: there is no such sign-in, or it was used.
pub async fn poll(app: &App, secret: &str) -> sqlx::Result<Option<(&'static str, Value)>> {
    #[derive(FromRow)]
    struct Row {
        id: String,
        status: String,
        expires_at: DateTime<Utc>,
        token: Option<String>,
        user_id: Option<String>,
        organization_id: Option<String>,
    }
    let row: Option<Row> = sqlx::query_as("select id, status, expires_at, token, user_id, organization_id from cli_login where device_code_hash = $1")
        .bind(sha256_hex(secret))
        .fetch_optional(&app.db)
        .await?;
    let Some(r) = row else { return Ok(None) };
    let plain = |state: &'static str| Some((state, json!({ "status": state })));
    match r.status.as_str() {
        "spent" => return Ok(None),
        "denied" => {
            // It is said once.
            sqlx::query("delete from cli_login where id = $1").bind(&r.id).execute(&app.db).await?;
            return Ok(plain("denied"));
        }
        _ if r.expires_at <= Utc::now() => return Ok(plain("expired")),
        "approved" => {}
        _ => return Ok(plain("pending")),
    }
    // Only one question takes the token, also when two come at once.
    let taken = sqlx::query("update cli_login set status = 'spent', token = null where id = $1 and status = 'approved'").bind(&r.id).execute(&app.db).await?.rows_affected() == 1;
    let (Some(token), true) = (r.token.and_then(|t| app.cipher.decrypt(&t)), taken) else { return Ok(None) };
    let who: Option<(String, String, String, String)> = sqlx::query_as("select u.name, u.email, o.id, o.name from \"user\" u, organization o where u.id = $1 and o.id = $2")
        .bind(r.user_id)
        .bind(r.organization_id)
        .fetch_optional(&app.db)
        .await?;
    let Some((name, email, id, organization)) = who else { return Ok(None) };
    // It was taken: now it lasts until someone revokes it.
    sqlx::query("update api_token set expires_at = null where token_hash = $1").bind(sha256_hex(&token)).execute(&app.db).await?;
    Ok(Some(("approved", json!({ "status": "approved", "token": token, "user": { "name": name, "email": email }, "organization": { "id": id, "name": organization } }))))
}

#[cfg(test)]
mod tests {
    #[test]
    fn names() {
        assert_eq!((super::client(" Zoë's <laptop>\n"), super::client("\u{0}")), ("Zoës laptop".into(), "unknown computer".into()));
    }
}
