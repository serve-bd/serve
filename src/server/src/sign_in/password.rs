//! Email and password.

use std::{sync::LazyLock, time::Duration};

use axum::extract::{Path, Query};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use unicode_normalization::UnicodeNormalization;
use url::Url;

use super::{
    Ctx, Input, Refused, Reply, Result, cookies, password_allowed,
    sessions::{self, New, User, kept},
    two_factor,
};
use crate::{common::ids, notify::email, variables::vars::encoded};

const MIN: usize = 8;
const MAX: usize = 128;

/// Each check takes 32 MB for a moment: a few at a time, so many sign-ins at once do not fill the memory.
static CHECKS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));

fn derive(password: &str, salt: &str) -> anyhow::Result<[u8; 64]> {
    // better-auth's settings: N 16384, r 16, p 1, and the salt as the text it is saved as.
    let params = scrypt::Params::new(14, 16, 1, 64).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut key = [0; 64];
    scrypt::scrypt(password.nfkc().collect::<String>().as_bytes(), salt.as_bytes(), &params, &mut key).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(key)
}

async fn derived(password: String, salt: String) -> anyhow::Result<[u8; 64]> {
    let _turn = CHECKS.acquire().await?;
    tokio::task::spawn_blocking(move || derive(&password, &salt)).await?
}

/// `<salt>:<key>`, for the database.
pub async fn hash(password: &str) -> anyhow::Result<String> {
    let salt = hex::encode(rand::random::<[u8; 16]>());
    let key = derived(password.into(), salt.clone()).await?;
    Ok(format!("{salt}:{}", hex::encode(key)))
}

pub async fn verify(saved: &str, password: &str) -> anyhow::Result<bool> {
    let Some((salt, key)) = saved.split_once(':') else { return Ok(false) };
    let Ok(key) = hex::decode(key) else { return Ok(false) };
    let given = derived(password.into(), salt.into()).await?;
    Ok(bool::from(given.as_slice().ct_eq(&key)))
}

fn check_length(password: &str) -> Result<()> {
    match password.encode_utf16().count() {
        n if n < MIN => Err(Refused::bad("PASSWORD_TOO_SHORT", "Password too short")),
        n if n > MAX => Err(Refused::bad("PASSWORD_TOO_LONG", "Password too long")),
        _ => Ok(()),
    }
}

async fn saved_password(db: &PgPool, user_id: &str) -> sqlx::Result<Option<String>> {
    let row: Option<Option<String>> =
        sqlx::query_scalar("select password from account where user_id = $1 and provider_id = 'credential' limit 1").bind(user_id).fetch_optional(db).await?;
    Ok(row.flatten())
}

/// Asks for the password again before a change to how the account signs in.
pub async fn confirm(db: &PgPool, user_id: &str, password: &str) -> Result<()> {
    let ok = match saved_password(db, user_id).await? {
        Some(saved) if password.encode_utf16().count() <= MAX => verify(&saved, password).await?,
        _ => false,
    };
    if ok { Ok(()) } else { Err(Refused::bad("INVALID_PASSWORD", "Invalid password")) }
}

/// Saves a password: for an account made through a provider, its first one.
pub async fn save(db: &PgPool, user_id: &str, password: &str) -> Result<()> {
    let hash = hash(password).await?;
    let changed =
        sqlx::query("update account set password = $2, updated_at = now() where user_id = $1 and provider_id = 'credential'").bind(user_id).bind(&hash).execute(db).await?;
    if changed.rows_affected() == 0 {
        sqlx::query("insert into account (id, account_id, provider_id, user_id, password) values ($1, $2, 'credential', $2, $3)")
            .bind(ids::token(32))
            .bind(user_id)
            .bind(&hash)
            .execute(db)
            .await?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignIn {
    email: String,
    password: String,
    remember_me: Option<bool>,
    #[serde(rename = "callbackURL")]
    callback_url: Option<String>,
}

pub async fn sign_in(mut ctx: Ctx, Input(input): Input<SignIn>) -> Result<Reply> {
    let app = ctx.app.clone();
    let email = input.email.trim().to_lowercase();
    // Per email and address, so others cannot lock someone out; the looser limit per email still stops
    // guessing from many addresses.
    let quarter = Duration::from_secs(15 * 60);
    let from_here = app.attempts.too_many(format!("email:{email}|{}", ctx.who()), 10, quarter);
    if app.attempts.too_many(format!("email:{email}"), 100, Duration::from_secs(3600)) || from_here {
        return Err(Refused::too_many("Too many sign-in attempts. Try again in 15 minutes."));
    }
    if !password_allowed(&app).await? {
        return Err(Refused::forbidden("PASSWORD_SIGN_IN_OFF", "Password sign-in is turned off. Use single sign-on instead."));
    }
    ctx.check_url(input.callback_url.as_deref(), "INVALID_CALLBACK_URL", "Invalid callbackURL")?;
    let wrong = || Refused::unauthorized("INVALID_EMAIL_OR_PASSWORD", "Invalid email or password");
    if input.password.encode_utf16().count() > MAX {
        return Err(Refused::bad("PASSWORD_TOO_LONG", "Password too long"));
    }
    let user = User::by_email(&app.db, &email).await?;
    let saved = match &user {
        Some(user) => saved_password(&app.db, &user.id).await?,
        None => None,
    };
    let (Some(user), Some(saved)) = (user, saved) else {
        // As much work as for an account that exists: the time says nothing.
        hash(&input.password).await?;
        return Err(wrong());
    };
    if !verify(&saved, &input.password).await? {
        return Err(wrong());
    }
    let short = input.remember_me == Some(false);
    if user.two_factor_enabled && !two_factor::is_trusted(&mut ctx, &user.id).await? {
        if short {
            ctx.jar.sign(cookies::SHORT, "true", None);
        }
        two_factor::ask(&mut ctx, &user.id, None).await?;
        return Ok(ctx.json(json!({ "twoFactorRedirect": true, "twoFactorMethods": ["totp"] })));
    }
    let session = sessions::start(&mut ctx, &user.id, New { short, ..New::default() }).await?;
    let mut body = json!({ "redirect": input.callback_url.is_some(), "token": session.token, "user": user });
    if let Some(url) = input.callback_url {
        body["url"] = url.into();
    }
    Ok(ctx.json(body))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskReset {
    email: String,
    redirect_to: Option<String>,
}

pub async fn request_reset(ctx: Ctx, Input(input): Input<AskReset>) -> Result<Reply> {
    let app = ctx.app.clone();
    let email = input.email.trim().to_lowercase();
    let quarter = Duration::from_secs(15 * 60);
    if app.attempts.too_many(format!("reset:{}", ctx.who()), 5, quarter) || app.attempts.too_many(format!("reset:{email}"), 5, quarter) {
        return Err(Refused::too_many("Too many reset requests. Try again in 15 minutes."));
    }
    if !email.contains('@') {
        return Err(Refused::bad("INVALID_EMAIL", "Invalid email"));
    }
    ctx.check_url(input.redirect_to.as_deref(), "INVALID_REDIRECT_URL", "Invalid redirectURL")?;
    if let Some(user) = User::by_email(&app.db, &email).await? {
        let token = ids::token(24);
        kept::put(&app.db, &format!("reset-password:{token}"), &user.id, chrono::Duration::hours(1)).await?;
        let to = input.redirect_to.as_deref().map(encoded).unwrap_or_default();
        let url = format!("{}/api/auth/reset-password/{token}?callbackURL={to}", ctx.addresses.base(&ctx.headers));
        // Sent on the side: neither the answer nor its time says whether the account exists.
        tokio::spawn(async move {
            if let Err(e) = email::password_reset(&app, &user.email, &user.name, &url).await {
                tracing::error!("Password reset email failed: {e:#}");
            }
        });
    }
    Ok(ctx.json(json!({ "status": true, "message": "If this email exists in our system, check your email for the reset link" })))
}

#[derive(Deserialize)]
pub struct Back {
    #[serde(rename = "callbackURL")]
    callback_url: Option<String>,
}

/// The link in the email: goes on to the page that asks for the new password.
pub async fn open_reset(ctx: Ctx, Path(token): Path<String>, Query(back): Query<Back>) -> Result<Reply> {
    let page = back.callback_url.filter(|u| !u.is_empty()).unwrap_or_else(|| "/reset-password".into());
    ctx.check_url(Some(&page), "INVALID_CALLBACK_URL", "Invalid callbackURL")?;
    let valid = kept::peek(&ctx.app.db, &format!("reset-password:{token}")).await?.is_some();
    let query = if valid { ("token", token.as_str()) } else { ("error", "INVALID_TOKEN") };
    let to = with_query(&ctx, &page, &[query]);
    Ok(ctx.redirect(to))
}

/// An address with these query values set.
pub fn with_query(ctx: &Ctx, url: &str, values: &[(&str, &str)]) -> String {
    let base = Url::parse(&ctx.addresses.base(&ctx.headers)).ok();
    let Some(mut url) = Url::options().base_url(base.as_ref()).parse(url).ok() else { return "/".into() };
    let kept: Vec<(String, String)> = url.query_pairs().filter(|(k, _)| values.iter().all(|(name, _)| k != name)).map(|(k, v)| (k.into(), v.into())).collect();
    url.query_pairs_mut().clear().extend_pairs(kept).extend_pairs(values);
    url.into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reset {
    new_password: String,
    token: Option<String>,
}

pub async fn reset(ctx: Ctx, Input(input): Input<Reset>) -> Result<Reply> {
    check_length(&input.new_password)?;
    let invalid = || Refused::bad("INVALID_TOKEN", "Invalid token");
    let token = input.token.filter(|t| !t.is_empty()).ok_or_else(invalid)?;
    let db = &ctx.app.db;
    let user_id = kept::take(db, &format!("reset-password:{token}")).await?.ok_or_else(invalid)?;
    let user = User::by_id(db, &user_id).await?.ok_or_else(|| Refused::bad("USER_NOT_FOUND", "User not found"))?;
    save(db, &user.id, &input.new_password).await?;
    // Signs out everywhere, in case the old password was known to someone else.
    sessions::end_all(db, &user.id).await?;
    Ok(ctx.json(json!({ "status": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    new_password: String,
    current_password: String,
    #[serde(default)]
    revoke_other_sessions: bool,
}

pub async fn change(mut ctx: Ctx, Input(input): Input<Change>) -> Result<Reply> {
    let me = ctx.session().await?;
    check_length(&input.new_password)?;
    let db = ctx.app.db.clone();
    if saved_password(&db, &me.user_id).await?.is_none() {
        return Err(Refused::bad("CREDENTIAL_ACCOUNT_NOT_FOUND", "Credential account not found"));
    }
    confirm(&db, &me.user_id, &input.current_password).await?;
    save(&db, &me.user_id, &input.new_password).await?;
    let mut token = Value::Null;
    if input.revoke_other_sessions {
        let short = ctx.jar.get(cookies::SHORT).is_some();
        let new = sessions::start(&mut ctx, &me.user_id, New { short, replaces: Some(&me) }).await?;
        sqlx::query("delete from session where user_id = $1 and id <> $2").bind(&me.user_id).bind(&new.id).execute(&db).await?;
        token = new.token.into();
    }
    let user = User::by_id(&db, &me.user_id).await?;
    Ok(ctx.json(json!({ "token": token, "user": user })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn passwords() {
        // Made by better-auth's hashPassword("pässwörd ✓").
        let old = include_str!("../../tests/password-hash.txt").trim();
        assert!(verify(old, "pässwörd ✓").await.unwrap());
        assert!(!verify(old, "passwörd ✓").await.unwrap());
        let new = hash("a").await.unwrap();
        assert!(verify(&new, "a").await.unwrap() && !verify("nonsense", "a").await.unwrap() && !verify("a:zz", "a").await.unwrap());
        assert!(check_length("1234567").is_err() && check_length("12345678").is_ok() && check_length(&"x".repeat(129)).is_err());
    }
}
