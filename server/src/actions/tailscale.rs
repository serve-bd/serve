//! Tailnets, and the servers in them.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    Call, Done, Result,
    servers::{Joining, join_command, log, origin, sync_mesh},
    sized, told,
};
use crate::{
    access::{limits, session::Member},
    common::{activity::Entry, ids::new_id},
    machine::Row,
    servers::{self, join::Token, setup},
    tailscale::{
        self, Tailnet,
        api::{Client, Device, Login, status_of},
        join, pending,
    },
};

const ADMINS: &str = "Only admins of the Root organization can manage Tailscale.";

async fn admin(call: &Call) -> Result<Member> {
    let me = call.member().await?;
    if me.is_instance_admin { Ok(me) } else { Err(told(ADMINS)) }
}

/* Tailnets */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    name: Option<String>,
    tailnet: String,
    auth_type: String,
    client_id: Option<String>,
    secret: Option<String>,
    tag: Option<String>,
}

struct Wish {
    name: String,
    tailnet: String,
    is_oauth: bool,
    client_id: Option<String>,
    /// Empty: the one that is saved stays.
    secret: String,
    tag: String,
}

impl Input {
    fn checked(self) -> Result<Wish> {
        static TAILNET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(-|[A-Za-z0-9@._-]+)$").expect("the pattern is valid"));
        static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^tag:[a-z0-9][a-z0-9-]*$").expect("the pattern is valid"));
        let name = sized(self.name.as_deref().unwrap_or_default(), "name", 0, 60, "")?;
        let tailnet = sized(&self.tailnet, "tailnet", 1, 253, "Enter the tailnet name, or - for the default tailnet.")?;
        if !TAILNET.is_match(&tailnet) {
            return Err(told("tailnet: Enter the tailnet name as the admin console shows it (Settings, General), or -."));
        }
        let is_oauth = match self.auth_type.as_str() {
            "oauth" => true,
            "apikey" => false,
            _ => return Err(told("authType: Choose how Serve signs in")),
        };
        let client_id = sized(self.client_id.as_deref().unwrap_or_default(), "clientId", 0, 200, "")?;
        let secret = sized(self.secret.as_deref().unwrap_or_default(), "secret", 0, 500, "")?;
        let tag = self.tag.as_deref().unwrap_or("tag:serve").trim().to_owned();
        if !TAG.is_match(&tag) {
            return Err(told("tag: Use a tag like tag:serve."));
        }
        Ok(Wish { name, tailnet, is_oauth, client_id: Some(client_id).filter(|c| is_oauth && !c.is_empty()), secret, tag })
    }
}

impl Wish {
    fn needs_secret(&self) -> super::Failure {
        told(if self.is_oauth { "Enter the client secret." } else { "Enter the API access key." })
    }

    /// Tries it as Serve will use it: lists the devices, and makes a key with the tag. The second finds a tag without
    /// an owner in the policy, which is the usual mistake.
    async fn verify(&self, secret: &str) -> Result<(Vec<Device>, Client)> {
        let login = if self.is_oauth { Login::Oauth { id: self.client_id.clone().unwrap_or_default(), secret: secret.into() } } else { Login::Key(secret.into()) };
        let mut c = Client { tailnet: self.tailnet.clone(), login, token: None };
        let devices = c.devices().await.map_err(|e| told(format!("{e:#}")))?;
        let (id, _) = c.make_key(&self.tag, "Serve check", 300).await.map_err(|e| {
            // A client that may list devices but make no keys is told "not found".
            if status_of(&e) == Some(404) && self.is_oauth {
                return told(format!(
                    "The OAuth client can list devices but cannot create auth keys. Give it the scope Keys, Auth Keys (write) with the tag {}, or create a new client with it.",
                    self.tag
                ));
            }
            let more = if self.is_oauth { ", and give the OAuth client the auth_keys scope with this tag" } else { "" };
            told(format!("Tailscale lists the devices, but does not let Serve add any with {}: {e:#} Set the tag's owner in the tailnet policy{more}.", self.tag))
        })?;
        let _ = c.delete_key(&id).await;
        Ok((devices, c))
    }
}

async fn note(call: &Call, me: &Member, action: &'static str, message: String, id: &str) {
    call.log(me, Entry { action, message, target: Some(("tailnet", id)), ..Entry::default() }).await;
}

pub async fn connect(call: &Call) -> Done {
    let me = admin(call).await?;
    let w = call.arg::<Input>(0)?.checked()?;
    if w.secret.is_empty() {
        return Err(w.needs_secret());
    }
    if w.is_oauth && w.client_id.is_none() {
        return Err(told("Enter the client id."));
    }
    if !w.is_oauth && !w.secret.starts_with("tskey-api-") {
        return Err(told("That is not an API access key (they start with tskey-api-). For an OAuth client, choose OAuth client."));
    }
    let same: Option<String> = sqlx::query_scalar("select name from tailscale_tailnet where tailnet = $1 limit 1").bind(&w.tailnet).fetch_optional(call.db()).await?;
    if let Some(name) = same.filter(|_| w.tailnet != "-") {
        return Err(told(format!("This tailnet is connected already as {name}.")));
    }
    let (devices, c) = w.verify(&w.secret).await?;
    let suffix = devices.iter().find_map(Device::suffix);
    let name = [w.name.as_str(), if w.tailnet == "-" { "" } else { &w.tailnet }, suffix.unwrap_or_default(), "Tailscale"].into_iter().find(|n| !n.is_empty()).unwrap_or_default();
    let id = new_id();
    sqlx::query(
        "insert into tailscale_tailnet (id, name, tailnet, auth_type, client_id, secret, access_token, token_expires_at, tag, dns_suffix, checked_at) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())",
    )
    .bind(&id)
    .bind(name)
    .bind(&w.tailnet)
    .bind(if w.is_oauth { "oauth" } else { "apikey" })
    .bind(&w.client_id)
    .bind(call.app.cipher.encrypt(&w.secret))
    .bind(c.token.as_ref().map(|(t, _)| call.app.cipher.encrypt(t)))
    .bind(c.token.as_ref().map(|(_, until)| *until))
    .bind(&w.tag)
    .bind(suffix)
    .execute(call.db())
    .await?;
    note(call, &me, "tailscale.connected", format!("Connected the tailnet {name}"), &id).await;
    Ok(json!({ "id": id, "devices": devices.len() }))
}

async fn tailnet(call: &Call, id: &str) -> Result<Tailnet> {
    Tailnet::find(&call.app, Some(id)).await?.ok_or_else(|| told("Tailnet not found."))
}

pub async fn update(call: &Call) -> Done {
    let me = admin(call).await?;
    let t = tailnet(call, &call.text(0)?).await?;
    let w = call.arg::<Input>(1)?.checked()?;
    if w.secret.is_empty() && w.is_oauth != (t.auth_type == "oauth") {
        return Err(w.needs_secret());
    }
    if w.is_oauth && w.client_id.is_none() {
        return Err(told("Enter the client id."));
    }
    // A secret goes only with the client that it was saved for.
    if w.secret.is_empty() && w.is_oauth && w.client_id != t.client_id {
        return Err(told("Enter the client secret again: the client id changed."));
    }
    let secret = if w.secret.is_empty() { call.app.cipher.decrypt(&t.secret).unwrap_or_default() } else { w.secret.clone() };
    let (_, c) = w.verify(&secret).await?;
    let name = if w.name.is_empty() { &t.name } else { &w.name };
    sqlx::query(
        "update tailscale_tailnet set name = $2, tailnet = $3, auth_type = $4, client_id = $5, secret = $6, access_token = $7, token_expires_at = $8, tag = $9, error = null, checked_at = now(),
           updated_at = now() where id = $1",
    )
    .bind(&t.id)
    .bind(name)
    .bind(&w.tailnet)
    .bind(if w.is_oauth { "oauth" } else { "apikey" })
    .bind(&w.client_id)
    .bind(call.app.cipher.encrypt(&secret))
    .bind(c.token.as_ref().map(|(t, _)| call.app.cipher.encrypt(t)))
    .bind(c.token.as_ref().map(|(_, until)| *until))
    .bind(&w.tag)
    .execute(call.db())
    .await?;
    note(call, &me, "tailscale.updated", format!("Updated the tailnet {name}"), &t.id).await;
    Ok(Value::Null)
}

pub async fn test(call: &Call) -> Done {
    admin(call).await?;
    let t = tailnet(call, &call.text(0)?).await?;
    let found = t.devices(&call.app, &mut t.client(&call.app)).await.map_err(|e| told(format!("{e:#}")))?;
    // What changed for the servers shows at once.
    tailscale::sync(&call.app, Some(&t.id)).await?;
    let n = found.len();
    Ok(json!(format!("Tailscale answered: {n} device{} in the tailnet.", if n == 1 { "" } else { "s" })))
}

/// Servers go on: one with another way goes back to that, and one without says why it is not reached.
pub async fn remove(call: &Call) -> Done {
    #[derive(FromRow)]
    struct User {
        id: String,
        is_local: bool,
        tailscale: Value,
        in_mesh: bool,
    }
    let me = admin(call).await?;
    let id = call.text(0)?;
    let Some(t) = Tailnet::find(&call.app, Some(&id)).await? else { return Ok(Value::Null) };
    let users: Vec<User> = sqlx::query_as("select id, is_local, tailscale, coalesce(mesh->'enabled' = 'true', false) as in_mesh from server where tailscale->>'tailnetId' = $1")
        .bind(&id)
        .fetch_all(call.db())
        .await?;
    let mut c = t.client(&call.app);
    for s in &users {
        if let Some(key) = s.tailscale["authKeyId"].as_str() {
            let _ = c.delete_key(key).await;
        }
        if s.tailscale["only"] == true {
            let mut ts = s.tailscale.clone();
            for key in ["tailnetId", "tokenHash", "tokenExpiresAt", "authKeyId"] {
                ts[key] = Value::Null;
            }
            sqlx::query("update server set tailscale = $2, status = 'unreachable', status_message = $3 where id = $1")
                .bind(&s.id)
                .bind(ts)
                .bind(format!(
                    "Reached only through Tailscale, and the tailnet {} was disconnected from Serve. Connect Tailscale again, then connect this server through it.",
                    t.name
                ))
                .execute(call.db())
                .await?;
        } else {
            sqlx::query("update server set tailscale = null where id = $1").bind(&s.id).execute(call.db()).await?;
            if !s.is_local && s.tailscale["address"].is_string() {
                setup::queue(&call.app, &s.id, false).await?;
            }
        }
        call.app.machines.forget(&s.id).await;
    }
    sqlx::query("delete from tailscale_tailnet where id = $1").bind(&id).execute(call.db()).await?;
    if users.iter().any(|s| s.in_mesh) {
        sync_mesh(&call.app).await?;
    }
    note(call, &me, "tailscale.removed", format!("Disconnected the tailnet {}", t.name), &id).await;
    Ok(Value::Null)
}

/* Servers */

/// The tailnet is the instance's: an organization's servers are reached at their public address.
async fn for_server(call: &Call, id: &str, server: Option<&Row>) -> Result<Tailnet> {
    if let Some(s) = server.filter(|s| s.owner_organization_id.is_some()) {
        return Err(told(format!("{} belongs to an organization: its servers are reached at their public address, not through the instance's tailnet.", s.name)));
    }
    Tailnet::find(&call.app, Some(id)).await?.ok_or_else(|| told("That tailnet is no longer connected. Reload the page."))
}

/// A server that Serve reaches now must not go to an address that it cannot: the dashboard's machine is in it first.
async fn need_local(call: &Call, t: &Tailnet) -> Result<()> {
    let own: Option<Option<Value>> = sqlx::query_scalar("select tailscale from server where is_local").fetch_optional(call.db()).await?;
    let own = own.flatten().unwrap_or_default();
    if own["tailnetId"] == t.id && own["address"].as_str().is_some_and(|a| !a.is_empty()) {
        return Ok(());
    }
    Err(told(format!(
        "The machine this dashboard runs on is not in {} (as far as Serve knows), so it could not reach the server there. Add it first: Integrations, Tailscale, Add this server to the tailnet.",
        t.name
    )))
}

pub async fn create_server(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct New {
        name: String,
        username: String,
        ssh_port: i64,
        tailnet_id: String,
        origin: String,
    }
    let me = admin(call).await?;
    if !me.is_root {
        return Err(told("Switch to the Root organization: servers in the tailnet belong to the instance."));
    }
    let n: New = call.arg(0)?;
    let joining = Joining::read(&n.name, &n.username, n.ssh_port)?;
    let origin = origin(&n.origin)?;
    limits::require_own_server(&call.app, None).await?;
    let t = for_server(call, &n.tailnet_id, None).await?;
    let token = Token::new();
    let mut tx = call.db().begin().await?;
    let about = "Made for a server that connects through Tailscale; its join command authorizes it.";
    let id = joining.save(call, &me, &mut tx, None, about, "Waiting for the server to join the tailnet", ("tailscale", pending(&t.id, true, Some(&token)))).await?;
    tx.commit().await?;
    log(call, &me, "server.create", format!("Added server {} (through Tailscale)", joining.name)).await;
    Ok(json!({ "id": id, "command": join_command(&origin, "tailscale/", &token.token), "expiresAt": token.expires_at }))
}

/// An admin of Root, and the server.
async fn managed(call: &Call) -> Result<(Member, Row)> {
    let (me, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    if me.is_instance_admin { Ok((me, row)) } else { Err(told(ADMINS)) }
}

async fn save(call: &Call, id: &str, ts: Option<&Value>) -> sqlx::Result<()> {
    sqlx::query("update server set tailscale = $2 where id = $1").bind(id).bind(ts).execute(call.db()).await?;
    call.app.machines.forget(id).await;
    Ok(())
}

/// Until someone runs it, the server is reached as before.
pub async fn command(call: &Call) -> Done {
    let (me, row) = managed(call).await?;
    if row.is_local {
        return Err(told("The dashboard's own server joins with Add this server to the tailnet."));
    }
    let t = for_server(call, &call.text(1)?, Some(&row)).await?;
    let before = row.tailscale.clone().unwrap_or_default();
    let only = before["only"] == true;
    if !only {
        need_local(call, &t).await?;
    }
    let origin = origin(&call.text(2)?)?;
    let token = Token::new();
    let next = if before["tailnetId"] == t.id {
        let mut same = before;
        same["tokenHash"] = json!(token.hash);
        same["tokenExpiresAt"] = json!(token.expires_at);
        same
    } else {
        pending(&t.id, only, Some(&token))
    };
    save(call, &row.id, Some(&next)).await?;
    log(call, &me, "server.update", format!("Created a Tailscale join command for {}", row.name)).await;
    Ok(json!({ "command": join_command(&origin, "tailscale/", &token.token), "expiresAt": token.expires_at }))
}

/// Puts a server that Serve reaches now into the tailnet. `force` takes it out of another one.
pub async fn join_now(call: &Call) -> Done {
    let (me, row) = managed(call).await?;
    let t = for_server(call, &call.text(1)?, Some(&row)).await?;
    let force = call.arg::<Option<bool>>(2)?.unwrap_or(false);
    let before = row.tailscale.clone().unwrap_or_default();
    if !row.is_local {
        if row.status != "ready" {
            return Err(told(format!("{} is not reachable right now. Use the join command instead and run it on the machine.", row.name)));
        }
        if before["only"] != true {
            need_local(call, &t).await?;
        }
    }
    if before["tailnetId"] != t.id || !before["address"].is_string() {
        sqlx::query("update server set tailscale = $2 where id = $1").bind(&row.id).bind(pending(&t.id, before["only"] == true, None)).execute(call.db()).await?;
    }
    let why = match join::by_itself(&call.app, &row.id, force).await {
        Ok(Ok(address)) => {
            log(call, &me, "server.update", format!("Connected {} through Tailscale ({address})", row.name)).await;
            return Ok(json!({ "address": address, "moveNeeded": false }));
        }
        Ok(Err((_, why))) => why,
        Err(e) => format!("{e:#}"),
    };
    // It is reached as before.
    save(call, &row.id, row.tailscale.as_ref()).await?;
    if why.contains("already in another tailnet") && !force {
        return Ok(json!({ "address": null, "moveNeeded": true, "message": why.split(" To move it").next() }));
    }
    Err(told(why))
}

pub async fn stop(call: &Call) -> Done {
    let (me, row) = managed(call).await?;
    let Some(ts) = row.tailscale.as_ref().filter(|t| t.is_object()) else { return Ok(Value::Null) };
    if ts["only"] == true && !row.is_local {
        return Err(told(format!(
            "{} was added through Tailscale and has no other address Serve could use. Remove the server instead, or give it a public address first.",
            row.name
        )));
    }
    let t = Tailnet::find(&call.app, ts["tailnetId"].as_str()).await?;
    if let (Some(t), Some(key)) = (&t, ts["authKeyId"].as_str()) {
        let _ = t.client(&call.app).delete_key(key).await;
    }
    if let Some(device) = ts["deviceId"].as_str().filter(|_| call.arg::<Option<bool>>(1).is_ok_and(|r| r == Some(true))) {
        let Some(t) = &t else { return Err(told("The tailnet is no longer connected, so Serve cannot remove the device. Remove it in the Tailscale admin console.")) };
        t.client(&call.app).delete_device(device).await.map_err(|e| told(format!("{e:#} Remove it in the Tailscale admin console, or keep the device.")))?;
    }
    save(call, &row.id, None).await?;
    if !row.is_local && ts["address"].is_string() {
        setup::queue(&call.app, &row.id, false).await?;
    }
    if row.mesh.as_ref().is_some_and(|m| m["enabled"] == true) {
        sync_mesh(&call.app).await?;
    }
    log(call, &me, "server.update", format!("Stopped using Tailscale for {}", row.name)).await;
    Ok(Value::Null)
}
