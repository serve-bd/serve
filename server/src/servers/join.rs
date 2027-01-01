//! Servers without a public address connect out to Serve: they keep `ssh -R` open to the listener of the worker,
//! which opens a port for each that leads to its SSH. All else, like deploys, terminals and the private network, uses
//! that port as if it were the server. This is how one joins.

use anyhow::bail;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use rand::RngCore;
use russh::keys::{PublicKey, decode_secret_key};
use serde_json::{Value, json};
use sqlx::FromRow;

use super::keys;
use crate::{
    App,
    common::crypto::{same, sha256_hex},
    machine::sh,
    worker::queue::{Job, enqueue},
};

/// The listener's port, in the worker and on its machine.
pub fn port() -> u16 {
    std::env::var("SERVE_TUNNEL_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(7822)
}

/// One for each server that connects out.
const PORTS: std::ops::RangeInclusive<u16> = 42_000..=42_999;

pub fn free_port(taken: &[i64]) -> Option<u16> {
    PORTS.into_iter().find(|p| !taken.contains(&i64::from(*p)))
}

/* Tokens */

pub fn secret() -> String {
    let mut out = [0; 24];
    rand::rng().fill_bytes(&mut out);
    URL_SAFE_NO_PAD.encode(out)
}

pub fn hashed(token: &str) -> String {
    sha256_hex(token)
}

pub fn is_token(hash: Option<&str>, token: &str) -> bool {
    hash.is_some_and(|h| !h.is_empty() && same(h, &hashed(token)))
}

/// A join command works once, for a day. Only its mark is kept.
pub struct Token {
    pub token: String,
    pub hash: String,
    pub expires_at: String,
}

impl Token {
    pub fn new() -> Self {
        let token = secret();
        Self { hash: hashed(&token), expires_at: (Utc::now() + TimeDelta::hours(24)).to_rfc3339_opts(SecondsFormat::Millis, true), token }
    }
}

pub const USED: &str = "This join command expired or was used already. Create a new one on the server's page in the dashboard.";

/// The server whose command this is. `way`: "tunnel" or "tailscale".
pub async fn server_of(app: &App, way: &str, token: &str) -> sqlx::Result<Option<String>> {
    if !(20..=64).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Ok(None);
    }
    let rows: Vec<(String, Value)> = sqlx::query_as(sqlx::AssertSqlSafe(format!("select id, {way} from server where {way}->>'tokenHash' is not null"))).fetch_all(&app.db).await?;
    let lives = |v: &Value| v["tokenExpiresAt"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok()).is_some_and(|t| t > Utc::now());
    Ok(rows.into_iter().find(|(_, v)| is_token(v["tokenHash"].as_str(), token) && lives(v)).map(|(id, _)| id))
}

/* Joining */

/// What a machine runs, as root, to connect: a key for the way out, Serve's key among those that may sign in, and a
/// service that keeps the connection.
pub fn script(url: &str, user: &str) -> String {
    include_str!("../../data/servers/join-tunnel.sh").replace("'@URL@'", &sh(url)).replace("'@USER@'", &sh(user))
}

/// "<type> <base64>" of a public key's line.
fn plain_key(line: &str) -> Option<String> {
    let mut key = PublicKey::from_openssh(line.trim()).ok()?;
    key.set_comment("");
    Some(key.to_openssh().ok()?.trim().to_owned())
}

/// The listener's own key, made once. Servers keep its public half, so nobody can pass for Serve. The answer: the
/// private one, and the public one's line.
pub async fn host_key(app: &App) -> anyhow::Result<(String, String)> {
    for _ in 0..2 {
        let saved: Option<Value> = sqlx::query_scalar("select value from setting where key = 'tunnelHostKey'").fetch_optional(&app.db).await?;
        if let Some(private) = saved.as_ref().and_then(Value::as_str).and_then(|v| app.cipher.decrypt(v)) {
            let public = decode_secret_key(&private, None).ok().and_then(|k| k.public_key().to_openssh().ok()).and_then(|l| plain_key(&l));
            if let Some(public) = public {
                return Ok((private, public));
            }
        }
        // Two may get here at once: one key is kept, and both use that one.
        let pair = keys::make("", false)?;
        sqlx::query("insert into setting (key, value) values ('tunnelHostKey', $1) on conflict do nothing").bind(json!(app.cipher.encrypt(&pair.private))).execute(&app.db).await?;
    }
    bail!("The tunnel host key in the settings cannot be read.")
}

/// As OpenSSH writes one for another port than usual.
fn known_hosts(address: &str, port: i64, key: &str) -> String {
    if port == 22 { format!("{address} {key}") } else { format!("[{address}]:{port} {key}") }
}

/// Why a machine cannot join: the HTTP status and the words.
pub type Refused = (u16, String);

/// Takes a machine's key and answers what it needs to connect.
pub async fn register(app: &App, token: &str, public_key: &str, hostname: &str) -> anyhow::Result<Result<String, Refused>> {
    #[derive(FromRow)]
    struct Server {
        host: String,
        port: i32,
        username: String,
        tunnel: Value,
        key: Option<String>,
    }
    let used = || Ok(Err((404, format!("{USED}\n"))));
    let Some(id) = server_of(app, "tunnel", token).await? else { return used() };
    let Some(client_key) = plain_key(public_key) else { return Ok(Err((400, "Send the tunnel's public key.\n".into()))) };
    let hostname: String = hostname.trim().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')).take(63).collect();
    // One machine is one server: its single service cannot serve two.
    let twin: Option<String> =
        sqlx::query_scalar("select name from server where id <> $1 and tunnel->>'clientKey' = $2 limit 1").bind(&id).bind(&client_key).fetch_optional(&app.db).await?;
    if let Some(name) = twin {
        return Ok(Err((409, format!("This machine is already connected as the server \"{name}\". Remove that server in the dashboard first.\n"))));
    }
    let s: Server =
        sqlx::query_as("select s.host, s.port, s.username, s.tunnel, k.public_key as key from server s left join private_key k on k.id = s.private_key_id where s.id = $1")
            .bind(&id)
            .fetch_one(&app.db)
            .await?;
    let Some(key) = s.key else { return Ok(Err((409, "This server has no SSH key in the dashboard.\n".into()))) };
    let (_, own) = host_key(app).await?;
    // Only while the token is there: of two at the same moment one wins. A machine that was installed again shows another
    // key of its own, so it is set up when it connects, which keeps that one.
    let claimed = sqlx::query(
        "update server set host = $2, host_key = null, status = 'pending', status_message = 'Waiting for the server to connect', updated_at = now(),
           tunnel = tunnel || jsonb_build_object('clientKey', $3::text, 'tokenHash', null, 'tokenExpiresAt', null)
         where id = $1 and tunnel->>'tokenHash' = $4",
    )
    .bind(&id)
    .bind(if hostname.is_empty() { &s.host } else { &hostname })
    .bind(client_key)
    .bind(hashed(token))
    .execute(&app.db)
    .await?;
    if claimed.rows_affected() == 0 {
        return used();
    }
    app.machines.forget(&id).await;
    // The listener learns the new key now, and drops a connection with the old one.
    enqueue(&app.db, Job { kind: "tunnel.sync", key: Some("tunnel"), ..Job::default() }).await?;
    let (address, port) = (s.tunnel["address"].as_str().unwrap_or_default(), s.tunnel["port"].as_i64().unwrap_or(i64::from(port())));
    Ok(Ok(format!(
        "SERVE_KEY={}\nSSH_USER={}\nSSH_PORT={}\nTUNNEL_HOST={address}\nTUNNEL_PORT={port}\nKNOWN_HOSTS={}\n",
        key.trim(),
        s.username,
        s.port,
        known_hosts(address, port, &own)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_ports() {
        let t = Token::new();
        assert!(is_token(Some(&t.hash), &t.token) && !is_token(Some(&t.hash), "x") && !is_token(None, "x") && !is_token(Some(""), ""));
        assert_eq!((free_port(&[42_000, 42_002]), free_port(&PORTS.into_iter().map(i64::from).collect::<Vec<_>>())), (Some(42_001), None));
        assert_eq!((known_hosts("a", 22, "k"), known_hosts("a", 7822, "k")), ("a k".into(), "[a]:7822 k".into()));
        let s = script("https://a.test/x'y", "root");
        assert!(s.contains(r"JOIN_URL='https://a.test/x'\''y'") && s.contains("EXPECTED_USER='root'") && !s.contains("='@"));
        let pair = keys::make("me@home", false).unwrap();
        assert_eq!(plain_key(&pair.public).unwrap(), pair.public.rsplit_once(' ').unwrap().0);
        assert!(plain_key("nope").is_none());
    }
}
