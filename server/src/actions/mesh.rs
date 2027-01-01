//! Private networks between servers.

use std::{
    collections::{HashMap, HashSet},
    net::{Ipv4Addr, Ipv6Addr},
    sync::LazyLock,
    time::Duration,
};

use curve25519_dalek::{MontgomeryPoint, scalar::clamp_integer};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgConnection};

use super::{
    Call, Done, Result,
    servers::{creator, host_name, log, owner, sync_mesh},
    sized, told, whole,
};
use crate::{
    access::session::Member,
    common::ids::new_id,
    machine::{Options, Row},
    mesh::impact::{self, Change},
    servers,
};

const PORT: i64 = 51_820;
const MOST: i32 = 254;

/// Why other servers cannot connect to an address.
fn problem(address: &str) -> Option<&'static str> {
    if address.is_empty() {
        return Some("Enter the address the other servers reach this one at.");
    }
    let (v4, v6) = (address.parse::<Ipv4Addr>().ok(), address.parse::<Ipv6Addr>().ok());
    if v4.is_none() && v6.is_none() && !host_name(address) {
        return Some("Enter an IP address or a host name, without a port.");
    }
    let here = address.to_lowercase().starts_with("localhost")
        || v4.is_some_and(|ip| ip.is_loopback() || ip.is_unspecified())
        || v6.is_some_and(|ip| ip.is_loopback() || ip.is_unspecified());
    here.then_some("This address only works on the server itself. Enter an address the other servers can reach.")
}

/// A WireGuard key pair as `wg` writes it: the private and the public one.
fn key_pair() -> (String, String) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use rand::RngCore;
    let mut secret = [0; 32];
    rand::rng().fill_bytes(&mut secret);
    let secret = clamp_integer(secret);
    (STANDARD.encode(secret), STANDARD.encode(MontgomeryPoint::mul_base_clamped(secret).to_bytes()))
}

#[derive(FromRow)]
struct Network {
    id: String,
    name: String,
    organization_id: Option<String>,
}

impl Network {
    async fn find(db: impl sqlx::PgExecutor<'_>, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as("select id, name, organization_id from private_network where id = $1").bind(id).fetch_optional(db).await
    }

    /// Root's admins, and those of the organization whose it is.
    fn managed_by(&self, me: &Member) -> bool {
        me.is_instance_admin || (me.is_admin && self.organization_id.as_ref() == Some(&me.org.id))
    }

    /// An organization's network has its own servers and those shared with it; the instance's only instance servers.
    fn fits(&self, s: &Row) -> bool {
        self.organization_id.as_ref().map_or(s.owner_organization_id.is_none(), |o| s.allows(o))
    }

    fn need_fit(&self, me: &Member, s: &Row) -> Result<()> {
        if me.is_instance_admin || self.fits(s) { Ok(()) } else { Err(told(format!("{} belongs to another organization, so it cannot join {}.", s.name, self.name))) }
    }

    /// A server shared with an organization goes into its networks by its admins too.
    fn may_place(&self, me: &Member, s: &Row) -> bool {
        s.managed_by(me) || (self.managed_by(me) && self.fits(s))
    }
}

async fn network(call: &Call, id: &str) -> Result<(Member, Network)> {
    let me = call.member().await?;
    let n = Network::find(call.db(), id).await?.ok_or_else(|| told("Private network not found."))?;
    if n.managed_by(&me) { Ok((me, n)) } else { Err(told("Only admins of the organization that owns this private network, or Root admins, can change it.")) }
}

fn network_name(text: &str) -> Result<String> {
    sized(text, "", 1, 40, "Enter a name.").map_err(|e| if text.trim().is_empty() { e } else { told("Use 40 characters or fewer.") })
}

fn is(e: &sqlx::Error, code: &str) -> bool {
    e.as_database_error().and_then(|d| d.code()).is_some_and(|c| c == code)
}

/// Saves a network, new or with a new name. Of two with one name in an organization the second is refused.
async fn save_name(db: &mut PgConnection, id: &str, name: &str, organization_id: Option<&str>, is_new: bool) -> Result<()> {
    let taken = || told(format!("A private network named \"{name}\" already exists."));
    let exists: bool = sqlx::query_scalar("select exists (select 1 from private_network where lower(name) = lower($1) and organization_id is not distinct from $2 and id <> $3)")
        .bind(name)
        .bind(organization_id)
        .bind(id)
        .fetch_one(&mut *db)
        .await?;
    if exists {
        return Err(taken());
    }
    let sql = if is_new {
        "insert into private_network (id, name, organization_id) values ($1, $2, $3)"
    } else {
        "update private_network set name = $2 where id = $1 and $3::text is not distinct from organization_id"
    };
    match sqlx::query(sql).bind(id).bind(name).bind(organization_id).execute(db).await {
        Err(e) if is(&e, "23505") => Err(taken()),
        done => Ok(done.map(drop)?),
    }
}

/// Puts a server in networks. One that went away a moment ago is said so.
async fn add(db: &mut PgConnection, server_ids: &[String], network_ids: &[String], gone: &str) -> Result<()> {
    let sql = "insert into private_network_member (network_id, server_id) select n, s from unnest($1::text[]) n, unnest($2::text[]) s on conflict do nothing";
    match sqlx::query(sql).bind(network_ids).bind(server_ids).execute(db).await {
        Err(e) if is(&e, "23503") => Err(told(gone)),
        done => Ok(done.map(drop)?),
    }
}

/// One change at a time: two servers never take one slot.
async fn lock(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve-mesh'))").execute(db).await.map(drop)
}

/* A server */

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Input {
    enabled: bool,
    endpoint: Option<String>,
    /// Nothing can connect to it: it connects to the others.
    nat: Option<bool>,
    port: Option<i64>,
    /// When it joins: the networks to be in, and a new one.
    networks: Option<Vec<String>>,
    new_network: Option<String>,
}

const GONE: &str = "That private network no longer exists. Reload the page.";

async fn change(call: &Call, me: &Member, id: &str, i: Input) -> Result<()> {
    if let Some(p) = i.port {
        whole(p, "port", 1, 65535)?;
    }
    let mut tx = call.db().begin().await?;
    lock(&mut tx).await?;
    let row = Row::load(&call.app.db, id).await?;
    let before = row.mesh.clone().filter(Value::is_object);
    let was_in = before.as_ref().is_some_and(|m| m["enabled"] == true);
    let mut mesh = before.clone().unwrap_or_else(|| json!({}));
    let put = |mesh: &mut Value, values: &[(&str, Value)]| values.iter().for_each(|(k, v)| mesh[*k] = v.clone());
    let mut index = row.mesh_index;
    if i.enabled {
        if !row.is_local && row.status != "ready" {
            return Err(told("Finish setting up this server first."));
        }
        if !was_in {
            let mut ids: Vec<String> = i.networks.unwrap_or_default();
            if let Some(name) = i.new_network.as_deref().filter(|n| !n.is_empty()) {
                let new = new_id();
                save_name(&mut tx, &new, &network_name(name)?, row.owner_organization_id.as_deref(), true).await?;
                ids.push(new);
            }
            let mut seen = HashSet::new();
            ids.retain(|n| seen.insert(n.clone()));
            if ids.is_empty() {
                return Err(told("Choose a private network for this server."));
            }
            for n in &ids {
                let n = Network::find(&mut *tx, n).await?.ok_or_else(|| told(GONE))?;
                if !n.managed_by(me) {
                    return Err(told(format!("You cannot add servers to {}.", n.name)));
                }
                n.need_fit(me, &row)?;
            }
            sqlx::query("delete from private_network_member where server_id = $1").bind(id).execute(&mut *tx).await?;
            add(&mut tx, &[id.to_owned()], &ids, GONE).await?;
        }
        // null: nothing can connect to it. What was chosen stays until something else is.
        let endpoint = match (i.nat == Some(true), i.endpoint) {
            (true, _) => Value::Null,
            (_, Some(e)) => e.trim().into(),
            _ => before.as_ref().map_or_else(|| "".into(), |m| m["endpoint"].clone()),
        };
        if let Some(why) = endpoint.as_str().and_then(problem) {
            return Err(told(why));
        }
        let port = i.port.or_else(|| mesh["port"].as_i64()).unwrap_or(PORT);
        if index.is_none() {
            let used: Vec<i32> = sqlx::query_scalar("select mesh_index from server where mesh_index is not null").fetch_all(&mut *tx).await?;
            index = Some((1..=MOST).find(|n| !used.contains(n)).ok_or_else(|| told(format!("The private network holds up to {MOST} servers.")))?);
        }
        if mesh["publicKey"].as_str().is_none_or(str::is_empty) {
            let (private, public) = key_pair();
            put(&mut mesh, &[("publicKey", public.into()), ("privateKey", call.app.cipher.encrypt(&private).into())]);
        }
        let is_new = !was_in || mesh["endpoint"] != endpoint || mesh["port"] != port;
        put(&mut mesh, &[("enabled", true.into()), ("endpoint", endpoint), ("port", port.into())]);
        if is_new {
            put(&mut mesh, &[("state", "starting".into()), ("message", Value::Null), ("configHash", Value::Null)]);
        }
        for (k, v) in [("state", json!("starting")), ("message", Value::Null), ("configHash", Value::Null)] {
            if mesh.get(k).is_none() {
                mesh[k] = v;
            }
        }
    } else if was_in {
        put(&mut mesh, &[("enabled", false.into()), ("state", "starting".into()), ("message", Value::Null)]);
    }
    if i.enabled || was_in {
        sqlx::query("update server set mesh = $2, mesh_index = $3, updated_at = now() where id = $1").bind(id).bind(mesh).bind(index).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    sync_mesh(&call.app).await?;
    let (verb, word) = match (i.enabled, was_in) {
        (false, _) => ("Removed", "from"),
        (true, true) => ("Updated", "in"),
        (true, false) => ("Added", "to"),
    };
    log(call, me, "server.update", format!("{verb} {} {word} the private network", row.name)).await;
    Ok(())
}

/// Joins or leaves, or changes the address that others use.
pub async fn save(call: &Call) -> Done {
    let (me, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    change(call, &me, &row.id, call.arg(1)?).await?;
    Ok(Value::Null)
}

/// Joins straight into one network, with the address that is known. Without one it connects to the others.
pub async fn join(call: &Call) -> Done {
    let (network_id, id) = (call.text(0)?, call.text(1)?);
    let (me, row) = servers::managed(&call.app, &call.headers, &id).await?;
    let usable = |a: Option<&String>| a.filter(|a| problem(a).is_none()).cloned();
    let has_own = !row.is_local && row.tunnel.is_none() && row.tailscale.as_ref().is_none_or(|t| t["only"] != true);
    let endpoint = usable(row.public_ip.as_ref()).or_else(|| usable(has_own.then_some(&row.host)));
    if row.mesh.as_ref().is_some_and(|m| m["enabled"] == true) && row.mesh_index.is_some() {
        place(call, &network_id, &id, true).await?;
    } else {
        change(call, &me, &id, Input { enabled: true, nat: Some(endpoint.is_none()), endpoint: endpoint.clone(), networks: Some(vec![network_id]), ..Input::default() }).await?;
    }
    Ok(json!({ "endpoint": endpoint }))
}

/// Has everything written again, after a firewall was mended for example.
pub async fn write_again(call: &Call) -> Done {
    let (_, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    if row.mesh.is_none_or(|m| m.is_null()) {
        return Err(told("This server is not in the private network."));
    }
    sqlx::query("update server set mesh = mesh || '{\"configHash\": null}' where id = $1").bind(&row.id).execute(call.db()).await?;
    sync_mesh(&call.app).await?;
    Ok(Value::Null)
}

/// Where others may reach a server, to choose from.
pub async fn addresses(call: &Call) -> Done {
    static OTHERS: LazyLock<Regex> = LazyLock::new(|| Regex::new("^(docker|br-|veth|serve-mesh|virbr|cni|flannel|kube|tailscale)").expect("the pattern is valid"));
    let (_, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    let mut all: Vec<(String, String)> = Vec::new();
    let mut add = |address: &str, label: &str| {
        if problem(address).is_none() && !all.iter().any(|(a, _)| a == address) {
            all.push((address.to_owned(), label.to_owned()));
        }
    };
    add(row.public_ip.as_deref().unwrap_or_default(), "seen from the internet");
    if !row.is_local {
        if row.tunnel.is_none() && row.tailscale.as_ref().is_none_or(|t| t["only"] != true) {
            add(&row.host, "SSH address");
        }
        // Its own, without Docker's, this network's and Tailscale's: Serve uses the last by itself.
        let options = Options { limit: Some(Duration::from_secs(10)), ..Options::default() };
        let said = match call.app.machine(&row.id).await {
            Ok(m) => m.run_with("ip -4 -o addr show scope global", options).await.map(|o| o.stdout).unwrap_or_default(),
            Err(_) => String::new(),
        };
        for line in said.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if let [_, name, _, range, ..] = parts[..]
                && !OTHERS.is_match(name)
            {
                add(range.split('/').next().unwrap_or_default(), name);
            }
        }
    }
    Ok(all.into_iter().map(|(address, label)| json!({ "address": address, "label": label })).collect())
}

/* Networks */

pub async fn create(call: &Call) -> Done {
    let me = creator(call).await?;
    let name = network_name(&call.text(0)?)?;
    let mut ids = call.arg::<Option<Vec<String>>>(1)?.unwrap_or_default();
    let mut seen = HashSet::new();
    ids.retain(|i| seen.insert(i.clone()));
    let n = Network { id: new_id(), name, organization_id: owner(&me).map(str::to_owned) };
    let mut tx = call.db().begin().await?;
    save_name(&mut tx, &n.id, &n.name, n.organization_id.as_deref(), true).await?;
    for id in &ids {
        let s = Row::find(call.db(), id).await?.ok_or_else(|| told("A server no longer exists. Reload the page."))?;
        if !n.may_place(&me, &s) {
            return Err(told(format!("You cannot add {} to a network.", s.name)));
        }
        n.need_fit(&me, &s)?;
    }
    add(&mut tx, &ids, std::slice::from_ref(&n.id), "A server no longer exists. Reload the page.").await?;
    tx.commit().await?;
    if !ids.is_empty() {
        sync_mesh(&call.app).await?;
    }
    log(call, &me, "server.update", format!("Created the private network {}", n.name)).await;
    Ok(json!({ "id": n.id }))
}

pub async fn rename(call: &Call) -> Done {
    let (me, n) = network(call, &call.text(0)?).await?;
    let name = network_name(&call.text(1)?)?;
    save_name(&mut *call.db().acquire().await?, &n.id, &name, n.organization_id.as_deref(), false).await?;
    log(call, &me, "server.update", format!("Renamed the private network {} to {name}", n.name)).await;
    Ok(Value::Null)
}

/// Its servers stop reaching each other, unless they share another one.
pub async fn delete(call: &Call) -> Done {
    let (me, n) = network(call, &call.text(0)?).await?;
    let mut tx = call.db().begin().await?;
    lock(&mut tx).await?;
    sqlx::query("delete from private_network where id = $1").bind(&n.id).execute(&mut *tx).await?;
    tx.commit().await?;
    sync_mesh(&call.app).await?;
    log(call, &me, "server.update", format!("Deleted the private network {}", n.name)).await;
    Ok(Value::Null)
}

async fn place(call: &Call, network_id: &str, server_id: &str, is_in: bool) -> Result<()> {
    let (me, n) = network(call, network_id).await?;
    let s = Row::find(call.db(), server_id).await?.ok_or_else(|| told("Server not found."))?;
    // The network's admins may always take one out.
    if is_in && !n.may_place(&me, &s) {
        return Err(told(format!("You cannot change where {} is.", s.name)));
    }
    if is_in {
        n.need_fit(&me, &s)?;
        add(&mut *call.db().acquire().await?, std::slice::from_ref(&s.id), std::slice::from_ref(&n.id), "That network or server no longer exists. Reload the page.").await?;
    } else {
        sqlx::query("delete from private_network_member where network_id = $1 and server_id = $2").bind(&n.id).bind(&s.id).execute(call.db()).await?;
    }
    sync_mesh(&call.app).await?;
    let (verb, word) = if is_in { ("Added", "to") } else { ("Removed", "from") };
    log(call, &me, "server.update", format!("{verb} {} {word} the private network {}", s.name, n.name)).await;
    Ok(())
}

pub async fn set_member(call: &Call) -> Done {
    place(call, &call.text(0)?, &call.text(1)?, call.arg(2)?).await?;
    Ok(Value::Null)
}

/// What stops working with a change.
pub async fn impact(call: &Call) -> Done {
    let c: Change = call.arg(0)?;
    let me = match &c {
        Change::Remove { network_id, .. } | Change::Delete { network_id } => network(call, network_id).await?.0,
        Change::Leave { server_id } | Change::Nat { server_id } => servers::managed(&call.app, &call.headers, server_id).await?.0,
    };
    Ok(impact::impact(&call.app, &me, &c).await?)
}

/* Where they are on the page */

pub async fn save_canvas(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Place {
        x: f64,
        y: f64,
    }
    let me = call.member().await?;
    if !me.is_instance_admin && !me.is_admin {
        return Err(told("Only admins can arrange private networks."));
    }
    let all: HashMap<String, Place> = call.arg(0)?;
    if all.iter().any(|(id, p)| id.len() > 32 || [p.x, p.y].iter().any(|n| !n.is_finite() || n.abs() > 1e5)) {
        return Err(told("Invalid input: that place is not on the page."));
    }
    // An organization's admins move only what is theirs.
    let mine: Option<HashSet<String>> = if me.is_instance_admin {
        None
    } else {
        let sql = "select id from server where owner_organization_id = $1 union all select id from private_network where organization_id = $1";
        Some(sqlx::query_scalar::<_, String>(sql).bind(&me.org.id).fetch_all(call.db()).await?.into_iter().collect())
    };
    let round = |n: f64| (n + 0.5).floor() as i64;
    let moved: Map<String, Value> =
        all.into_iter().filter(|(id, _)| mine.as_ref().is_none_or(|m| m.contains(id))).map(|(id, p)| (id, json!({ "x": round(p.x), "y": round(p.y) }))).collect();
    if !moved.is_empty() {
        // In one statement: two admins who move other cards do not undo each other.
        sqlx::query("insert into setting (key, value) values ('networkCanvas', $1) on conflict (key) do update set value = setting.value || excluded.value, updated_at = now()")
            .bind(Value::Object(moved))
            .execute(call.db())
            .await?;
    }
    Ok(Value::Null)
}

pub async fn reset_canvas(call: &Call) -> Done {
    if !call.member().await?.is_instance_admin {
        return Err(told("Only admins of the Root organization can reset the layout."));
    }
    sqlx::query("delete from setting where key = 'networkCanvas'").execute(call.db()).await?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_of_others() {
        for good in ["203.0.113.1", "2001:db8::1", "a.example.test", "box"] {
            assert_eq!(problem(good), None, "{good}");
        }
        for bad in ["", "a b", "a:80", "localhost", "127.0.0.1", "0.0.0.0", "::1", "::", "-a"] {
            assert!(problem(bad).is_some(), "{bad}");
        }
        let (private, public) = key_pair();
        assert!(private.len() == 44 && public.len() == 44 && private != public);
    }
}
