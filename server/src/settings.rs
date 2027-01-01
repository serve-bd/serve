use serde_json::{Map, Value};
use sqlx::PgPool;

use sqlx::Result;

/// One instance setting (table `setting`); None when it still has its default.
pub async fn get(db: &PgPool, key: &str) -> Result<Option<Value>> {
    sqlx::query_scalar("select value from setting where key = $1").bind(key).fetch_optional(db).await
}

/// Saves one; None goes back to its default.
pub async fn save<'e>(db: impl sqlx::PgExecutor<'e>, key: &str, value: Option<&Value>) -> sqlx::Result<()> {
    let query = match value {
        Some(value) => {
            sqlx::query("insert into setting (key, value) values ($1, $2) on conflict (key) do update set value = excluded.value, updated_at = now()").bind(key).bind(value)
        }
        None => sqlx::query("delete from setting where key = $1").bind(key),
    };
    query.execute(db).await.map(drop)
}

/// Saves several at once; null goes back to the default.
pub async fn save_all(db: &PgPool, values: &[(&str, Value)]) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    for (key, value) in values {
        save(&mut *tx, key, Some(value).filter(|v| !v.is_null())).await?;
    }
    tx.commit().await
}

/// One that is text; None when it is empty.
pub async fn text(db: &PgPool, key: &str) -> Result<Option<String>> {
    Ok(get(db, key).await?.and_then(|v| v.as_str().map(str::to_owned)).filter(|v| !v.is_empty()))
}

/// One that is true or false.
pub async fn is_on(db: &PgPool, key: &str) -> Result<bool> {
    Ok(get(db, key).await? == Some(Value::Bool(true)))
}

pub async fn root_organization(db: &PgPool) -> Result<Option<String>> {
    Ok(get(db, "rootOrganizationId").await?.and_then(|v| v.as_str().map(str::to_owned)))
}

pub struct ApiSettings {
    pub enabled: bool,
    pub rate_limit: i64,
}

pub async fn api(db: &PgPool) -> Result<ApiSettings> {
    let rows: Vec<(String, Value)> = sqlx::query_as("select key, value from setting where key in ('apiEnabled', 'apiRateLimit')").fetch_all(db).await?;
    let of = |key: &str| rows.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    Ok(ApiSettings { enabled: of("apiEnabled").and_then(Value::as_bool).unwrap_or(true), rate_limit: of("apiRateLimit").and_then(Value::as_i64).unwrap_or(200) })
}

/// Several settings at once; one that still has its default is missing.
pub async fn many(db: &PgPool, keys: &[String]) -> Result<Map<String, Value>> {
    let rows: Vec<(String, Value)> = sqlx::query_as("select key, value from setting where key = any($1)").bind(keys).fetch_all(db).await?;
    Ok(rows.into_iter().collect())
}

/// The dashboard's public address, without a final slash.
pub async fn public_base_url(db: &PgPool) -> Result<String> {
    let s = many(db, &["dashboardDomain", "dashboardHttps", "dashboardTunnelId"].map(str::to_owned)).await?;
    let text = |key: &str| s.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
    if let Some(domain) = text("dashboardDomain") {
        let secure = s.get("dashboardHttps") != Some(&Value::Bool(false)) || text("dashboardTunnelId").is_some();
        return Ok(format!("{}://{domain}", if secure { "https" } else { "http" }));
    }
    let url = std::env::var("BETTER_AUTH_URL").unwrap_or_else(|_| "http://localhost:3000".into());
    Ok(url.strip_suffix('/').unwrap_or(&url).to_owned())
}

/// Whether Serve can send email.
pub async fn email_configured(db: &PgPool) -> Result<bool> {
    Ok(get(db, "email").await?.is_some_and(|e| is_email(&e)))
}

pub fn is_email(saved: &Value) -> bool {
    matches!(saved["provider"].as_str(), Some("smtp" | "resend" | "postmark"))
}
