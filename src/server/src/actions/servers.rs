//! SSH keys and servers.

use std::{net::Ipv4Addr, sync::LazyLock, time::Duration};

use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, types::Json};
use tokio::time::timeout;
use url::Url;

use super::{Call, Done, Result, account::prove, given, sized, told, whole};
use crate::{
    App, Shared,
    access::{limits, session::Member},
    cloudflare::tunnels,
    common::{activity::Entry, ids, ids::new_id, net, settings},
    dashboard::{self, Service},
    domains,
    images::scan,
    instance::now_iso,
    machine::{self, Row},
    mesh,
    monitoring::agent,
    proxy,
    servers::{
        self,
        join::{self, Token},
        keys::{self, Pair},
        rotate::{self, Rotation},
        setup, updates,
    },
    services::teardown::{How, teardown},
    tailscale::Tailnet,
    worker::queue::{Job, enqueue},
};

macro_rules! pattern {
    ($name:ident, $text:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("the pattern is valid"));
    };
}

pattern!(HOST, r"(?i)^[a-z0-9.:\[\]-]+$");
pattern!(USER, r"(?i)^[a-z_][a-z0-9_-]*$");
pattern!(JOIN_USER, r"(?i)^[a-z_][a-z0-9_.-]*$");
pattern!(DIR, r"^/[A-Za-z0-9_./-]+$");
pattern!(NAME, r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$");

/// example.com: a name with a dot and an ending of letters.
pub fn is_domain(name: &str) -> bool {
    let ending = name.rsplit_once('.').map(|(_, e)| e);
    name.len() <= 253 && NAME.is_match(name) && ending.is_some_and(|e| e.len() >= 2 && e.bytes().all(|b| b.is_ascii_lowercase()))
}

/// A name, or an address in numbers.
pub fn host_name(name: &str) -> bool {
    name.len() <= 253 && NAME.is_match(&name.to_lowercase())
}

/// The admins who add servers and keys in the open organization.
pub async fn creator(call: &Call) -> Result<Member> {
    let me = call.member().await?;
    if me.can_add_servers() {
        return Ok(me);
    }
    Err(told(if me.is_root { "Only admins of the Root organization can add servers here." } else { "Only admins of this organization can add servers." }))
}

/// Whose what they add is: the instance's in Root.
pub fn owner(me: &Member) -> Option<&str> {
    (!me.is_root).then_some(me.org.id.as_str())
}

pub async fn log(call: &Call, me: &Member, action: &'static str, message: String) {
    call.log(me, Entry { action, message, ..Entry::default() }).await;
}

fn answer(id: &str, key: &Pair) -> Value {
    json!({ "id": id, "publicKey": key.public, "fingerprint": key.fingerprint })
}

/* SSH keys */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewKey {
    name: String,
    description: Option<String>,
    private_key: Option<String>,
    kind: Option<String>,
}

fn is_quantum_safe(kind: &str) -> Result<bool> {
    match kind {
        "ed25519" => Ok(false),
        "quantum-safe" => Ok(true),
        _ => Err(told("kind: Choose the kind of the key")),
    }
}

/// A key to save. `name` and `description` are shown.
pub struct Saved<'a> {
    pub id: &'a str,
    pub organization_id: Option<&'a str>,
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub rotation: Option<Rotation>,
    pub user_id: &'a str,
}

pub async fn save_key(app: &App, db: impl sqlx::PgExecutor<'_>, s: Saved<'_>, pair: &Pair) -> sqlx::Result<()> {
    sqlx::query(
        "insert into private_key (id, organization_id, name, description, public_key, private_key, fingerprint, rotation, created_by) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(s.id)
    .bind(s.organization_id)
    .bind(s.name)
    .bind(s.description)
    .bind(&pair.public)
    .bind(app.cipher.encrypt(&pair.private))
    .bind(&pair.fingerprint)
    .bind(s.rotation.map(Json))
    .bind(s.user_id)
    .execute(db)
    .await
    .map(drop)
}

pub async fn create_key(call: &Call) -> Done {
    let me = creator(call).await?;
    let k: NewKey = call.arg(0)?;
    let name = sized(&k.name, "name", 1, 60, "Enter a name")?;
    let description = sized(k.description.as_deref().unwrap_or_default(), "description", 0, 200, "")?;
    let pasted = sized(k.private_key.as_deref().unwrap_or_default(), "privateKey", 0, 20_000, "")?;
    let quantum_safe = is_quantum_safe(k.kind.as_deref().unwrap_or("ed25519"))?;
    let comment = keys::comment(&name);
    let pair = if pasted.is_empty() { keys::make(&comment, quantum_safe)? } else { keys::read(&pasted, &comment).map_err(|e| told(e.to_string()))? };
    let id = new_id();
    let saved =
        Saved { id: &id, organization_id: owner(&me), name: &name, description: Some(description.as_str()).filter(|d| !d.is_empty()), rotation: None, user_id: &me.user.id };
    save_key(&call.app, call.db(), saved, &pair).await?;
    log(call, &me, "key.create", format!("Added SSH key {name}")).await;
    Ok(answer(&id, &pair))
}

const BUSY: &str = "This key is being put on the servers now. Wait until that is done.";

fn is_ours(me: &Member, organization_id: Option<&str>) -> Result<()> {
    if me.is_instance_admin || organization_id == Some(&me.org.id) { Ok(()) } else { Err(told("This SSH key belongs to another organization.")) }
}

pub async fn delete_key(call: &Call) -> Done {
    let me = creator(call).await?;
    let id = call.text(0)?;
    let owned: Option<Option<String>> = sqlx::query_scalar("select organization_id from private_key where id = $1").bind(&id).fetch_optional(call.db()).await?;
    let Some(owned) = owned else { return Ok(Value::Null) };
    is_ours(&me, owned.as_deref())?;
    if rotate::is_running(&call.app, &id).await? {
        return Err(told(BUSY));
    }
    let n: i64 = sqlx::query_scalar("select count(*) from server where private_key_id = $1").bind(&id).fetch_one(call.db()).await?;
    if n > 0 {
        return Err(told(format!("This key is used by {n} server{}. Give them another key first.", if n == 1 { "" } else { "s" })));
    }
    let name: Option<String> = sqlx::query_scalar("delete from private_key where id = $1 returning name").bind(&id).fetch_optional(call.db()).await?;
    if let Some(name) = name {
        log(call, &me, "key.delete", format!("Deleted SSH key {name}")).await;
    }
    Ok(Value::Null)
}

/// A new key in place of this one on every server. On a new key that is not on all servers yet, it goes on with those.
pub async fn rotate_key(call: &Call) -> Done {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct Wish {
        remove_old: Option<bool>,
        kind: Option<String>,
    }
    #[derive(FromRow)]
    struct Old {
        organization_id: Option<String>,
        name: String,
        description: Option<String>,
        public_key: String,
        fingerprint: String,
        is_new: bool,
    }
    let me = creator(call).await?;
    let id = call.text(0)?;
    let wish: Wish = call.arg::<Option<Wish>>(1)?.unwrap_or_default();
    let kind = wish.kind.as_deref().map(is_quantum_safe).transpose()?;
    let old: Option<Old> =
        sqlx::query_as("select organization_id, name, description, public_key, fingerprint, rotation is not null and rotation <> 'null' as is_new from private_key where id = $1")
            .bind(&id)
            .fetch_optional(call.db())
            .await?;
    let old = old.ok_or_else(|| told("SSH key not found."))?;
    is_ours(&me, old.organization_id.as_deref())?;
    if rotate::is_running(&call.app, &id).await? {
        return Err(told(BUSY));
    }
    if old.is_new {
        sqlx::query("update private_key set rotation = rotation - 'error' where id = $1").bind(&id).execute(call.db()).await?;
        rotate::queue(&call.app, &id).await?;
        return Ok(json!({ "id": id, "publicKey": old.public_key, "fingerprint": old.fingerprint }));
    }
    let pair = keys::make(&keys::comment(&old.name), kind.unwrap_or_else(|| keys::is_quantum_safe(&old.public_key)))?;
    let next = new_id();
    let mut tx = call.db().begin().await?;
    // Of two clicks the second waits here, and finds the key of the first.
    sqlx::query("select 1 from private_key where id = $1 for update").bind(&id).execute(&mut *tx).await?;
    let (replaced, used): (bool, bool) =
        sqlx::query_as("select exists (select 1 from private_key where rotation->>'fromId' = $1), exists (select 1 from server where private_key_id = $1)")
            .bind(&id)
            .fetch_one(&mut *tx)
            .await?;
    if replaced {
        return Err(told("This key is being replaced already. Finish that on the new key."));
    }
    if !used {
        return Err(told("No server uses this key. Add a new key and delete this one instead."));
    }
    let rotation = Rotation {
        from_id: id.clone(),
        from_public_key: old.public_key,
        remove_old: wish.remove_old.unwrap_or(true),
        cleanup: Default::default(),
        failed: Vec::new(),
        error: None,
    };
    let saved = Saved {
        id: &next,
        organization_id: old.organization_id.as_deref(),
        name: &old.name,
        description: old.description.as_deref(),
        rotation: Some(rotation),
        user_id: &me.user.id,
    };
    save_key(&call.app, &mut *tx, saved, &pair).await?;
    sqlx::query("update private_key set name = name || ' (old)' where id = $1").bind(&id).execute(&mut *tx).await?;
    tx.commit().await?;
    rotate::queue(&call.app, &next).await?;
    log(call, &me, "key.rotate", format!("Replaced SSH key {}", old.name)).await;
    Ok(answer(&next, &pair))
}

/// A server may use its organization's keys, and with an admin of Root the instance's.
async fn usable_key(call: &Call, me: &Member, key_id: &str, owner: Option<&str>) -> Result<()> {
    let of: Option<Option<String>> = sqlx::query_scalar("select organization_id from private_key where id = $1").bind(key_id).fetch_optional(call.db()).await?;
    let of = of.ok_or_else(|| told("SSH key not found."))?;
    if of.as_deref() == owner || (of.is_none() && me.is_instance_admin) { Ok(()) } else { Err(told("This SSH key belongs to another organization.")) }
}

/* Servers */

async fn public_host(host: &str) -> Result<()> {
    if net::host_is_private(host).await {
        return Err(told("That address is private or does not resolve. Use the server's public address, or add it as a server that connects out."));
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Input {
    name: Option<String>,
    #[serde(deserialize_with = "given")]
    description: Option<Option<String>>,
    host: Option<String>,
    port: Option<i64>,
    username: Option<String>,
    private_key_id: Option<String>,
    data_dir: Option<String>,
    #[serde(deserialize_with = "given")]
    public_ip: Option<Option<String>>,
    #[serde(deserialize_with = "given")]
    wildcard_domain: Option<Option<String>>,
    sslip_fallback: Option<bool>,
    proxy_http_port: Option<i64>,
    proxy_https_port: Option<i64>,
    #[serde(deserialize_with = "given")]
    organization_ids: Option<Option<Vec<String>>>,
    #[serde(deserialize_with = "given")]
    owner_organization_id: Option<Option<String>>,
    build_concurrency: Option<i64>,
    #[serde(deserialize_with = "given")]
    deploy_timeout_minutes: Option<Option<i64>>,
    #[serde(deserialize_with = "given")]
    deploy_queue_limit: Option<Option<i64>>,
    image_retention: Option<i64>,
    metrics_retention_hours: Option<i64>,
    metrics_enabled: Option<bool>,
    image_scan: Option<bool>,
}

/// A text that may be left out; empty counts as none.
fn optional(v: Option<Option<String>>) -> Option<Option<String>> {
    v.map(|v| v.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()))
}

impl Input {
    /// In the shape that is saved.
    fn checked(mut self) -> Result<Self> {
        let matching = |v: String, field: &str, pattern: &Regex, why: &str| if pattern.is_match(&v) { Ok(v) } else { Err(told(format!("{field}: {why}"))) };
        self.name = self.name.map(|v| sized(&v, "name", 1, 60, "Enter a name")).transpose()?;
        self.description = optional(self.description);
        if let Some(Some(d)) = &self.description {
            sized(d, "description", 0, 200, "")?;
        }
        let host = self.host.map(|v| sized(&v, "host", 1, 1000, "Enter an IP address or hostname")).transpose()?;
        self.host = host.map(|v| matching(v, "host", &HOST, "Enter an IP address or hostname")).transpose()?;
        self.port = self.port.map(|v| whole(v, "port", 1, 65535)).transpose()?;
        let username = self.username.map(|v| sized(&v, "username", 1, 32, "Enter a valid user name")).transpose()?;
        self.username = username.map(|v| matching(v, "username", &USER, "Enter a valid user name")).transpose()?;
        if self.private_key_id.as_deref() == Some("") {
            return Err(told("privateKeyId: Choose an SSH key"));
        }
        self.data_dir = self.data_dir.map(|v| matching(v.trim().to_owned(), "dataDir", &DIR, "Use an absolute path like /data/serve")).transpose()?;
        self.public_ip = optional(self.public_ip);
        if self.public_ip.as_ref().and_then(Option::as_ref).is_some_and(|ip| ip.parse::<Ipv4Addr>().is_err()) {
            return Err(told("publicIp: Enter a valid IPv4 address"));
        }
        self.wildcard_domain = optional(self.wildcard_domain).map(|v| v.map(|d| d.to_lowercase()));
        if self.wildcard_domain.as_ref().and_then(Option::as_ref).is_some_and(|d| !is_domain(d)) {
            return Err(told("wildcardDomain: Enter a valid domain"));
        }
        for (v, field) in [(self.proxy_http_port, "proxyHttpPort"), (self.proxy_https_port, "proxyHttpsPort")] {
            v.map(|v| whole(v, field, 0, 65535)).transpose()?;
        }
        for (v, field, least, most) in [
            (self.build_concurrency, "buildConcurrency", 1, 1000),
            (self.deploy_timeout_minutes.flatten(), "deployTimeoutMinutes", 5, 10_080),
            (self.deploy_queue_limit.flatten(), "deployQueueLimit", 1, 100_000),
            (self.image_retention, "imageRetention", 1, 50),
            (self.metrics_retention_hours, "metricsRetentionHours", 1, 720),
        ] {
            v.map(|v| whole(v, field, least, most)).transpose()?;
        }
        Ok(self)
    }

    /// The columns that change.
    fn columns(&self) -> Map<String, Value> {
        let mut out = Map::new();
        let mut put = |name: &str, v: Option<Value>| {
            if let Some(v) = v {
                out.insert(name.into(), v);
            }
        };
        put("name", self.name.as_ref().map(|v| json!(v)));
        put("description", self.description.as_ref().map(|v| json!(v)));
        put("host", self.host.as_ref().map(|v| json!(v)));
        put("port", self.port.map(|v| json!(v)));
        put("username", self.username.as_ref().map(|v| json!(v)));
        put("private_key_id", self.private_key_id.as_ref().map(|v| json!(v)));
        put("data_dir", self.data_dir.as_ref().map(|v| json!(v)));
        put("public_ip", self.public_ip.as_ref().map(|v| json!(v)));
        put("wildcard_domain", self.wildcard_domain.as_ref().map(|v| json!(v)));
        put("sslip_fallback", self.sslip_fallback.map(|v| json!(v)));
        put("organization_ids", self.organization_ids.as_ref().map(|v| json!(v)));
        put("owner_organization_id", self.owner_organization_id.as_ref().map(|v| json!(v)));
        put("build_concurrency", self.build_concurrency.map(|v| json!(v)));
        put("deploy_timeout_minutes", self.deploy_timeout_minutes.map(|v| json!(v)));
        put("deploy_queue_limit", self.deploy_queue_limit.map(|v| json!(v)));
        put("image_retention", self.image_retention.map(|v| json!(v)));
        put("metrics_retention_hours", self.metrics_retention_hours.map(|v| json!(v)));
        put("metrics_enabled", self.metrics_enabled.map(|v| json!(v)));
        put("image_scan", self.image_scan.map(|v| json!(v)));
        out
    }
}

/// Columns of a new server, or those that change: each takes its type from the table.
async fn write(db: impl sqlx::PgExecutor<'_>, id: Option<&str>, columns: &Map<String, Value>) -> sqlx::Result<()> {
    if columns.is_empty() {
        return Ok(());
    }
    debug_assert!(columns.keys().all(|k| k.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')));
    let names = columns.keys().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(", ");
    let sql = match id {
        Some(_) => format!("update server set ({names}) = (select {names} from jsonb_populate_record(null::server, $1)), updated_at = now() where id = $2"),
        None => format!("insert into server ({names}) select {names} from jsonb_populate_record(null::server, $1) where $2::text is null"),
    };
    sqlx::query(sqlx::AssertSqlSafe(sql)).bind(Json(columns)).bind(id).execute(db).await.map(drop)
}

pub async fn create(call: &Call) -> Done {
    let me = creator(call).await?;
    let i = call.arg::<Input>(0)?.checked()?;
    let (Some(name), Some(host), Some(port), Some(username)) = (&i.name, &i.host, i.port, &i.username) else {
        return Err(told("Enter the server's name, address, port and user."));
    };
    let key_id = i.private_key_id.as_deref().ok_or_else(|| told("privateKeyId: Choose an SSH key"))?;
    let owner = owner(&me);
    limits::require_own_server(&call.app, owner).await?;
    if owner.is_some() {
        public_host(host).await?;
    }
    usable_key(call, &me, key_id, owner).await?;
    let id = new_id();
    let columns = json!({
        "id": id, "name": name, "description": i.description.flatten(), "host": host, "port": port, "username": username, "private_key_id": key_id,
        "data_dir": i.data_dir.as_deref().unwrap_or("/data/serve"), "public_ip": host.parse::<Ipv4Addr>().is_ok().then_some(host),
        // An organization's is its own. One of the instance is Root's alone until an admin shares it.
        "owner_organization_id": owner, "organization_ids": if owner.is_some() { json!([]) } else { json!([me.org.id]) },
        // The agent runs once someone wants it.
        "metrics_enabled": false,
    });
    write(call.db(), None, columns.as_object().expect("it is one")).await?;
    log(call, &me, "server.create", format!("Added server {name} ({host})")).await;
    Ok(json!({ "id": id }))
}

/// What is not in a `Row`.
#[derive(FromRow)]
struct More {
    metrics_enabled: bool,
    image_scan: bool,
    has_agent: bool,
    os_updates: Option<Value>,
}

impl More {
    async fn of(call: &Call, id: &str) -> Result<Self> {
        Ok(sqlx::query_as("select metrics_enabled, image_scan, agent is not null as has_agent, os_updates from server where id = $1").bind(id).fetch_one(call.db()).await?)
    }
}

/// What runs on a server for other organizations.
async fn foreign_work(app: &App, id: &str, organization_id: &str) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "select s.name from service s join project p on p.id = s.project_id where p.organization_id <> $2
           and (s.server_id = $1 or coalesce(s.distribution->'extraServerIds', '[]') @> jsonb_build_array($1::text) or s.distribution->>'buildServerId' = $1)
         union all select 'tunnel ' || name from cloudflare_tunnel where server_id = $1 and organization_id <> $2
         union all select 'certificate ' || name from certificate where server_id = $1 and organization_id <> $2",
    )
    .bind(id)
    .bind(organization_id)
    .fetch_all(&app.db)
    .await
}

/// A server gets another owner: what has to be true, and the key that goes with it.
async fn check_owner(call: &Call, i: &Input, before: &Row, to: Option<&str>) -> Result<Option<String>> {
    if before.is_local && to.is_some() {
        return Err(told("The server the dashboard runs on stays with the instance."));
    }
    if let Some(to) = to {
        let exists: bool = sqlx::query_scalar("select exists (select 1 from organization where id = $1)").bind(to).fetch_one(call.db()).await?;
        if !exists {
            return Err(told("Organization not found."));
        }
        // The new owner is root on the machine: nothing of others may stay. An organization's server is reached at its
        // public address, never through the instance's tailnet.
        if before.tailscale.is_some() {
            return Err(told(
                "This server is in the instance's tailnet. Stop using Tailscale for it first (on its page); an organization's server is reached at its public address.",
            ));
        }
        let others = foreign_work(&call.app, &before.id, to).await?;
        if !others.is_empty() {
            return Err(told(format!("Move these off the server first; they belong to other organizations: {}.", others.join(", "))));
        }
        if before.tunnel.is_none() {
            public_host(i.host.as_ref().unwrap_or(&before.host)).await?;
        }
    }
    // Its key goes with it, unless another server needs that.
    let Some(key_id) = i.private_key_id.as_ref().or(before.private_key_id.as_ref()) else { return Ok(None) };
    let of: Option<Option<String>> = sqlx::query_scalar("select organization_id from private_key where id = $1").bind(key_id).fetch_optional(call.db()).await?;
    if of.is_none_or(|of| of.as_deref() == to) {
        return Ok(None);
    }
    let others: Vec<String> = sqlx::query_scalar("select name from server where private_key_id = $1 and id <> $2").bind(key_id).bind(&before.id).fetch_all(call.db()).await?;
    if !others.is_empty() {
        return Err(told(format!("Its SSH key is also used by {}. Give this server its own key first.", others.join(", "))));
    }
    Ok(Some(key_id.clone()))
}

/// Takes the old owner's token and certificates from the machine.
async fn clear_proxy(app: &Shared, before: &Row) -> Result<()> {
    let m = app.machine(&before.id).await.map_err(|_| told(format!("{} could not be reached to clear its proxy. Try again when it is online.", before.name)))?;
    let work = async {
        proxy::remove(&m).await?;
        setup::clear(&m, &m.path("proxy"), &["traefik-data", "caddy-data"]).await?;
        setup::clear(&m, &m.path("letsencrypt"), &["serve-cloudflare"]).await?;
        setup::clear(&m, m.dir().trim_end_matches('/'), &["letsencrypt-creds"]).await
    };
    if let Err(e) = work.await {
        // The owner stays the same, so its sites have to come back.
        let app = app.clone();
        tokio::spawn(async move {
            let _ = proxy::ensure(&app, &m).await;
        });
        return Err(told(format!("Could not clear the proxy of {}: {}. Try again when it is online.", before.name, proxy::explain(&e))));
    }
    Ok(())
}

/// It leaves the private networks of organizations that it is not theirs or shared with any more.
async fn leave_networks(app: &App, id: &str) -> Result<()> {
    let after = Row::load(&app.db, id).await?;
    let joined: Vec<(String, Option<String>)> =
        sqlx::query_as("select n.id, n.organization_id from private_network_member m join private_network n on n.id = m.network_id where m.server_id = $1")
            .bind(id)
            .fetch_all(&app.db)
            .await?;
    let fits = |of: &Option<String>| of.as_ref().map_or(after.owner_organization_id.is_none(), |o| after.allows(o));
    let stale: Vec<String> = joined.into_iter().filter(|(_, of)| !fits(of)).map(|(id, _)| id).collect();
    if !stale.is_empty() {
        sqlx::query("delete from private_network_member where server_id = $1 and network_id = any($2)").bind(id).bind(stale).execute(&app.db).await?;
        sync_mesh(app).await?;
    }
    Ok(())
}

pub async fn sync_mesh(app: &App) -> sqlx::Result<()> {
    enqueue(&app.db, Job { kind: "mesh.sync", payload: json!({}), key: Some("mesh"), ..Job::default() }).await.map(drop)
}

pub async fn update(call: &Call) -> Done {
    let id = call.text(0)?;
    let (me, before) = servers::managed(&call.app, &call.headers, &id).await?;
    let app = &call.app;
    let i = call.arg::<Input>(1)?.checked()?;
    let more = More::of(call, &id).await?;
    if (i.organization_ids.is_some() || i.owner_organization_id.is_some()) && !me.is_instance_admin {
        return Err(told("Only admins of the Root organization can share a server or change its owner."));
    }
    let new_owner = i.owner_organization_id.clone().filter(|o| *o != before.owner_organization_id);
    let moved_key = match &new_owner {
        Some(to) => check_owner(call, &i, &before, to.as_deref()).await?,
        None => None,
    };
    let owner = i.owner_organization_id.clone().unwrap_or_else(|| before.owner_organization_id.clone());
    if let Some(key) = i.private_key_id.as_ref().filter(|k| Some(*k) != before.private_key_id.as_ref()) {
        usable_key(call, &me, key, owner.as_deref()).await?;
    }
    // A key of the instance may open other machines: only its admins say where it is used.
    let new_host = i.host.as_ref().filter(|h| **h != before.host);
    let new_port = i.port.filter(|p| *p != i64::from(before.port));
    let moved = new_host.is_some() || new_port.is_some() || i.username.as_ref().is_some_and(|u| *u != before.username);
    if let Some(key) = i.private_key_id.as_ref().or(before.private_key_id.as_ref()).filter(|_| moved && !me.is_instance_admin) {
        let of: Option<Option<String>> = sqlx::query_scalar("select organization_id from private_key where id = $1").bind(key).fetch_optional(call.db()).await?;
        if of.is_some_and(|of| of != before.owner_organization_id) {
            return Err(told("This server signs in with an SSH key of the instance. Choose a key of your organization first."));
        }
    }
    if let Some(host) = new_host.filter(|_| new_owner.is_none() && before.owner_organization_id.is_some() && before.tunnel.is_none()) {
        public_host(host).await?;
    }
    if before.is_local && (i.host.is_some() || i.port.is_some() || i.username.is_some() || i.private_key_id.is_some() || i.data_dir.is_some()) {
        return Err(told("The connection of this server cannot change: the dashboard runs on it."));
    }
    // Names below it need no proof later, so it is proven now.
    if let Some(Some(domain)) = i.wildcard_domain.as_ref().filter(|d| **d != before.wildcard_domain && !me.is_instance_admin) {
        let name = format!("*.{domain}");
        if let Some(why) = domains::ownership(app, &me.org.id, false, &name).await?.problem(&name) {
            return Err(told(why));
        }
    }
    // This machine's ports are those of its environment until some are saved.
    let current =
        app.machine(&id).await.ok().map_or((before.proxy_http_port.into(), before.proxy_https_port.into()), |m| (i64::from(m.proxy_ports().0), i64::from(m.proxy_ports().1)));
    let ports = (i.proxy_http_port.unwrap_or(current.0), i.proxy_https_port.unwrap_or(current.1));
    let new_ports = ports != current;
    if new_ports && ports.0 == ports.1 && ports.0 != 0 {
        return Err(told("HTTP and HTTPS need different ports."));
    }
    // It answers on 127.0.0.1 only then, where nothing could be in front of these two.
    if new_ports && before.trusted_proxies.as_ref().is_some_and(|t| t["machine"] == true) && (ports.0 == 80 || ports.1 == 443) {
        return Err(told("Visitor IP trusts a proxy on this machine, which must own ports 80 and 443. Turn that off in Visitor IP first, or keep other ports."));
    }
    let mut columns = i.columns();
    if new_ports {
        columns.extend([("proxy_http_port".into(), ports.0.into()), ("proxy_https_port".into(), ports.1.into()), ("proxy_ports_customized".into(), true.into())]);
    }
    if let Some(to) = &new_owner {
        // An organization's is shared with nobody. Back with the instance it is shared as chosen, and its old owner goes
        // on deploying to it.
        let shared = match to {
            Some(_) => Some(Vec::new()),
            None => i.organization_ids.clone().unwrap_or_else(|| before.organization_ids.clone()).map(|mut all| {
                all.extend(before.owner_organization_id.clone());
                let mut seen = std::collections::HashSet::new();
                all.retain(|o| seen.insert(o.clone()));
                all
            }),
        };
        columns.insert("organization_ids".into(), json!(shared));
        // The old owner's Cloudflare account gets no more certificates for it.
        let traefik = &before.proxy_config["traefik"];
        if traefik["acmeChallenge"] == "dns-cloudflare" && traefik["cloudflareAccountId"].as_str().is_some_and(|a| !a.is_empty()) {
            let mut config = before.proxy_config.clone();
            config["traefik"]["acmeChallenge"] = "http".into();
            config["traefik"]["cloudflareAccountId"] = Value::Null;
            columns.insert("proxy_config".into(), config);
        }
    }
    // Another machine has another key.
    if new_host.is_some() || new_port.is_some() {
        columns.insert("host_key".into(), Value::Null);
    }
    if new_owner.is_some() && before.status != "pending" {
        clear_proxy(app, &before).await?;
    }
    let mut tx = call.db().begin().await?;
    write(&mut *tx, Some(&id), &columns).await?;
    if new_owner.is_some() {
        // Earlier settings can hold secrets of the old owner.
        sqlx::query("delete from proxy_history where server_id = $1").bind(&id).execute(&mut *tx).await?;
    }
    if let Some(key) = moved_key {
        sqlx::query("update private_key set organization_id = $2 where id = $1").bind(key).bind(&owner).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    app.machines.forget(&id).await;
    if new_owner.is_some() || i.organization_ids.as_ref().is_some_and(|o| *o != before.organization_ids) {
        leave_networks(app, &id).await?;
        if new_owner.is_some()
            && before.status == "ready"
            && let Ok(m) = app.machine(&id).await
        {
            let _ = proxy::ensure(app, &m).await;
        }
    }
    if let Some(on) = i.metrics_enabled.filter(|on| *on != more.metrics_enabled && !before.is_local && before.status == "ready") {
        // Now and not in the worker's next round; it can take a while.
        let (app, id) = (app.clone(), id.clone());
        tokio::spawn(async move {
            let Ok(m) = app.machine(&id).await else { return };
            let done = if on { agent::ensure(&app, &m, &|_| {}).await.map(drop) } else { agent::remove(&app, &m).await };
            if let Err(e) = done {
                tracing::warn!("The metrics agent of {id}: {e:#}");
            }
        });
    }
    match i.image_scan.filter(|on| *on != more.image_scan) {
        Some(true) => scan::queue_due(app).await?,
        Some(false) => {
            let (app, id) = (app.clone(), id.clone());
            tokio::spawn(async move {
                if let Ok(m) = app.machine(&id).await
                    && let Err(e) = scan::turn_off(&app.db, &m).await
                {
                    tracing::warn!("The scanner on {id}: {e:#}");
                }
            });
        }
        None => {}
    }
    let new_key = i.private_key_id.as_ref().is_some_and(|k| Some(k) != before.private_key_id.as_ref());
    if (moved || new_key || i.data_dir.as_ref().is_some_and(|d| *d != before.data_dir)) && !before.is_local {
        setup::queue(app, &id, false).await?;
    }
    if new_ports && (before.is_local || before.status == "ready") {
        // Now, so that a port that is taken is said here, and nothing changes.
        let m = app.machine(&id).await?;
        if let Err(e) = proxy::ensure(app, &m).await {
            sqlx::query("update server set proxy_http_port = $2, proxy_https_port = $3, proxy_ports_customized = $4 where id = $1")
                .bind(&id)
                .bind(before.proxy_http_port)
                .bind(before.proxy_https_port)
                .bind(before.proxy_ports_customized)
                .execute(call.db())
                .await?;
            app.machines.forget(&id).await;
            return Err(told(proxy::explain(&e)));
        }
    }
    log(call, &me, "server.update", format!("Updated server {}", i.name.as_ref().unwrap_or(&before.name))).await;
    Ok(Value::Null)
}

/// Checks it, and installs Docker when asked.
pub async fn validate(call: &Call) -> Done {
    let (me, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    if row.is_local {
        return Err(told("This server is always connected."));
    }
    let install = call.arg::<Value>(1)?["installDocker"] == true;
    sqlx::query("update server set status = 'validating', status_message = 'Queued', setup_log = '' where id = $1").bind(&row.id).execute(call.db()).await?;
    setup::queue(&call.app, &row.id, install).await?;
    log(call, &me, "server.validate", if install { format!("Started Docker installation on {}", row.name) } else { format!("Validated server {}", row.name) }).await;
    Ok(Value::Null)
}

/// Forgets the key that the server showed, after it was installed again.
pub async fn reset_host_key(call: &Call) -> Done {
    let (me, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    sqlx::query("update server set host_key = null where id = $1").bind(&row.id).execute(call.db()).await?;
    call.app.machines.forget(&row.id).await;
    if !row.is_local {
        // Nothing connects before a key is kept again.
        setup::queue(&call.app, &row.id, false).await?;
    }
    log(call, &me, "server.update", format!("Reset the SSH host key of {}", row.name)).await;
    Ok(Value::Null)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Removal {
    /// Takes the machine out of the tailnet too.
    remove_tailnet_device: bool,
    /// What becomes of its services: "stop" or "keep".
    services: Option<String>,
    remove_data: bool,
    remove_proxy: Option<bool>,
    remove_tunnels: Option<bool>,
    password: Option<String>,
}

fn list(names: &[String]) -> String {
    names.join(", ")
}

/// Removes a server. Its services are deleted, or go on running while Serve forgets them.
pub async fn delete(call: &Call) -> Done {
    let id = call.text(0)?;
    let (me, row) = servers::managed(&call.app, &call.headers, &id).await?;
    let (app, db) = (&call.app, call.db());
    if row.is_local {
        return Err(told("The server the dashboard runs on cannot be removed."));
    }
    let o: Removal = call.arg::<Option<Removal>>(1)?.unwrap_or_default();
    let keep = match o.services.as_deref() {
        None | Some("stop") => false,
        Some("keep") => true,
        Some(_) => return Err(told("services: Choose whether to stop them or keep them running")),
    };
    let here = Service::on_server(db, &id).await?;
    let n = here.len();
    if n > 0 && o.services.is_none() {
        return Err(told(format!("{n} service{} on this server. Choose whether to stop them or keep them running.", if n == 1 { " runs" } else { "s run" })));
    }
    // A copy of a database that runs elsewhere would be on no server.
    let copies: Vec<String> = sqlx::query_scalar(
        "select name from service where server_id <> $1 and coalesce(database->'replica'->'instances', '[]') @> jsonb_build_array(jsonb_build_object('serverId', $1::text))",
    )
    .bind(&id)
    .fetch_all(db)
    .await?;
    if !copies.is_empty() {
        let (has, it) = if copies.len() == 1 { ("has a read replica", "it") } else { ("have read replicas", "them") };
        return Err(told(format!("{} {has} on this server. Remove {it} in the database settings first.", list(&copies))));
    }
    let users: Vec<String> =
        sqlx::query_scalar("select name from service where coalesce(distribution->'extraServerIds', '[]') @> jsonb_build_array($1::text) or distribution->>'buildServerId' = $1")
            .bind(&id)
            .fetch_all(db)
            .await?;
    if !users.is_empty() {
        let uses = if users.len() == 1 { "uses" } else { "use" };
        return Err(told(format!("{} {uses} this server to build or run. Remove it in their Servers & registry settings first.", list(&users))));
    }
    prove(call, &me.user.id, o.password.as_deref()).await?;
    let more = More::of(call, &id).await?;
    let brief = async |work: &str| -> Option<()> {
        // While Serve can still reach it. One that is gone does not hold this up.
        let done = timeout(Duration::from_secs(30), async {
            let m = app.machine(&id).await?;
            match work {
                "mesh" => mesh::sync::tear_down(&m).await,
                "agent" => agent::remove(app, &m).await,
                _ => {
                    setup::remove_own(&m).await;
                    Ok(())
                }
            }
        });
        done.await.ok()?.ok()
    };
    if row.mesh.as_ref().is_some_and(|m| m["state"].as_str().is_some_and(|s| s != "off")) {
        brief("mesh").await;
    }
    if more.has_agent {
        brief("agent").await;
    }
    if let Some(ts) = &row.tailscale {
        let tailnet = Tailnet::find(app, ts["tailnetId"].as_str()).await?;
        if let Some(device) = ts["deviceId"].as_str().filter(|_| o.remove_tailnet_device) {
            // First: one that stays keeps the server, so that nothing is half done.
            let Some(t) = &tailnet else {
                return Err(told(
                    "The tailnet is no longer connected, so Serve cannot remove the device. Remove it in the Tailscale admin console, or remove the server without it.",
                ));
            };
            t.client(app)
                .delete_device(device)
                .await
                .map_err(|e| told(format!("{e:#} Remove the server without removing the device, then remove it in the Tailscale admin console.")))?;
        }
        if let (Some(t), Some(key)) = (&tailnet, ts["authKeyId"].as_str()) {
            let _ = t.client(app).delete_key(key).await;
        }
    }
    if n > 0 {
        teardown(app, &here, How { volumes: o.remove_data, leave_running: keep, now: !keep, user_id: Some(&me.user.id) }).await?;
    }
    // Services that go on may still answer through the proxy and the tunnels.
    if !(keep && o.remove_proxy == Some(false)) {
        brief("own").await;
    }
    if !(keep && o.remove_tunnels == Some(false)) {
        let all: Vec<String> = sqlx::query_scalar("select id from cloudflare_tunnel where server_id = $1").bind(&id).fetch_all(db).await?;
        for t in all {
            if let Err(e) = tunnels::delete(app, &t).await {
                tracing::warn!("The tunnel {t} of a server that is removed: {e:#}");
            }
        }
    }
    sqlx::query("delete from server where id = $1").bind(&id).execute(db).await?;
    app.machines.forget(&id).await;
    if row.mesh.as_ref().is_some_and(|m| m["enabled"] == true) {
        sync_mesh(app).await?;
    }
    let message = if n == 0 {
        format!("Removed server {}", row.name)
    } else {
        let s = if n == 1 { "" } else { "s" };
        format!("Removed server {} and {} its {n} service{s}{}", row.name, if keep { "forgot" } else { "deleted" }, if keep { " (still running there)" } else { "" })
    };
    log(call, &me, "server.delete", message).await;
    Ok(Value::Null)
}

pub async fn check_packages(call: &Call) -> Done {
    let (_, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    updates::queue_check(&call.app, &row.id, false).await?;
    Ok(Value::Null)
}

pub async fn install_packages(call: &Call) -> Done {
    let (_, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    let what: Value = call.arg(1)?;
    let named: Option<Vec<String>> = if what == "all" { None } else { Some(call.arg(1)?) };
    if named.as_ref().is_some_and(|n| !(1..=2000).contains(&n.len()) || n.iter().any(|p| p.len() > 128)) {
        return Err(told("Choose the packages to update."));
    }
    let saved = More::of(call, &row.id).await?.os_updates.filter(Value::is_object);
    if saved.as_ref().is_some_and(|s| s["run"]["state"] == "running") {
        return Err(told("Updates are being installed already."));
    }
    if row.is_local && named.iter().flatten().any(|n| updates::is_docker(n)) {
        return Err(told(updates::HOLDS_SERVE));
    }
    if named.is_some() && saved.as_ref().is_some_and(|s| s["manager"] == "pacman") {
        return Err(told(updates::ALL_OR_NONE));
    }
    // It shows as running at once; the job fills in the log.
    let run = json!({ "state": "running", "startedAt": now_iso(), "finishedAt": null, "what": what, "error": null, "log": "Waiting to start…\n" });
    sqlx::query("update server set os_updates = os_updates || jsonb_build_object('run', $2::jsonb) where id = $1 and os_updates is not null")
        .bind(&row.id)
        .bind(run)
        .execute(call.db())
        .await?;
    let job =
        Job { kind: "server.os-updates", payload: json!({ "serverId": row.id, "op": "install", "what": what }), key: Some(&format!("server-os:{}", row.id)), ..Job::default() };
    enqueue(call.db(), job).await?;
    Ok(Value::Null)
}

/// New services go there unless someone picks another.
pub async fn make_default(call: &Call) -> Done {
    let me = call.member().await?;
    if !me.is_admin {
        return Err(told("Only admins of the organization choose its default server."));
    }
    let id = call.text(0)?;
    let all = dashboard::servers::for_organization(call.db(), &me.org.id).await?;
    let s = all.into_iter().find(|s| s.id == id).ok_or_else(|| told("This organization cannot deploy to that server."))?;
    if !s.is_local && s.status != "ready" {
        return Err(told(format!("{} is not ready yet. Validate it first.", s.name)));
    }
    settings::save(call.db(), &format!("defaultServer:{}", me.org.id), Some(&json!(id))).await?;
    log(call, &me, "server.update", format!("Made {} the default server", s.name)).await;
    Ok(Value::Null)
}

pub async fn clean_up(call: &Call) -> Done {
    let id = call.arg::<Option<String>>(0)?.unwrap_or_else(|| machine::LOCAL.into());
    let (_, row) = servers::managed(&call.app, &call.headers, &id).await?;
    enqueue(call.db(), Job { kind: "cleanup", payload: json!({ "full": true, "serverId": row.id }), key: Some(&format!("cleanup:{}", row.id)), ..Job::default() }).await?;
    Ok(Value::Null)
}

/* Servers that connect out */

/// The address of the dashboard as the browser sees it: the join command loads from there.
pub fn origin(text: &str) -> Result<Url> {
    let url = Url::parse(text).map_err(|_| told("origin: Invalid URL"))?;
    if matches!(url.scheme(), "http" | "https") { Ok(url) } else { Err(told("Open the dashboard over http or https.")) }
}

pub fn join_command(origin: &Url, path: &str, token: &str) -> String {
    let url = origin.join(&format!("/api/servers/join/{path}{token}")).map(String::from).unwrap_or_default();
    format!("curl -fsSL {} | sudo bash", machine::sh(&url))
}

/// The address of this machine, which the servers connect to.
fn own_address(text: &str) -> Result<String> {
    let address = text.trim().to_lowercase();
    if !host_name(&address) {
        return Err(told("address: Enter this Serve machine's public IP or host name"));
    }
    if address.starts_with("localhost") || address.starts_with("127.") || address == "0.0.0.0" {
        return Err(told("address: This address only works on the machine itself. Enter this Serve machine's public IP or host name."));
    }
    Ok(address)
}

/// What a server that joins by a command has in common, however it connects.
pub struct Joining {
    pub name: String,
    pub username: String,
    pub port: i64,
}

impl Joining {
    pub fn read(name: &str, username: &str, port: i64) -> Result<Self> {
        let name = sized(name, "name", 1, 60, "Enter a name")?;
        let username = sized(username, "username", 1, 32, "Enter a user name")?;
        if !JOIN_USER.is_match(&username) {
            return Err(told("username: Enter a user name"));
        }
        Ok(Self { name, username, port: whole(port, "sshPort", 1, 65535)? })
    }

    /// Saves it with a key of its own. `how`: the column that says how it is reached.
    pub async fn save(&self, call: &Call, me: &Member, tx: &mut sqlx::PgConnection, owner: Option<&str>, about: &str, waiting: &str, how: (&str, Value)) -> Result<String> {
        let word = self.name.to_lowercase().split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
        let pair = keys::make(&format!("serve-{word}"), false)?;
        let (id, key_id) = (new_id(), new_id());
        let name = format!("{} key", self.name);
        save_key(&call.app, &mut *tx, Saved { id: &key_id, organization_id: owner, name: &name, description: Some(about), rotation: None, user_id: &me.user.id }, &pair).await?;
        let mut columns = json!({
            // Its name until it joins, then the machine's own.
            "id": id, "name": self.name, "host": ids::slugify(&self.name, 63), "port": self.port, "username": self.username, "private_key_id": key_id, "owner_organization_id": owner,
            "organization_ids": if owner.is_some() { json!([]) } else { json!([me.org.id]) }, "status": "pending", "status_message": waiting, "metrics_enabled": false,
            // Nothing on the internet reaches it: its proxy serves Cloudflare Tunnels and takes no ports.
            "proxy_http_port": 0, "proxy_https_port": 0,
        });
        columns[how.0] = how.1;
        write(&mut *tx, None, columns.as_object().expect("it is one")).await?;
        Ok(id)
    }
}

pub async fn create_tunnel(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct New {
        name: String,
        username: String,
        ssh_port: i64,
        address: String,
        origin: String,
    }
    let me = creator(call).await?;
    let owner = owner(&me);
    let n: New = call.arg(0)?;
    let joining = Joining::read(&n.name, &n.username, n.ssh_port)?;
    let (address, origin) = (own_address(&n.address)?, origin(&n.origin)?);
    limits::require_own_server(&call.app, owner).await?;
    let token = Token::new();
    let mut tx = call.db().begin().await?;
    // One at a time: two new ones never get the same port.
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve-tunnel-relay'))").execute(&mut *tx).await?;
    let taken: Vec<i64> = sqlx::query_scalar("select (tunnel->>'relayPort')::bigint from server where tunnel->>'relayPort' is not null").fetch_all(&mut *tx).await?;
    let port = join::free_port(&taken).ok_or_else(|| told("No more servers can connect out."))?;
    let tunnel = json!({
        "relayPort": port, "clientKey": null, "tokenHash": token.hash, "tokenExpiresAt": token.expires_at, "address": address, "port": join::port(), "connectedAt": null, "remote": null,
    });
    let about = "Made for a server that connects out; its join command authorizes it.";
    let id = joining.save(call, &me, &mut tx, owner, about, "Waiting for the server to connect", ("tunnel", tunnel)).await?;
    tx.commit().await?;
    // The worker listens now, not in a few seconds.
    enqueue(call.db(), Job { kind: "tunnel.sync", payload: json!({}), key: Some("tunnel"), ..Job::default() }).await?;
    log(call, &me, "server.create", format!("Added server {} (connects out)", joining.name)).await;
    Ok(json!({ "id": id, "command": join_command(&origin, "", &token.token), "expiresAt": token.expires_at }))
}

/// A new join command; the old one stops working.
pub async fn new_join_command(call: &Call) -> Done {
    let (me, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    let Some(tunnel) = row.tunnel.as_ref().filter(|t| t.is_object()) else { return Err(told("This server does not connect out.")) };
    let address = match call.arg::<Option<String>>(2)? {
        Some(a) => own_address(&a)?,
        None => tunnel["address"].as_str().unwrap_or_default().to_owned(),
    };
    let origin = origin(&call.text(1)?)?;
    let token = Token::new();
    // Only these: the worker may note the connection at the same moment.
    sqlx::query("update server set tunnel = tunnel || $2 where id = $1")
        .bind(&row.id)
        .bind(json!({ "tokenHash": token.hash, "tokenExpiresAt": token.expires_at, "address": address, "port": join::port() }))
        .execute(call.db())
        .await?;
    log(call, &me, "server.update", format!("Created a new join command for {}", row.name)).await;
    Ok(json!({ "command": join_command(&origin, "", &token.token), "expiresAt": token.expires_at }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs() {
        let read = |v: Value| serde_json::from_value::<Input>(v).unwrap().checked();
        let said = |v: Value| match read(v) {
            Err(super::super::Failure::Told(t)) => t,
            _ => String::new(),
        };
        let i = read(json!({ "description": " ", "publicIp": "", "deployQueueLimit": null, "host": " a.b ", "wildcardDomain": "Apps.Example.com" })).ok().unwrap();
        assert_eq!(Value::Object(i.columns()), json!({ "description": null, "host": "a.b", "public_ip": null, "wildcard_domain": "apps.example.com", "deploy_queue_limit": null }));
        assert!(
            said(json!({ "username": "a b" })).starts_with("username:") && said(json!({ "port": 0 })).starts_with("port:") && said(json!({ "dataDir": "x" })).contains("absolute")
        );
        assert!(
            said(json!({ "publicIp": "1.2.3" })).contains("IPv4")
                && said(json!({ "wildcardDomain": "x" })).contains("valid domain")
                && said(json!({ "name": "" })).contains("Enter a name")
        );
        assert!(own_address("LOCALHOST").is_err() && own_address("1.2.3.4").is_ok_and(|a| a == "1.2.3.4") && own_address("a b").is_err());
        assert_eq!(join_command(&origin("https://s.test:1/x").ok().unwrap(), "", "t"), "curl -fsSL 'https://s.test:1/api/servers/join/t' | sudo bash");
        assert!(origin("ftp://x").is_err() && origin("x").is_err());
    }
}
