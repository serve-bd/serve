//! Codes from an authenticator app, and backup codes for when it is lost.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{KeyInit as _, XChaCha20Poly1305, XNonce, aead::Aead};
use chrono::{DateTime, Duration, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use subtle::ConstantTimeEq;
use totp_rs::{Algorithm, TOTP};

use super::{
    Ctx, Input, Refused, Reply, Result, cookies, password,
    sessions::{self, New, Session, User, kept},
    sso,
};
use crate::{common::ids, variables::vars::encoded};

/// A sign-in that waits for a code.
const PENDING: &str = "two_factor";
const PENDING_LIFETIME: Duration = Duration::minutes(10);
/// A device that asked not to be asked again.
const TRUSTED: &str = "trust_device";
const TRUSTED_LIFETIME: Duration = Duration::days(30);
/// Wrong codes before a sign-in starts again, and before the account waits.
const TRIES: i64 = 5;
const ACCOUNT_TRIES: i32 = 10;

/// better-auth's sealed values: XChaCha20-Poly1305 with the hash of the secret, as hex with the nonce first.
struct Sealer(XChaCha20Poly1305);

impl Sealer {
    fn new(secret: &str) -> Self {
        Self(XChaCha20Poly1305::new(&Sha256::digest(secret.as_bytes())))
    }

    fn seal(&self, text: &str) -> anyhow::Result<String> {
        let nonce = rand::random::<[u8; 24]>();
        let sealed = self.0.encrypt(&XNonce::from(nonce), text.as_bytes()).map_err(|_| anyhow::anyhow!("The value could not be sealed"))?;
        Ok(hex::encode(nonce) + &hex::encode(sealed))
    }

    fn open(&self, sealed: &str) -> anyhow::Result<String> {
        let bytes = hex::decode(sealed)?;
        let (nonce, data) = bytes.split_first_chunk::<24>().ok_or_else(|| anyhow::anyhow!("A sealed value is too short"))?;
        let text = self.0.decrypt(&XNonce::from(*nonce), data).map_err(|_| anyhow::anyhow!("A two-factor secret was made with another BETTER_AUTH_SECRET"))?;
        Ok(String::from_utf8(text)?)
    }
}

#[derive(FromRow)]
struct Saved {
    id: String,
    secret: String,
    backup_codes: String,
    verified: bool,
    locked_until: Option<DateTime<Utc>>,
}

async fn saved(ctx: &Ctx, user_id: &str) -> Result<Option<Saved>> {
    Ok(sqlx::query_as("select id, secret, backup_codes, verified, locked_until from two_factor where user_id = $1").bind(user_id).fetch_optional(&ctx.app.db).await?)
}

fn new_codes() -> Vec<String> {
    (0..10).map(|_| ids::token(10)).map(|c| format!("{}-{}", &c[..5], &c[5..])).collect()
}

fn totp(secret: &str) -> anyhow::Result<TOTP> {
    // The code before and the one after count too: clocks differ.
    Ok(TOTP::new_unchecked(Algorithm::SHA1, 6, 1, 30, secret.as_bytes().to_vec()))
}

/// What an authenticator app reads from the QR code.
fn uri(secret: &str, email: &str) -> String {
    let secret = base32(secret.as_bytes());
    format!("otpauth://totp/Serve:{}?secret={secret}&issuer=Serve&digits=6&period=30", encoded(email))
}

fn base32(bytes: &[u8]) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    for chunk in bytes.chunks(5) {
        let mut block = [0; 8];
        block[3..3 + chunk.len()].copy_from_slice(chunk);
        let bits = u64::from_be_bytes(block);
        for i in 0..(chunk.len() * 8).div_ceil(5) {
            out.push(char::from(LETTERS[(bits >> (35 - 5 * i)) as usize & 31]));
        }
    }
    out
}

/* Trusted devices and pending sign-ins */

fn device_mark(secret: &str, user_id: &str, id: &str) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).expect("a key of any length");
    mac.update(format!("{user_id}!{id}").as_bytes());
    URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

async fn trust(ctx: &mut Ctx, user_id: &str) -> Result<()> {
    let id = format!("trust-device-{}", ids::token(32));
    kept::put(&ctx.app.db, &id, user_id, TRUSTED_LIFETIME).await?;
    let mark = device_mark(&ctx.app.auth_secret, user_id, &id);
    ctx.jar.sign(TRUSTED, &format!("{mark}!{id}"), Some(TRUSTED_LIFETIME.num_seconds()));
    Ok(())
}

/// Whether this device does not need a code. Its mark is used once and replaced.
pub async fn is_trusted(ctx: &mut Ctx, user_id: &str) -> Result<bool> {
    let Some(value) = ctx.jar.get(TRUSTED) else { return Ok(false) };
    let valid = match value.split_once('!') {
        Some((mark, id)) if bool::from(mark.as_bytes().ct_eq(device_mark(&ctx.app.auth_secret, user_id, id).as_bytes())) => {
            kept::take(&ctx.app.db, id).await?.as_deref() == Some(user_id)
        }
        _ => false,
    };
    if valid {
        trust(ctx, user_id).await?;
    } else {
        ctx.jar.remove(TRUSTED);
    }
    Ok(valid)
}

/// What a sign-in found at its provider, for when the code is right.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FromProvider {
    pub user_id: String,
    pub provider_id: String,
    pub github_orgs: Vec<String>,
}

/// Starts the wait for a code: the sign-in page then asks for it.
pub async fn ask(ctx: &mut Ctx, user_id: &str, provider: Option<&FromProvider>) -> Result<()> {
    let id = format!("2fa-{}", ids::token(20));
    let db = &ctx.app.db;
    kept::put(db, &id, user_id, PENDING_LIFETIME).await?;
    kept::put(db, &format!("2fa-attempts-{id}"), "0", PENDING_LIFETIME).await?;
    if let Some(found) = provider {
        kept::put(db, &format!("2fa-provider-{id}"), &serde_json::to_string(found)?, PENDING_LIFETIME).await?;
    }
    ctx.jar.sign(PENDING, &id, Some(PENDING_LIFETIME.num_seconds()));
    Ok(())
}

/// Who a code is for: someone signed in who sets it up, or a sign-in that waits for it.
struct Asked {
    user: User,
    session: Option<Session>,
    pending: String,
}

async fn asked(ctx: &mut Ctx) -> Result<Asked> {
    let lost = || Refused::unauthorized("INVALID_TWO_FACTOR_COOKIE", "Invalid two factor cookie");
    if let Some(session) = sessions::read(ctx).await? {
        let user = User::by_id(&ctx.app.db, &session.user_id).await?.ok_or_else(lost)?;
        return Ok(Asked { user, session: Some(session), pending: String::new() });
    }
    let pending = ctx.jar.get(PENDING).ok_or_else(lost)?;
    if ctx.app.attempts.too_many(format!("2fa:{pending}"), 10, std::time::Duration::from_secs(15 * 60)) {
        return Err(Refused::too_many("Too many codes tried. Sign in again in 15 minutes."));
    }
    let user_id = kept::peek(&ctx.app.db, &pending).await?.ok_or_else(lost)?;
    let user = User::by_id(&ctx.app.db, &user_id).await?.ok_or_else(lost)?;
    Ok(Asked { user, session: None, pending })
}

/// Counts a try of a sign-in's code before the code is looked at, so tries at the same time all count.
async fn begin(ctx: &mut Ctx, asked: &Asked, saved: &Saved) -> Result<()> {
    if asked.session.is_some() {
        return Ok(());
    }
    if saved.locked_until.is_some_and(|until| until > Utc::now()) {
        return Err(Refused::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "ACCOUNT_TEMPORARILY_LOCKED",
            "Too many failed verification attempts. Your account is temporarily locked. Please try again later.",
        ));
    }
    let tries: Option<i64> =
        sqlx::query_scalar("update verification set value = (value::int + 1)::text, updated_at = now() where identifier = $1 and expires_at > now() returning value::bigint")
            .bind(format!("2fa-attempts-{}", asked.pending))
            .fetch_optional(&ctx.app.db)
            .await?;
    if tries.is_none_or(|n| n > TRIES) {
        kept::take(&ctx.app.db, &asked.pending).await?;
        ctx.jar.remove(PENDING);
        return Err(Refused::bad("TOO_MANY_ATTEMPTS_REQUEST_NEW_CODE", "Too many attempts. Please request a new code.").with(ctx.jar.clone()));
    }
    Ok(())
}

/// A wrong code: enough of them in a row, over any number of sign-ins, make the account wait 15 minutes.
async fn failed(ctx: &Ctx, asked: &Asked, saved: &Saved) -> Result<()> {
    if asked.session.is_none() {
        sqlx::query(
            "update two_factor set failed_verification_count = failed_verification_count + 1,
               locked_until = case when failed_verification_count + 1 >= $2 then now() + interval '15 minutes' else locked_until end where id = $1",
        )
        .bind(&saved.id)
        .bind(ACCOUNT_TRIES)
        .execute(&ctx.app.db)
        .await?;
    }
    Ok(())
}

/// The right code: someone who signs in gets a session, unless another request already used this one.
async fn passed(ctx: &mut Ctx, asked: Asked, saved: &Saved, trust_device: bool) -> Result<Value> {
    if let Some(session) = asked.session {
        return Ok(json!({ "token": session.token, "user": asked.user }));
    }
    sqlx::query("update two_factor set failed_verification_count = 0, locked_until = null where id = $1").bind(&saved.id).execute(&ctx.app.db).await?;
    let used = kept::take(&ctx.app.db, &asked.pending).await?;
    ctx.jar.remove(PENDING);
    if used.as_deref() != Some(&asked.user.id) {
        return Err(Refused::unauthorized("INVALID_TWO_FACTOR_COOKIE", "Invalid two factor cookie").with(ctx.jar.clone()));
    }
    let short = ctx.jar.get(cookies::SHORT).is_some();
    if let Some(found) = kept::take(&ctx.app.db, &format!("2fa-provider-{}", asked.pending)).await? {
        sso::join_after_code(&ctx.app, &asked.user.id, &serde_json::from_str(&found)?).await?;
    }
    let session = sessions::start(ctx, &asked.user.id, New { short, ..New::default() }).await?;
    if trust_device {
        trust(ctx, &asked.user.id).await?;
    }
    Ok(json!({ "token": session.token, "user": asked.user }))
}

#[derive(Deserialize)]
pub struct Confirm {
    #[serde(default)]
    password: String,
}

pub async fn enable(mut ctx: Ctx, Input(input): Input<Confirm>) -> Result<Reply> {
    let me = ctx.session().await?;
    let db = ctx.app.db.clone();
    password::confirm(&db, &me.user_id, &input.password).await?;
    let user = User::by_id(&db, &me.user_id).await?.ok_or_else(|| Refused::unauthorized("UNAUTHORIZED", "Unauthorized"))?;
    if saved(&ctx, &user.id).await?.is_some_and(|s| s.verified) {
        return Err(Refused::bad("TOTP_ALREADY_ENABLED", "TOTP is already enabled"));
    }
    let sealer = Sealer::new(&ctx.app.auth_secret);
    let (secret, codes) = (ids::token(32), new_codes());
    // Counts once a code from the app was right: until then nobody can lock themself out.
    let mut tx = db.begin().await?;
    sqlx::query("delete from two_factor where user_id = $1").bind(&user.id).execute(&mut *tx).await?;
    sqlx::query("insert into two_factor (id, secret, backup_codes, user_id, verified) values ($1, $2, $3, $4, false)")
        .bind(ids::token(32))
        .bind(sealer.seal(&secret)?)
        .bind(sealer.seal(&serde_json::to_string(&codes)?)?)
        .bind(&user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(ctx.json(json!({ "method": "totp", "totpURI": uri(&secret, &user.email), "backupCodes": codes })))
}

pub async fn disable(mut ctx: Ctx, Input(input): Input<Confirm>) -> Result<Reply> {
    let me = ctx.session().await?;
    let db = ctx.app.db.clone();
    password::confirm(&db, &me.user_id, &input.password).await?;
    let mut tx = db.begin().await?;
    sqlx::query("update \"user\" set two_factor_enabled = false, updated_at = now() where id = $1").bind(&me.user_id).execute(&mut *tx).await?;
    sqlx::query("delete from two_factor where user_id = $1").bind(&me.user_id).execute(&mut *tx).await?;
    tx.commit().await?;
    if let Some((_, id)) = ctx.jar.get(TRUSTED).as_deref().and_then(|v| v.split_once('!')) {
        kept::take(&db, id).await?;
    }
    ctx.jar.remove(TRUSTED);
    let short = ctx.jar.get(cookies::SHORT).is_some();
    sessions::start(&mut ctx, &me.user_id, New { short, replaces: Some(&me) }).await?;
    Ok(ctx.json(json!({ "status": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Code {
    code: String,
    #[serde(default)]
    trust_device: bool,
}

pub async fn verify_code(mut ctx: Ctx, Input(input): Input<Code>) -> Result<Reply> {
    let off = || Refused::bad("TOTP_NOT_ENABLED", "TOTP not enabled");
    let mut asked = asked(&mut ctx).await?;
    let saved = saved(&ctx, &asked.user.id).await?.ok_or_else(off)?;
    if asked.session.is_none() && !saved.verified {
        return Err(off());
    }
    begin(&mut ctx, &asked, &saved).await?;
    let secret = Sealer::new(&ctx.app.auth_secret).open(&saved.secret)?;
    if !totp(&secret)?.check_current(input.code.trim())? {
        failed(&ctx, &asked, &saved).await?;
        return Err(Refused::unauthorized("INVALID_CODE", "Invalid code"));
    }
    if !saved.verified {
        // The first right code turns it on, with a new session: the old one was made without a code.
        let db = ctx.app.db.clone();
        sqlx::query("update two_factor set verified = true where id = $1").bind(&saved.id).execute(&db).await?;
        sqlx::query("update \"user\" set two_factor_enabled = true, updated_at = now() where id = $1").bind(&asked.user.id).execute(&db).await?;
        asked.user.two_factor_enabled = true;
        if let Some(old) = asked.session.take() {
            let short = ctx.jar.get(cookies::SHORT).is_some();
            asked.session = Some(sessions::start(&mut ctx, &asked.user.id, New { short, replaces: Some(&old) }).await?);
        }
    }
    let body = passed(&mut ctx, asked, &saved, input.trust_device).await?;
    Ok(ctx.json(body))
}

pub async fn verify_backup_code(mut ctx: Ctx, Input(input): Input<Code>) -> Result<Reply> {
    let asked = asked(&mut ctx).await?;
    let saved = saved(&ctx, &asked.user.id).await?.ok_or_else(|| Refused::bad("BACKUP_CODES_NOT_ENABLED", "Backup codes aren't enabled"))?;
    begin(&mut ctx, &asked, &saved).await?;
    let sealer = Sealer::new(&ctx.app.auth_secret);
    let mut codes: Vec<String> = serde_json::from_str(&sealer.open(&saved.backup_codes)?)?;
    let given = input.code.trim().as_bytes();
    let Some(i) = codes.iter().position(|c| bool::from(c.as_bytes().ct_eq(given))) else {
        failed(&ctx, &asked, &saved).await?;
        return Err(Refused::unauthorized("INVALID_BACKUP_CODE", "Invalid backup code"));
    };
    codes.remove(i);
    // Used once: of two requests with the same code, the second finds other codes and stops.
    let used = sqlx::query("update two_factor set backup_codes = $2 where id = $1 and backup_codes = $3")
        .bind(&saved.id)
        .bind(sealer.seal(&serde_json::to_string(&codes)?)?)
        .bind(&saved.backup_codes)
        .execute(&ctx.app.db)
        .await?;
    if used.rows_affected() == 0 {
        return Err(Refused::new(axum::http::StatusCode::CONFLICT, "CONFLICT", "Failed to verify backup code. Please try again."));
    }
    let body = passed(&mut ctx, asked, &saved, input.trust_device).await?;
    Ok(ctx.json(body))
}

pub async fn new_backup_codes(mut ctx: Ctx, Input(input): Input<Confirm>) -> Result<Reply> {
    let me = ctx.session().await?;
    password::confirm(&ctx.app.db, &me.user_id, &input.password).await?;
    let codes = new_codes();
    let sealed = Sealer::new(&ctx.app.auth_secret).seal(&serde_json::to_string(&codes)?)?;
    let changed = sqlx::query("update two_factor set backup_codes = $2 where user_id = $1 and verified").bind(&me.user_id).bind(sealed).execute(&ctx.app.db).await?;
    if changed.rows_affected() == 0 {
        return Err(Refused::bad("TWO_FACTOR_NOT_ENABLED", "Two factor isn't enabled"));
    }
    Ok(ctx.json(json!({ "status": true, "backupCodes": codes })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_what_better_auth_sealed() {
        // symmetricEncrypt({ key: "test-secret", data: "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP" }).
        let old = include_str!("../../tests/sealed.txt").trim();
        let sealer = Sealer::new("test-secret");
        assert_eq!(sealer.open(old).unwrap(), "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP");
        assert_eq!(sealer.open(&sealer.seal("x ✓").unwrap()).unwrap(), "x ✓");
        assert!(Sealer::new("other").open(old).is_err() && sealer.open("00").is_err());
    }

    #[test]
    fn codes() {
        // RFC 6238, with its secret as text.
        assert_eq!(totp("12345678901234567890").unwrap().generate(1_111_111_109), "081804");
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32(b"12345678901234567890"), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(uri("foobar", "a@b.test"), "otpauth://totp/Serve:a%40b.test?secret=MZXW6YTBOI&issuer=Serve&digits=6&period=30");
        assert!(new_codes().iter().all(|c| c.len() == 11 && c.as_bytes()[5] == b'-'));
    }
}
