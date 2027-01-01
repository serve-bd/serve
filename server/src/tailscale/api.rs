//! Tailscale's API, as far as Serve needs it.

use std::time::Duration;

use anyhow::bail;
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::{Method, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{common::net::component, instance::http};

fn base() -> String {
    std::env::var("SERVE_TAILSCALE_API").unwrap_or_else(|_| "https://api.tailscale.com/api/v2".into())
}

/// An answer that is not a success. Status 0: there was none.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Refused {
    pub message: String,
    pub status: u16,
}

pub fn status_of(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<Refused>().map(|r| r.status)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Device {
    pub id: String,
    /// host.tail1234.ts.net
    pub name: String,
    pub hostname: String,
    pub addresses: Vec<String>,
    pub node_key: Option<String>,
    pub last_seen: Option<String>,
    pub connected_to_control: Option<bool>,
}

impl Device {
    /// Its address in 100.64.0.0/10.
    pub fn address(&self) -> Option<&str> {
        let is_own = |a: &&String| a.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]));
        self.addresses.iter().find(is_own).map(String::as_str)
    }

    /// Connected to Tailscale, or, as older answers have it, seen in the last five minutes.
    pub fn is_online(&self) -> bool {
        self.connected_to_control.unwrap_or_else(|| self.last_seen.as_ref().and_then(|t| t.parse::<DateTime<Utc>>().ok()).is_some_and(|t| Utc::now() - t < TimeDelta::minutes(5)))
    }

    pub fn dns_name(&self) -> Option<&str> {
        Some(self.name.trim_end_matches('.')).filter(|n| !n.is_empty())
    }

    /// The part of its name that the tailnet has: tail1234.ts.net.
    pub fn suffix(&self) -> Option<&str> {
        self.dns_name()?.split_once('.').map(|(_, rest)| rest).filter(|r| !r.is_empty())
    }
}

/// How Serve signs in to a tailnet.
#[derive(Debug, Clone)]
pub enum Login {
    Key(String),
    Oauth { id: String, secret: String },
}

pub struct Client {
    /// "-" is the one of the login.
    pub tailnet: String,
    pub login: Login,
    /// Of an OAuth login, and until when it counts.
    pub token: Option<(String, DateTime<Utc>)>,
}

async fn refused(res: Response, what: &str) -> Refused {
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str(&text).unwrap_or_default();
    let said = ["message", "error_description", "error"].iter().find_map(|k| body[*k].as_str().filter(|m| !m.is_empty())).unwrap_or(text.trim());
    let said: String = said.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(400).collect();
    let said = if said.is_empty() { status.canonical_reason().unwrap_or("no answer").to_owned() } else { said };
    Refused { message: format!("{what}: {said} (HTTP {})", status.as_u16()), status: status.as_u16() }
}

fn silent(e: &reqwest::Error) -> Refused {
    Refused { message: format!("Could not reach Tailscale: {}", crate::common::net::reason(e)), status: 0 }
}

impl Client {
    /// A token for an hour. The answer says whether it is a new one, to keep.
    async fn bearer(&mut self, renew: bool) -> anyhow::Result<(String, bool)> {
        let Login::Oauth { id, secret } = &self.login else {
            let Login::Key(key) = &self.login else { unreachable!("there are two kinds") };
            return Ok((key.clone(), false));
        };
        if let Some((token, until)) = self.token.as_ref().filter(|(_, until)| !renew && *until - Utc::now() > TimeDelta::minutes(1)) {
            let _ = until;
            return Ok((token.clone(), false));
        }
        let form = [("client_id", id.as_str()), ("client_secret", secret), ("grant_type", "client_credentials")];
        let res = http().post(format!("{}/oauth/token", base())).form(&form).timeout(Duration::from_secs(15)).send().await.map_err(|e| silent(&e))?;
        if !res.status().is_success() {
            let mut e = refused(res, "Tailscale did not accept the OAuth client").await;
            // A wrong secret and a client that was deleted look the same.
            if matches!(e.status, 400 | 401) {
                e.message += ". Check the client id and secret, or create a new OAuth client.";
            }
            bail!(e);
        }
        let status = res.status().as_u16();
        let body: Value = res.json().await?;
        let Some(token) = body["access_token"].as_str().filter(|t| !t.is_empty()) else { bail!(Refused { message: "Tailscale sent no access token.".into(), status }) };
        self.token = Some((token.to_owned(), Utc::now() + TimeDelta::seconds(body["expires_in"].as_i64().unwrap_or(3600))));
        Ok((token.to_owned(), true))
    }

    async fn ask(&mut self, method: Method, path: &str, what: &str, body: Option<&Value>) -> anyhow::Result<Response> {
        let renewable = matches!(self.login, Login::Oauth { .. });
        for renew in [false, true] {
            let (token, _) = self.bearer(renew).await?;
            let mut ask = http().request(method.clone(), format!("{}{path}", base())).bearer_auth(token).timeout(Duration::from_secs(20));
            if let Some(body) = body {
                ask = ask.json(body);
            }
            let res = ask.send().await.map_err(|e| silent(&e))?;
            if res.status().is_success() {
                return Ok(res);
            }
            // One that was taken back early is renewed once.
            if res.status().as_u16() == 401 && renewable && !renew {
                continue;
            }
            let mut e = refused(res, what).await;
            e.message += match (e.status, renewable) {
                (401, true) => " The OAuth client may have been deleted.",
                (401, false) => " The API access key expired or was revoked: connect Tailscale again with a new one.",
                (403, _) => " Check the scopes of the OAuth client (auth_keys and devices:core) and its tags.",
                _ => "",
            };
            bail!(e);
        }
        unreachable!("the second try returns")
    }

    fn of_tailnet(&self, rest: &str) -> String {
        format!("/tailnet/{}/{rest}", component(if self.tailnet.is_empty() { "-" } else { &self.tailnet }))
    }

    pub async fn devices(&mut self) -> anyhow::Result<Vec<Device>> {
        #[derive(Default, Deserialize)]
        struct Found {
            #[serde(default)]
            devices: Vec<Device>,
        }
        let path = self.of_tailnet("devices?fields=all");
        Ok(self.ask(Method::GET, &path, "Could not list the devices of the tailnet", None).await?.json::<Found>().await?.devices)
    }

    pub async fn device(&mut self, id: &str) -> anyhow::Result<Option<Device>> {
        match self.ask(Method::GET, &format!("/device/{}?fields=all", component(id)), "Could not read the device", None).await {
            Ok(res) => Ok(Some(res.json().await?)),
            Err(e) if status_of(&e) == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A key for one device, which joins with the tag and needs nobody's yes: its id, and the key.
    pub async fn make_key(&mut self, tag: &str, description: &str, seconds: i64) -> anyhow::Result<(String, String)> {
        let path = self.of_tailnet("keys");
        let res = self.ask(Method::POST, &path, "Could not create an auth key", Some(&key_request(tag, description, seconds))).await?;
        let status = res.status().as_u16();
        let body: Value = res.json().await?;
        match (body["id"].as_str(), body["key"].as_str()) {
            (Some(id), Some(key)) if !id.is_empty() && !key.is_empty() => Ok((id.into(), key.into())),
            _ => bail!(Refused { message: "Tailscale sent no auth key.".into(), status }),
        }
    }

    /// One that is gone is fine, for this and the next.
    pub async fn delete_key(&mut self, id: &str) -> anyhow::Result<()> {
        let path = self.of_tailnet(&format!("keys/{}", component(id)));
        gone(self.ask(Method::DELETE, &path, "Could not remove the auth key", None).await)
    }

    pub async fn delete_device(&mut self, id: &str) -> anyhow::Result<()> {
        gone(self.ask(Method::DELETE, &format!("/device/{}", component(id)), "Could not remove the device from the tailnet", None).await)
    }
}

fn gone(done: anyhow::Result<Response>) -> anyhow::Result<()> {
    match done {
        Err(e) if status_of(&e) != Some(404) => Err(e),
        _ => Ok(()),
    }
}

/// A description takes letters, digits, spaces and dashes, 50 at most.
fn key_request(tag: &str, description: &str, seconds: i64) -> Value {
    let mut plain = String::new();
    for c in description.chars() {
        let c = if c.is_ascii_alphanumeric() || c == ' ' { c } else { '-' };
        if c != '-' || !plain.ends_with('-') {
            plain.push(c);
        }
    }
    plain.truncate(50);
    let plain = plain.trim();
    json!({
        "capabilities": { "devices": { "create": { "reusable": false, "ephemeral": false, "preauthorized": true, "tags": [tag] } } },
        "expirySeconds": seconds,
        "description": if plain.is_empty() { "Serve" } else { plain },
    })
}

/// The name of a server in the tailnet: serve-<name>, with a number when another device has it. Tailscale would add one
/// itself, and Serve would not know it.
pub fn hostname(server: &str, devices: &[Device], own_key: Option<&str>) -> String {
    let word: String = server.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' }).collect();
    let word = word.split_whitespace().collect::<Vec<_>>().join("-");
    let mut base = format!("serve-{}", if word.is_empty() { "server" } else { &word });
    base.truncate(56);
    let others = devices.iter().filter(|d| own_key.is_none() || d.node_key.as_deref() != own_key);
    let taken: Vec<String> = others.flat_map(|d| [d.hostname.to_lowercase(), d.name.split('.').next().unwrap_or_default().to_lowercase()]).collect();
    std::iter::once(base.clone()).chain((2..).map(|i| format!("{base}-{i}"))).find(|n| !taken.contains(n)).expect("the numbers do not end")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices() {
        let d: Device = serde_json::from_value(json!({ "id": "1", "name": "serve-a.tail1.ts.net.", "hostname": "serve-a", "addresses": ["fd7a::1", "100.101.2.3"], "nodeKey": "nodekey:ab", "lastSeen": "2020-01-01T00:00:00Z" })).unwrap();
        assert_eq!((d.address(), d.suffix(), d.dns_name(), d.is_online()), (Some("100.101.2.3"), Some("tail1.ts.net"), Some("serve-a.tail1.ts.net"), false));
        let other = Device { addresses: vec!["100.1.2.3".into(), "10.0.0.1".into()], connected_to_control: Some(true), ..Device::default() };
        assert_eq!((other.address(), other.is_online()), (None, true));
        let all = [d];
        assert_eq!(
            (hostname("A", &all, None), hostname("A", &all, Some("nodekey:ab")), hostname("My Server!", &all, None), hostname("é", &all, None)),
            ("serve-a-2".into(), "serve-a".into(), "serve-my-server".into(), "serve-server".into())
        );
        let asked = key_request("tag:serve", "Serve häß: x", 60);
        assert_eq!((asked["description"].as_str(), asked["capabilities"]["devices"]["create"]["tags"][0].as_str()), (Some("Serve h- x"), Some("tag:serve")));
    }
}
