//! Servers in a tailnet. Serve adds them with keys for one use, and reaches their SSH at their address there. The
//! machine that Serve runs on has to be in it too: its containers reach those addresses through the machine.

pub mod api;
pub mod join;

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{FromRow, types::Json};

use self::api::{Client, Device, Login};
use crate::{
    App,
    instance::now_iso,
    worker::queue::{Job, enqueue},
};

#[derive(Debug, Clone, FromRow)]
pub struct Tailnet {
    pub id: String,
    pub name: String,
    pub tailnet: String,
    pub auth_type: String,
    pub client_id: Option<String>,
    pub secret: String,
    access_token: Option<String>,
    token_expires_at: Option<DateTime<Utc>>,
    pub tag: String,
    pub dns_suffix: Option<String>,
}

const SELECT: &str = "select id, name, tailnet, auth_type, client_id, secret, access_token, token_expires_at, tag, dns_suffix from tailscale_tailnet";

impl Tailnet {
    pub async fn find(app: &App, id: Option<&str>) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} where id = $1"))).bind(id).fetch_optional(&app.db).await
    }

    pub async fn all(app: &App) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} order by created_at, id"))).fetch_all(&app.db).await
    }

    pub fn client(&self, app: &App) -> Client {
        let open = |v: &str| app.cipher.decrypt(v).unwrap_or_default();
        let secret = open(&self.secret);
        let login = if self.auth_type == "oauth" { Login::Oauth { id: self.client_id.clone().unwrap_or_default(), secret } } else { Login::Key(secret) };
        Client { tailnet: self.tailnet.clone(), login, token: self.access_token.as_deref().map(open).zip(self.token_expires_at) }
    }

    /// Keeps a token that was renewed, for the next time.
    pub async fn keep(&self, app: &App, c: &Client) -> sqlx::Result<()> {
        let Some((token, until)) = c.token.as_ref().filter(|(_, until)| self.token_expires_at.is_none_or(|t| (*until - t).num_seconds().abs() > 1)) else { return Ok(()) };
        sqlx::query("update tailscale_tailnet set access_token = $2, token_expires_at = $3 where id = $1")
            .bind(&self.id)
            .bind(app.cipher.encrypt(token))
            .bind(until)
            .execute(&app.db)
            .await
            .map(drop)
    }

    /// Notes whether it answered, for its card.
    pub async fn note(&self, app: &App, error: Option<&str>, devices: &[Device]) -> sqlx::Result<()> {
        let suffix = devices.iter().find_map(Device::suffix);
        sqlx::query("update tailscale_tailnet set error = $2, checked_at = now(), dns_suffix = coalesce($3, dns_suffix), updated_at = now() where id = $1")
            .bind(&self.id)
            .bind(error)
            .bind(suffix)
            .execute(&app.db)
            .await
            .map(drop)
    }

    /// All of its devices, and a note of how that went.
    pub async fn devices(&self, app: &App, c: &mut Client) -> anyhow::Result<Vec<Device>> {
        let found = c.devices().await;
        self.keep(app, c).await?;
        match &found {
            Ok(all) => self.note(app, None, all).await?,
            Err(e) => self.note(app, Some(&format!("{e:#}")), &[]).await?,
        }
        found
    }
}

pub fn by_key<'a>(all: &'a [Device], key: Option<&str>) -> Option<&'a Device> {
    let key = key.filter(|k| !k.is_empty())?;
    all.iter().find(|d| d.node_key.as_deref() == Some(key))
}

/// What is kept of a server's device, over what was there.
pub fn with_device(before: &Value, d: &Device) -> Value {
    let mut out = before.clone();
    for (k, v) in [
        ("deviceId", json!(d.id)),
        ("nodeKey", json!(d.node_key)),
        ("address", json!(d.address())),
        ("dnsName", json!(d.dns_name())),
        ("online", json!(d.is_online())),
        ("lastSeen", json!(d.last_seen)),
        ("checkedAt", json!(now_iso())),
        ("error", Value::Null),
    ] {
        out[k] = v;
    }
    out
}

/// A server that has not joined yet. `only`: there is no other way to it.
pub fn pending(tailnet_id: &str, only: bool, token: Option<&crate::servers::join::Token>) -> Value {
    json!({
        "tailnetId": tailnet_id, "hostname": "", "only": only, "tokenHash": token.map(|t| &t.hash), "tokenExpiresAt": token.map(|t| &t.expires_at), "authKeyId": null, "deviceId": null,
        "nodeKey": null, "address": null, "dnsName": null, "joinedAt": null, "online": null, "lastSeen": null, "checkedAt": null, "error": null,
    })
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().filter(|t| !t.is_empty())
}

/* Why one does not answer */

/// A failure of the way there, not SSH that refuses the key.
pub fn is_network(why: &str) -> bool {
    let why = why.to_lowercase();
    ["timed out", "timeout", "unreachable", "no route", "refused by", "connection refused", "no answer", "did not answer"].iter().any(|w| why.contains(w))
}

/// Whether a port answers.
pub async fn answers(host: &str, port: u16, seconds: u64) -> Result<(), String> {
    match tokio::time::timeout(Duration::from_secs(seconds), tokio::net::TcpStream::connect((host, port))).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("no answer within {seconds} seconds")),
    }
}

const LEFT: &str = "This server is no longer in the tailnet: its device was removed in the Tailscale admin console, or its key expired. Run its join command on the machine again (Tailscale card on this page).";

/// Why Serve may not reach a server at its address in the tailnet.
pub async fn hint(app: &App, ts: &Value, port: i32) -> sqlx::Result<Option<String>> {
    let (Some(address), Some(tailnet)) = (text(ts, "address"), text(ts, "tailnetId")) else { return Ok(None) };
    if text(ts, "error").is_some() {
        return Ok(Some(LEFT.into()));
    }
    let own: Option<Option<Value>> = sqlx::query_scalar("select tailscale from server where is_local").fetch_optional(&app.db).await?;
    let own = own.flatten().unwrap_or_default();
    if text(&own, "address").is_none() {
        return Ok(Some(format!(
            "As far as Serve knows, the machine this dashboard runs on is not in the tailnet, so it cannot reach {address}. Use Add this server to the tailnet in Integrations, Tailscale (a machine that is in the tailnet already is only recorded)."
        )));
    }
    if own["tailnetId"] != tailnet {
        return Ok(Some(format!("The machine this dashboard runs on is in another tailnet than this server, so it cannot reach {address}. Put the server in the same tailnet.")));
    }
    if ts["online"] == false {
        let seen = text(ts, "lastSeen").and_then(|t| t.parse::<DateTime<Utc>>().ok()).map_or("never".into(), |t| t.format("%a, %d %b %Y %H:%M:%S GMT").to_string());
        return Ok(Some(format!("The server is offline in the tailnet (Tailscale last saw it {seen}).")));
    }
    Ok(Some(format!(
        "The dashboard's machine is in the tailnet but {address}:{port} does not answer. Check that Tailscale runs on both machines and that the tailnet policy lets the tag reach itself on TCP {port}."
    )))
}

/// The reason to show for a server that did not answer, when it is in a tailnet. Tailscale is asked right away: a device
/// that was removed says so then.
pub async fn explained(app: &App, id: &str, why: String) -> anyhow::Result<String> {
    let load = async || -> sqlx::Result<(Value, i32)> {
        let (ts, port): (Option<Value>, i32) = sqlx::query_as("select tailscale, port from server where id = $1").bind(id).fetch_one(&app.db).await?;
        Ok((ts.unwrap_or_default(), port))
    };
    let (ts, _) = load().await?;
    if text(&ts, "address").is_none() || !is_network(&why) {
        return Ok(why);
    }
    if let Err(e) = sync(app, text(&ts, "tailnetId")).await {
        tracing::warn!("Tailscale: {e:#}");
    }
    let (ts, port) = load().await?;
    Ok(match hint(app, &ts, port).await? {
        // One that left gets only the reason: to look at the firewall would lead nowhere.
        Some(hint) if text(&ts, "error").is_some() => hint,
        Some(hint) => format!("{why} {hint}"),
        None => why,
    })
}

/* Following them */

const GONE: &str = "This device is no longer in the tailnet (removed in the Tailscale admin console, or its key expired).";

/// Every few minutes: each server's device as Tailscale has it now. One with a new address is reached there from now
/// on, and one that was removed says so.
pub async fn sync(app: &App, only: Option<&str>) -> anyhow::Result<()> {
    let mut moved = false;
    for t in Tailnet::all(app).await?.into_iter().filter(|t| only.is_none_or(|id| t.id == id)) {
        let Ok(devices) = t.devices(app, &mut t.client(app)).await else { continue };
        let servers: Vec<(String, Json<Value>)> = sqlx::query_as("select id, tailscale from server where tailscale->>'tailnetId' = $1").bind(&t.id).fetch_all(&app.db).await?;
        for (id, Json(ts)) in servers {
            let (device, key) = (text(&ts, "deviceId"), text(&ts, "nodeKey"));
            if device.is_none() && key.is_none() {
                continue;
            }
            let mut next = match devices.iter().find(|d| Some(d.id.as_str()) == device).or_else(|| by_key(&devices, key)) {
                Some(d) => with_device(&ts, d),
                None => {
                    let mut gone = ts.clone();
                    gone["online"] = false.into();
                    gone["checkedAt"] = now_iso().into();
                    gone["error"] = if ts["only"] == true {
                        format!("{GONE} Connect the server through Tailscale again.")
                    } else {
                        // It has an address of its own, and goes back to that.
                        gone["address"] = Value::Null;
                        format!("{GONE} Serve reaches the server at its own address again. Connect it through Tailscale again to use the tailnet.")
                    }
                    .into();
                    gone
                }
            };
            if next["address"].is_null() && next["error"].is_null() {
                next["address"] = ts["address"].clone();
            }
            sqlx::query("update server set tailscale = $2 where id = $1").bind(&id).bind(&next).execute(&app.db).await?;
            if next["address"] != ts["address"] {
                app.machines.forget(&id).await;
                moved = true;
            }
        }
    }
    if moved {
        enqueue(&app.db, Job { kind: "mesh.sync", key: Some("mesh"), ..Job::default() }).await?;
    }
    Ok(())
}

/* What a server's page shows */

/// The device as Tailscale has it now, and whether Serve reaches it.
pub async fn view(app: &App, server_id: &str) -> anyhow::Result<Option<Value>> {
    let (ts, port, is_local): (Option<Value>, i32, bool) = sqlx::query_as("select tailscale, port, is_local from server where id = $1").bind(server_id).fetch_one(&app.db).await?;
    let Some(ts) = ts.filter(Value::is_object) else { return Ok(None) };
    let t = Tailnet::find(app, text(&ts, "tailnetId")).await?;
    let mut out = json!({
        "tailnetId": t.as_ref().map(|t| &t.id), "tailnetName": t.as_ref().map(|t| &t.name), "only": ts["only"] == true,
        "waiting": text(&ts, "tokenHash").is_some() && text(&ts, "joinedAt").is_none(), "address": ts["address"], "dnsName": ts["dnsName"], "online": ts["online"], "lastSeen": ts["lastSeen"],
        "live": false, "error": ts["error"], "reach": null, "hasDevice": text(&ts, "deviceId").is_some(),
    });
    if let (Some(t), Some(id)) = (&t, text(&ts, "deviceId")) {
        let mut c = t.client(app);
        // No answer in time: what was known stays.
        match tokio::time::timeout(Duration::from_secs(6), c.device(id)).await {
            Ok(Ok(None)) => {
                out["online"] = false.into();
                out["error"] = format!("{GONE} Connect the server through Tailscale again.").into();
            }
            Ok(Ok(Some(d))) => {
                out["live"] = true.into();
                out["online"] = d.is_online().into();
                out["lastSeen"] = json!(d.last_seen);
                out["error"] = Value::Null;
                if let Some(a) = d.address() {
                    out["address"] = a.into();
                }
                if let Some(n) = d.dns_name() {
                    out["dnsName"] = n.into();
                }
            }
            Ok(Err(e)) => out["error"] = format!("{e:#}").into(),
            Err(_) => {}
        }
        t.keep(app, &c).await?;
    }
    if let Some(address) = text(&out, "address").map(str::to_owned).filter(|_| t.is_some() && !is_local && text(&ts, "joinedAt").is_some()) {
        out["reach"] = match answers(&address, u16::try_from(port).unwrap_or(22), 3).await {
            Ok(()) => json!({ "ok": true, "hint": null }),
            Err(why) if is_network(&why) => {
                let mut now = ts.clone();
                now["online"] = out["online"].clone();
                json!({ "ok": false, "hint": hint(app, &now, port).await? })
            }
            Err(why) => json!({ "ok": false, "hint": format!("The connection failed: {why}.") }),
        };
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers() {
        let ts = pending("t", true, None);
        assert_eq!((ts["only"].clone(), ts["tokenHash"].clone()), (json!(true), Value::Null));
        let d = Device { id: "1".into(), name: "a.b.ts.net.".into(), addresses: vec!["100.64.0.1".into()], connected_to_control: Some(true), ..Device::default() };
        let next = with_device(&ts, &d);
        assert_eq!(
            (next["address"].as_str(), next["dnsName"].as_str(), next["online"].as_bool(), next["tailnetId"].as_str()),
            (Some("100.64.0.1"), Some("a.b.ts.net"), Some(true), Some("t"))
        );
        assert!(is_network("Timed out connecting to x") && is_network("Connection refused by a:22.") && !is_network("SSH rejected the key for x"));
        assert!(by_key(&[d], Some("")).is_none());
    }
}
