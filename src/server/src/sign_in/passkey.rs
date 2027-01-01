//! Passkeys (WebAuthn). The checks are those of the specification's "verifying an assertion" and
//! "registering a credential", for a site that does not ask who made the device: no attestation.

use std::time::Duration;

use axum::{extract::Query, http::StatusCode};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::{DateTime, Utc};
use ciborium::Value as Cbor;
use p256::ecdsa::signature::Verifier;
use rsa::pkcs1v15;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::FromRow;

use super::{
    Ctx, Input, Refused, Reply, Result, cookies, password_allowed,
    sessions::{self, New, User, kept},
};
use crate::{api::iso_opt, common::ids};

/// The cookie that ties an answer to its question, and how long that may take.
const CHALLENGE: &str = "better-auth-passkey";
const LIFETIME: chrono::Duration = chrono::Duration::minutes(5);

#[derive(Debug, Clone, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Passkey {
    id: String,
    name: Option<String>,
    public_key: String,
    user_id: String,
    #[serde(rename = "credentialID")]
    credential_id: String,
    counter: i32,
    device_type: String,
    backed_up: bool,
    transports: Option<String>,
    aaguid: Option<String>,
    #[serde(serialize_with = "iso_opt")]
    created_at: Option<DateTime<Utc>>,
}

const PASSKEY: &str = "select id, name, public_key, user_id, credential_id, counter, device_type, backed_up, transports, aaguid, created_at from passkey";

async fn of_user(ctx: &Ctx, user_id: &str) -> Result<Vec<Passkey>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!("{PASSKEY} where user_id = $1 order by created_at"))).bind(user_id).fetch_all(&ctx.app.db).await?)
}

fn described(all: &[Passkey]) -> Vec<Value> {
    let one = |p: &Passkey| {
        let transports: Vec<&str> = p.transports.as_deref().unwrap_or_default().split(',').filter(|t| !t.is_empty()).collect();
        json!({ "id": p.credential_id, "type": "public-key", "transports": transports })
    };
    all.iter().map(one).collect()
}

/// What an answer must be for.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asked {
    r#type: String,
    expected_challenge: String,
    user_data: Whom,
}

#[derive(Serialize, Deserialize)]
struct Whom {
    id: String,
}

async fn ask(ctx: &mut Ctx, kind: &str, user_id: &str) -> Result<String> {
    let challenge = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let name = ids::token(32);
    let asked = Asked { r#type: kind.into(), expected_challenge: challenge.clone(), user_data: Whom { id: user_id.into() } };
    kept::put(&ctx.app.db, &name, &serde_json::to_string(&asked)?, LIFETIME).await?;
    ctx.jar.sign(CHALLENGE, &name, Some(LIFETIME.num_seconds()));
    Ok(challenge)
}

/// What was asked in this browser: used once.
async fn asked(ctx: &mut Ctx, kind: &str) -> Result<Asked> {
    let lost = || Refused::bad("CHALLENGE_NOT_FOUND", "Challenge not found");
    let name = ctx.jar.get(CHALLENGE).ok_or_else(lost)?;
    ctx.jar.remove(CHALLENGE);
    let value = kept::take(&ctx.app.db, &name).await?.ok_or_else(lost)?;
    let asked: Asked = serde_json::from_str(&value)?;
    if asked.r#type == kind { Ok(asked) } else { Err(lost()) }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    authenticator_attachment: Option<String>,
    name: Option<String>,
}

pub async fn register_options(mut ctx: Ctx, Query(options): Query<Options>) -> Result<Reply> {
    let me = ctx.fresh_session().await?;
    let user = User::by_id(&ctx.app.db, &me.user_id).await?.ok_or_else(|| Refused::unauthorized("UNAUTHORIZED", "Unauthorized"))?;
    let have = described(&of_user(&ctx, &user.id).await?);
    let challenge = ask(&mut ctx, "registration", &user.id).await?;
    let mut selection = json!({ "residentKey": "preferred", "userVerification": "preferred", "requireResidentKey": false });
    if let Some(kind) = options.authenticator_attachment.filter(|k| k == "platform" || k == "cross-platform") {
        selection["authenticatorAttachment"] = kind.into();
    }
    let rp = json!({ "name": "Serve", "id": ctx.addresses.name(&ctx.headers) });
    Ok(ctx.json(json!({
        "challenge": challenge,
        "rp": rp,
        "user": { "id": URL_SAFE_NO_PAD.encode(ids::token(32)), "name": options.name.unwrap_or_else(|| user.email.clone()), "displayName": user.email },
        "pubKeyCredParams": [{ "alg": ED25519, "type": "public-key" }, { "alg": ES256, "type": "public-key" }, { "alg": RS256, "type": "public-key" }],
        "timeout": 60000,
        "attestation": "none",
        "excludeCredentials": have,
        "authenticatorSelection": selection,
        "extensions": { "credProps": true },
        "hints": [],
    })))
}

pub async fn sign_in_options(mut ctx: Ctx) -> Result<Reply> {
    // Someone signed in proves it is them; anyone else is known by the passkey they choose.
    let session = sessions::read(&mut ctx).await?;
    let user_id = session.map(|s| s.user_id).unwrap_or_default();
    let have = if user_id.is_empty() { Vec::new() } else { described(&of_user(&ctx, &user_id).await?) };
    let challenge = ask(&mut ctx, "authentication", &user_id).await?;
    let mut body = json!({ "rpId": ctx.addresses.name(&ctx.headers), "challenge": challenge, "timeout": 60000, "userVerification": "preferred" });
    if !have.is_empty() {
        body["allowCredentials"] = have.into();
    }
    Ok(ctx.json(body))
}

/// What a browser answers, for both.
#[derive(Deserialize)]
struct Credential {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    response: Response,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    #[serde(rename = "clientDataJSON")]
    client_data: String,
    attestation_object: Option<String>,
    authenticator_data: Option<String>,
    signature: Option<String>,
    #[serde(default)]
    transports: Vec<String>,
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
}

fn decode(text: &str) -> anyhow::Result<Vec<u8>> {
    Ok(URL_SAFE_NO_PAD.decode(text.trim_end_matches('='))?)
}

/// The browser's part: made for this question, on one of the dashboard's own addresses.
fn check_client(ctx: &Ctx, answer: &Credential, asked: &Asked, kind: &str) -> anyhow::Result<Vec<u8>> {
    let raw = decode(&answer.response.client_data)?;
    let data: ClientData = serde_json::from_slice(&raw)?;
    anyhow::ensure!(answer.kind == "public-key", "not a public key");
    anyhow::ensure!(data.kind == kind, "made for {}", data.kind);
    anyhow::ensure!(data.challenge == asked.expected_challenge, "another challenge");
    anyhow::ensure!(ctx.addresses.origins.contains(&data.origin), "made on {}", data.origin);
    Ok(raw)
}

/// The device's part.
struct DeviceData {
    counter: u32,
    is_shared: bool,
    is_backed_up: bool,
    /// A new passkey: the model of its device, its id and its public key as COSE.
    new: Option<(String, Vec<u8>, Vec<u8>)>,
}

fn read_device(bytes: &[u8], rp: &str) -> anyhow::Result<DeviceData> {
    let short = || anyhow::anyhow!("the device's data is too short");
    let (head, rest) = bytes.split_at_checked(37).ok_or_else(short)?;
    anyhow::ensure!(head[..32] == Sha256::digest(rp.as_bytes())[..], "made for another address");
    let flags = head[32];
    anyhow::ensure!(flags & 0x01 != 0, "nobody was there");
    let counter = u32::from_be_bytes(head[33..37].try_into()?);
    let new = if flags & 0x40 == 0 {
        None
    } else {
        let (model, rest) = rest.split_at_checked(16).ok_or_else(short)?;
        let (length, rest) = rest.split_at_checked(2).ok_or_else(short)?;
        let (id, mut rest) = rest.split_at_checked(u16::from_be_bytes(length.try_into()?).into()).ok_or_else(short)?;
        let before = rest;
        // Extensions may follow: the key is as long as its own CBOR.
        let _: Cbor = ciborium::from_reader(&mut rest)?;
        let key = &before[..before.len() - rest.len()];
        let m = hex::encode(model);
        Some((format!("{}-{}-{}-{}-{}", &m[..8], &m[8..12], &m[12..16], &m[16..20], &m[20..]), id.to_vec(), key.to_vec()))
    };
    Ok(DeviceData { counter, is_shared: flags & 0x08 != 0, is_backed_up: flags & 0x10 != 0, new })
}

const ED25519: i64 = -8;
const ES256: i64 = -7;
const RS256: i64 = -257;

/// Checks a signature with a COSE public key.
fn check_signature(key: &[u8], message: &[u8], signature: &[u8]) -> anyhow::Result<()> {
    let key: Cbor = ciborium::from_reader(key)?;
    let map = key.as_map().ok_or_else(|| anyhow::anyhow!("the public key is not a map"))?;
    let field = |label: i64| map.iter().find(|(k, _)| k.as_integer().is_some_and(|k| i128::from(k) == i128::from(label))).map(|(_, v)| v);
    let bytes = |label: i64| field(label).and_then(Cbor::as_bytes).map(Vec::as_slice).ok_or_else(|| anyhow::anyhow!("the public key has no {label}"));
    let number = |label: i64| field(label).and_then(Cbor::as_integer).map(i128::from);
    match number(3).unwrap_or_default().try_into().unwrap_or(0) {
        ES256 => {
            anyhow::ensure!(number(-1) == Some(1), "not a P-256 key");
            let (x, y) = (bytes(-2)?, bytes(-3)?);
            anyhow::ensure!(x.len() == 32 && y.len() == 32, "a P-256 key has two numbers of 32 bytes");
            let point = p256::EncodedPoint::from_affine_coordinates(x.into(), y.into(), false);
            p256::ecdsa::VerifyingKey::from_encoded_point(&point)?.verify(message, &p256::ecdsa::Signature::from_der(signature)?)?;
        }
        ED25519 => {
            anyhow::ensure!(number(-1) == Some(6), "not an Ed25519 key");
            let key = ed25519_dalek::VerifyingKey::from_bytes(bytes(-2)?.try_into()?)?;
            key.verify_strict(message, &ed25519_dalek::Signature::from_slice(signature)?)?;
        }
        RS256 => {
            let key = rsa::RsaPublicKey::new(rsa::BigUint::from_bytes_be(bytes(-1)?), rsa::BigUint::from_bytes_be(bytes(-2)?))?;
            pkcs1v15::VerifyingKey::<Sha256>::new(key).verify(message, &pkcs1v15::Signature::try_from(signature)?)?;
        }
        other => anyhow::bail!("passkeys of kind {other} are not known"),
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct Register {
    response: Credential,
    name: Option<String>,
}

pub async fn register(mut ctx: Ctx, Input(input): Input<Register>) -> Result<Reply> {
    let me = ctx.fresh_session().await?;
    let asked = asked(&mut ctx, "registration").await?;
    if asked.user_data.id != me.user_id {
        return Err(Refused::unauthorized("YOU_ARE_NOT_ALLOWED_TO_REGISTER_THIS_PASSKEY", "You are not allowed to register this passkey"));
    }
    let answer = input.response;
    let read = || -> anyhow::Result<_> {
        check_client(&ctx, &answer, &asked, "webauthn.create")?;
        let object = decode(answer.response.attestation_object.as_deref().unwrap_or_default())?;
        let object: Cbor = ciborium::from_reader(object.as_slice())?;
        let data = object.as_map().and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some("authData"))).and_then(|(_, v)| v.as_bytes());
        let device = read_device(data.ok_or_else(|| anyhow::anyhow!("no device data"))?, &ctx.addresses.name(&ctx.headers))?;
        let (model, id, key) = device.new.clone().ok_or_else(|| anyhow::anyhow!("no new passkey"))?;
        anyhow::ensure!(decode(&answer.id)? == id, "another passkey's id");
        // A key this version can check later: its form is looked at with a signature that is wrong.
        let known: Cbor = ciborium::from_reader(key.as_slice())?;
        let kind = known.as_map().and_then(|m| m.iter().find(|(k, _)| k.as_integer().is_some_and(|k| i128::from(k) == 3))).and_then(|(_, v)| v.as_integer()).map(i128::from);
        anyhow::ensure!(kind.is_some_and(|k| [ES256, ED25519, RS256].into_iter().any(|x| i128::from(x) == k)), "a kind of key that was not asked for");
        Ok((device, model, id, key))
    };
    let (device, model, id, key) = read().map_err(|e| {
        tracing::warn!("A passkey was refused: {e:#}");
        Refused::bad("FAILED_TO_VERIFY_REGISTRATION", "Failed to verify registration")
    })?;
    let transports: Vec<String> = answer.response.transports.into_iter().filter(|t| t.len() < 20 && t.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')).take(8).collect();
    let saved: Option<Passkey> = sqlx::query_as(
        "insert into passkey (id, name, public_key, user_id, credential_id, counter, device_type, backed_up, transports, aaguid, created_at)
         select $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now() where not exists (select from passkey where credential_id = $5)
         returning id, name, public_key, user_id, credential_id, counter, device_type, backed_up, transports, aaguid, created_at",
    )
    .bind(ids::token(32))
    .bind(input.name.as_deref().map(str::trim).filter(|n| !n.is_empty()))
    .bind(STANDARD.encode(key))
    .bind(&me.user_id)
    .bind(URL_SAFE_NO_PAD.encode(id))
    .bind(i32::try_from(device.counter).unwrap_or(i32::MAX))
    .bind(if device.is_shared { "multiDevice" } else { "singleDevice" })
    .bind(device.is_backed_up)
    .bind(transports.join(","))
    .bind(model)
    .fetch_optional(&ctx.app.db)
    .await?;
    let saved = saved.ok_or_else(|| Refused::bad("PREVIOUSLY_REGISTERED", "Previously registered"))?;
    Ok(ctx.json(json!(saved)))
}

#[derive(Deserialize)]
pub struct SignIn {
    response: Credential,
}

pub async fn sign_in(mut ctx: Ctx, Input(input): Input<SignIn>) -> Result<Reply> {
    let app = ctx.app.clone();
    // A passkey is a way in of its own: with only single sign-on allowed, it is refused like a password.
    if !password_allowed(&app).await? {
        return Err(Refused::forbidden("PASSKEY_SIGN_IN_OFF", "Passkey sign-in is turned off with password sign-in. Use single sign-on instead."));
    }
    if app.attempts.too_many(format!("passkey:{}", ctx.who()), 30, Duration::from_secs(15 * 60)) {
        return Err(Refused::too_many("Too many sign-in attempts. Try again in 15 minutes."));
    }
    let asked = asked(&mut ctx, "authentication").await?;
    let answer = input.response;
    let passkey: Passkey = sqlx::query_as(sqlx::AssertSqlSafe(format!("{PASSKEY} where credential_id = $1")))
        .bind(answer.id.trim_end_matches('='))
        .fetch_optional(&app.db)
        .await?
        .ok_or_else(|| Refused::unauthorized("PASSKEY_NOT_FOUND", "Passkey not found"))?;
    let check = || -> anyhow::Result<u32> {
        let client = check_client(&ctx, &answer, &asked, "webauthn.get")?;
        let device = decode(answer.response.authenticator_data.as_deref().unwrap_or_default())?;
        let data = read_device(&device, &ctx.addresses.name(&ctx.headers))?;
        let signature = decode(answer.response.signature.as_deref().unwrap_or_default())?;
        let message = [device.as_slice(), &Sha256::digest(client)].concat();
        check_signature(&STANDARD.decode(&passkey.public_key)?, &message, &signature)?;
        // A device that counts its uses never goes back: a lower number is a copy of it.
        let before = u32::try_from(passkey.counter)?;
        anyhow::ensure!((data.counter == 0 && before == 0) || data.counter > before, "the counter went from {before} to {}", data.counter);
        Ok(data.counter)
    };
    let counter = check().map_err(|e| {
        tracing::warn!("A passkey sign-in was refused: {e:#}");
        Refused::unauthorized("AUTHENTICATION_FAILED", "Authentication failed")
    })?;
    sqlx::query("update passkey set counter = $2 where id = $1").bind(&passkey.id).bind(i32::try_from(counter).unwrap_or(i32::MAX)).execute(&app.db).await?;
    let user = User::by_id(&app.db, &passkey.user_id).await?.ok_or_else(|| Refused::new(StatusCode::UNAUTHORIZED, "USER_NOT_FOUND", "User not found"))?;
    // Signed in already (confirming it is you): the new session takes the old one's place.
    let before = match ctx.jar.get(cookies::SESSION) {
        Some(token) => sessions::by_token(&app.db, &token).await?.filter(|s| s.user_id == user.id),
        None => None,
    };
    let session = sessions::start(&mut ctx, &user.id, New { replaces: before.as_ref(), ..New::default() }).await?;
    Ok(ctx.json(json!({ "session": session, "user": user })))
}

pub async fn list(mut ctx: Ctx) -> Result<Reply> {
    let me = ctx.session().await?;
    let all = of_user(&ctx, &me.user_id).await?;
    Ok(ctx.json(json!(all)))
}

#[derive(Deserialize)]
pub struct Named {
    id: String,
    #[serde(default)]
    name: String,
}

fn not_theirs() -> Refused {
    Refused::new(StatusCode::NOT_FOUND, "PASSKEY_NOT_FOUND", "Passkey not found")
}

pub async fn rename(mut ctx: Ctx, Input(input): Input<Named>) -> Result<Reply> {
    let me = ctx.session().await?;
    let name = input.name.trim();
    if name.is_empty() {
        return Err(Refused::bad("VALIDATION_ERROR", "Enter a name"));
    }
    let saved: Option<Passkey> = sqlx::query_as(
        "update passkey set name = $3 where id = $1 and user_id = $2
         returning id, name, public_key, user_id, credential_id, counter, device_type, backed_up, transports, aaguid, created_at",
    )
    .bind(&input.id)
    .bind(&me.user_id)
    .bind(name)
    .fetch_optional(&ctx.app.db)
    .await?;
    let saved = saved.ok_or_else(not_theirs)?;
    Ok(ctx.json(json!({ "passkey": saved })))
}

pub async fn delete(mut ctx: Ctx, Input(input): Input<Named>) -> Result<Reply> {
    let me = ctx.session().await?;
    let gone = sqlx::query("delete from passkey where id = $1 and user_id = $2").bind(&input.id).bind(&me.user_id).execute(&ctx.app.db).await?;
    if gone.rows_affected() == 0 {
        return Err(not_theirs());
    }
    Ok(ctx.json(json!({ "status": true })))
}

#[cfg(test)]
mod tests {
    use p256::ecdsa::{SigningKey, signature::Signer};

    use super::*;

    fn device(rp: &str, flags: u8, counter: u32, tail: &[u8]) -> Vec<u8> {
        [&Sha256::digest(rp.as_bytes())[..], &[flags], &counter.to_be_bytes(), tail].concat()
    }

    #[test]
    fn reads_a_new_passkey_and_checks_its_signature() {
        let secret = SigningKey::from_slice(&[7; 32]).unwrap();
        let point = secret.verifying_key().to_encoded_point(false);
        let int = |n: i64| Cbor::Integer(n.into());
        let key = Cbor::Map(vec![
            (int(1), int(2)),
            (int(3), int(ES256)),
            (int(-1), int(1)),
            (int(-2), Cbor::Bytes(point.x().unwrap().to_vec())),
            (int(-3), Cbor::Bytes(point.y().unwrap().to_vec())),
        ]);
        let mut cose = Vec::new();
        ciborium::into_writer(&key, &mut cose).unwrap();
        // The model, the id "abc", the key, and an extension after it.
        let tail = [&[0xAB; 16][..], &[0, 3], b"abc", &cose, &[0xA0]].concat();
        let new = read_device(&device("a.test", 0x41 | 0x18, 5, &tail), "a.test").unwrap();
        let (model, id, found) = new.new.unwrap();
        assert_eq!((model.as_str(), id.as_slice(), found.as_slice()), ("abababab-abab-abab-abab-abababababab", b"abc".as_slice(), cose.as_slice()));
        assert!(new.is_shared && new.is_backed_up && new.counter == 5);

        let signature: p256::ecdsa::Signature = secret.sign(b"message");
        let der = signature.to_der();
        assert!(check_signature(&cose, b"message", der.as_bytes()).is_ok());
        assert!(check_signature(&cose, b"massage", der.as_bytes()).is_err());
        assert!(check_signature(&cose, b"message", b"nonsense").is_err() && check_signature(b"", b"", b"").is_err());

        for wrong in [device("b.test", 0x01, 1, &[]), device("a.test", 0x00, 1, &[]), device("a.test", 0x41, 1, &[1, 2, 3]), vec![0; 10]] {
            assert!(read_device(&wrong, "a.test").is_err());
        }
    }
}
