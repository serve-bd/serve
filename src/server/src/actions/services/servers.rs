//! Apps on several servers: where they build and run, which server visitors enter through, and Cloudflare sending
//! each visitor to the nearest.

use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::FromRow;

use super::super::{Call, Done, Result, given, sized, told};
use crate::{
    App,
    access::{
        limits::{require_change, require_servers},
        permissions::Permission,
        session::Member,
    },
    cloudflare::{
        self,
        tunnels::{self, SETTLE, Shared, Tunnel},
    },
    dashboard::{
        Service,
        distribution::{Apart, balances, entry_domains, entry_servers, normal, normalized},
        service_servers,
    },
    deploy::{
        fingerprint,
        queue::{self as deploys, New},
    },
    docker,
    docker::registries::{self, Registry},
    domains,
    domains::{
        certificates::{self, Certificate},
        dns::{Client, MARK, Moved, Record, Zone},
    },
    mesh::{
        Mesh,
        sync::{self as mesh, Scope},
    },
    proxy::{self, covers},
    servers::for_deploys,
    services::lifecycle::Gone,
    worker::queue::{Job, enqueue},
};

/* Where visitors can enter */

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnTunnel {
    id: String,
    account_id: String,
}

/// A server of the app, as `entry_servers` tells of it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    name: String,
    main: bool,
    reachable: bool,
    proxy_kind: String,
    proxy_stopped: bool,
    public_ip: Option<String>,
    tunnels: Vec<OwnTunnel>,
    #[serde(default)]
    shared_tunnel: bool,
    deployed: bool,
}

/// A domain of the app, as `entry_domains` tells of it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Name {
    id: String,
    hostname: String,
    generated: bool,
    tunnel_id: Option<String>,
    #[serde(default)]
    wants_tunnel: bool,
    tunnel_account_id: Option<String>,
    #[serde(default)]
    shared_tunnel: bool,
    cloudflare_account_id: Option<String>,
    cloudflare_zone_id: Option<String>,
    managed_record: bool,
}

impl Entry {
    async fn all(app: &App, s: &Service, organization_id: &str) -> Result<Vec<Self>> {
        Ok(entry_servers(&app.db, s, organization_id).await?.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
    }

    fn ip(&self) -> Option<&String> {
        self.public_ip.as_ref().filter(|ip| !ip.is_empty())
    }

    /// Why visitors cannot enter through it.
    fn problem(&self) -> Option<String> {
        let name = &self.name;
        Some(if !self.reachable {
            format!("{name} is not reachable. Check it in Servers.")
        } else if self.proxy_kind == "none" {
            format!("No proxy runs on {name}, so it cannot take visitors. Turn on a proxy in the server's Proxy settings.")
        } else if self.proxy_stopped {
            format!("The proxy on {name} is stopped, so it cannot take visitors. Start it in the server's Proxy settings.")
        } else if self.ip().is_none() && self.tunnels.is_empty() && !self.shared_tunnel {
            format!("{name} has no public IP and no Cloudflare Tunnel, so visitors cannot reach it. Set its public IP, or add a tunnel to it.")
        } else if !self.deployed {
            format!("{name} does not run the current version of this app yet. Deploy it first.")
        } else {
            return None;
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Way {
    /// Nothing changes.
    Keep,
    /// An A record in a connected zone: Serve's, or a person's own that led to the old main server.
    Record { ip: String },
    /// The person's own DNS.
    Manual { ip: String },
    Tunnel {
        #[serde(rename = "tunnelId")]
        id: String,
    },
    /// It went through a tunnel; an A record now.
    Untunnel { ip: String },
    /// A name that Serve made of the old server's address.
    Rename,
}

#[derive(Debug, Default, Serialize)]
struct Plan {
    moves: Vec<Step>,
    /// Domains that would stop working. Then nothing is changed.
    blockers: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    domain_id: String,
    hostname: String,
    #[serde(flatten)]
    way: Way,
}

/// How each domain reaches the new main server.
fn plan(target: &Entry, domains: &[Name]) -> Plan {
    let mut out = Plan::default();
    let of = |account: Option<&String>| account.and_then(|a| target.tunnels.iter().find(|t| t.account_id == *a)).map(|t| t.id.clone());
    for d in domains {
        let (host, name, ip) = (&d.hostname, &target.name, target.ip().cloned());
        let is_wildcard = host.starts_with("*.");
        let way = if d.generated {
            Ok(Way::Rename)
        } else if d.shared_tunnel {
            Ok(Way::Keep)
        } else if d.tunnel_id.is_some() {
            match (of(d.tunnel_account_id.as_ref()), ip) {
                (Some(id), _) => Ok(Way::Tunnel { id }),
                (None, Some(ip)) if d.cloudflare_zone_id.is_some() => Ok(Way::Untunnel { ip }),
                (None, ip) => {
                    let also = if ip.is_some() { "" } else { " and no public IP" };
                    Err(format!("{host} goes through a Cloudflare Tunnel, and {name} has no tunnel of that Cloudflare account{also}."))
                }
            }
        } else if d.wants_tunnel {
            Ok(of(d.cloudflare_account_id.as_ref()).filter(|_| d.cloudflare_zone_id.is_some()).map_or(Way::Keep, |id| Way::Tunnel { id }))
        } else if let Some(ip) = ip {
            let is_ours = d.cloudflare_zone_id.is_some() && (d.managed_record || d.cloudflare_account_id.is_some());
            Ok(if is_ours { Way::Record { ip } } else { Way::Manual { ip } })
        } else {
            match of(d.cloudflare_account_id.as_ref()).filter(|_| d.cloudflare_zone_id.is_some() && !is_wildcard) {
                Some(id) => Ok(Way::Tunnel { id }),
                None if is_wildcard => Err(format!("{host} is a wildcard, which cannot go through a tunnel, and {name} has no public IP.")),
                None => Err(format!("{host} needs a public IP or a Cloudflare Tunnel of its zone's account on {name}.")),
            }
        };
        match way {
            Ok(way) => out.moves.push(Step { domain_id: d.id.clone(), hostname: host.clone(), way }),
            Err(why) => out.blockers.push(why),
        }
    }
    out
}

/// The extra servers in their new order. The old main one takes the place of the new one: replica numbers follow
/// this order, so the same numbers stay in use and no two replicas share one.
fn swapped(old: &str, new: &str, extras: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in extras {
        let id = if id == new { old } else { id };
        if id != new && !out.iter().any(|o| o == id) {
            out.push(id.to_owned());
        }
    }
    out
}

/* Domains */

#[derive(Debug, Clone, FromRow)]
struct Domain {
    id: String,
    hostname: String,
    generated: bool,
    https: bool,
    force_https: bool,
    certificate_id: Option<String>,
    tunnel_id: Option<String>,
    wants_tunnel: bool,
    cloudflare_account_id: Option<String>,
    cloudflare_zone_id: Option<String>,
    cloudflare_record_id: Option<String>,
}

impl Domain {
    async fn of(app: &App, service_id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(
            "select id, hostname, generated, https, force_https, certificate_id, tunnel_id, wants_tunnel, cloudflare_account_id, cloudflare_zone_id, cloudflare_record_id
             from domain where service_id = $1 order by created_at, id",
        )
        .bind(service_id)
        .fetch_all(&app.db)
        .await
    }

    /// Its own account and zone.
    async fn zone(&self, app: &App) -> anyhow::Result<(Client, Zone)> {
        let account = self.cloudflare_account_id.as_deref().unwrap_or_default();
        Self::zone_of(app, account, self.cloudflare_zone_id.as_deref().unwrap_or_default()).await
    }

    async fn zone_of(app: &App, account: &str, zone: &str) -> anyhow::Result<(Client, Zone)> {
        let client = Client::of_account(app, account).await?;
        let zone = client.zone(zone).await?.ok_or_else(|| anyhow::anyhow!("The DNS zone was not found."))?;
        Ok((client, zone))
    }

    /// Notes that it goes through a tunnel. Cloudflare ends HTTPS there.
    async fn save_tunnel(&self, app: &App, t: &Tunnel, record: &Record) -> sqlx::Result<()> {
        sqlx::query(
            "update domain set tunnel_id = $2, wants_tunnel = true, tunnel_error = null, https = false, force_https = false, cloudflare_account_id = $3, cloudflare_record_id = $4 where id = $1",
        )
        .bind(&self.id)
        .bind(&t.id)
        .bind(&t.cloudflare_account_id)
        .bind(&record.id)
        .execute(&app.db)
        .await
        .map(drop)
    }

    /// Through a tunnel of a server. The route comes first: there is no moment where the name leads to a tunnel
    /// without it.
    async fn to_tunnel(&self, app: &App, id: &str) -> anyhow::Result<()> {
        let Some(t) = Tunnel::find(app, id).await? else { anyhow::bail!("the main server's tunnel is gone") };
        let route = "update domain set tunnel_id = $2, cloudflare_account_id = $3 where id = $1";
        sqlx::query(route).bind(&self.id).bind(&t.id).bind(&t.cloudflare_account_id).execute(&app.db).await?;
        let moved = async {
            tunnels::sync_routes(app, &t.id).await?;
            let (client, zone) = Self::zone_of(app, &t.cloudflare_account_id, self.cloudflare_zone_id.as_deref().unwrap_or_default()).await?;
            client.point_at_tunnel(&zone, &self.hostname, &t.cf_tunnel_id, MARK).await
        };
        match moved.await {
            Ok(record) => Ok(self.save_tunnel(app, &t, &record).await?),
            Err(e) => {
                sqlx::query(route).bind(&self.id).bind(&self.tunnel_id).bind(&self.cloudflare_account_id).execute(&app.db).await?;
                Err(e)
            }
        }
    }

    /// An A record in the place of its tunnel.
    async fn to_address(&self, app: &App, ip: &str, proxied: bool, https: (bool, bool), organization_id: &str) -> anyhow::Result<()> {
        let (client, zone) = self.zone(app).await?;
        let record = client.point(&zone, &self.hostname, ip, proxied, MARK).await?;
        sqlx::query("update domain set tunnel_id = null, wants_tunnel = false, tunnel_error = null, https = $2, force_https = $3, cloudflare_record_id = $4 where id = $1")
            .bind(&self.id)
            .bind(https.0)
            .bind(https.1)
            .bind(record.map(|r| r.id))
            .execute(&app.db)
            .await?;
        if https.0
            && let Err(e) = certificates::ensure_for(app, &self.id, organization_id, true).await
        {
            tracing::warn!("The certificate of {}: {e:#}", self.hostname);
        }
        Ok(())
    }
}

fn warn(what: &str, done: anyhow::Result<()>) {
    if let Err(e) = done {
        tracing::warn!("{what}: {e:#}");
    }
}

async fn settle_later(app: &App, sync: Vec<String>, remove: Vec<String>) -> sqlx::Result<()> {
    let payload = json!({ "sync": sync, "remove": remove });
    enqueue(&app.db, Job { kind: "cloudflare-tunnel.settle", payload, at: Some(Utc::now() + SETTLE), ..Job::default() }).await.map(drop)
}

async fn shared_tunnel(app: &App, service_id: &str) -> sqlx::Result<Option<Tunnel>> {
    let id: Option<String> = sqlx::query_scalar("select id from cloudflare_tunnel where service_id = $1").bind(service_id).fetch_optional(&app.db).await?;
    match id {
        Some(id) => Tunnel::find(app, &id).await,
        None => Ok(None),
    }
}

/// One without domains only waits until Cloudflare no longer sends names to it: off already.
async fn is_used(app: &App, t: &Tunnel) -> sqlx::Result<bool> {
    sqlx::query_scalar("select exists (select 1 from domain where tunnel_id = $1)").bind(&t.id).fetch_one(&app.db).await
}

/// An app that may run on several servers.
async fn app_of(call: &Call, me: &Member, what: &str) -> Result<Service> {
    let s = Service::find(call.db(), me, &call.text(0)?).await?;
    if s.r#type != "app" {
        return Err(told(what));
    }
    Ok(s)
}

/// The mesh and the shared tunnel follow in the background: a server that is away must not hold up a person.
fn follow(app: &crate::Shared, tunnel: Option<Tunnel>) {
    let app = app.clone();
    tokio::spawn(async move {
        warn("The private network", mesh::sync(&app, Scope::default()).await);
        if let Some(t) = tunnel {
            warn("The shared tunnel", tunnels::connect_all(&app, &t).await);
        }
    });
}

/* Where it builds and runs */

/// Saves where an app builds and runs. A server that is taken off loses the app's containers and site; the volumes
/// stay.
pub async fn save(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        build_server_id: Option<String>,
        registry_id: Option<String>,
        repository: Option<String>,
        tag: Option<String>,
        #[serde(default)]
        tag_latest: bool,
        #[serde(default)]
        extra_server_ids: Vec<String>,
        /// Left out: stays as it is.
        #[serde(default, deserialize_with = "given")]
        load_balance: Option<Option<bool>>,
    }
    #[derive(Default, Deserialize)]
    struct Options {
        #[serde(default)]
        deploy: bool,
    }
    let app = &call.app;
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = app_of(call, &me, "Only apps can run on several servers.").await?;
    if s.parent_service_id.is_some() {
        return Err(told("Preview deployments run on their parent's server only."));
    }
    let i: Input = call.arg(1)?;
    let options: Option<Options> = call.arg(2)?;
    let was = normalized(&s);
    let field = |v: Option<String>, name: &str, most: usize| v.map(|v| sized(&v, name, 0, most, "")).transpose();
    let mut next = normal(
        &s.server_id,
        &json!({
            "buildServerId": i.build_server_id,
            "registryId": i.registry_id,
            "repository": field(i.repository, "repository", 255)?,
            "tag": field(i.tag, "tag", 128)?,
            "tagLatest": i.tag_latest,
            "extraServerIds": i.extra_server_ids,
            "loadBalance": i.load_balance.unwrap_or_else(|| was["loadBalance"].as_bool()),
        }),
    );
    let extras = service_servers(&s.server_id, Some(&next)).split_off(1);
    let before = service_servers(&s.server_id, s.distribution.as_ref()).split_off(1);
    let builds_on = next["buildServerId"].as_str().map(str::to_owned);
    let picked: Vec<String> = builds_on.into_iter().chain(extras.iter().cloned()).collect();
    for id in &picked {
        for_deploys(app, Some(id), &me.org.id).await?.map_err(told)?;
    }
    // Where it builds or runs already stays allowed: the same list still saves after a limit went down.
    let new: Vec<String> = picked.into_iter().filter(|id| *id != s.server_id && !before.contains(id) && was["buildServerId"] != id.as_str()).collect();
    require_servers(app, &me.org.id, &new).await?;
    // Each server runs every replica again.
    if extras.len() > before.len() {
        require_change(app, &me.org.id, "app", (&s.runtime, s.distribution.as_ref()), (&s.runtime, Some(&next))).await?;
    }
    let builds = matches!(s.source()["type"].as_str(), Some("git" | "dockerfile" | "upload"));
    if let Some(id) = next["registryId"].as_str() {
        if Registry::find(call.db(), &me.org.id, id).await?.is_none() {
            return Err(told("Registry not found."));
        }
        match next["repository"].as_str() {
            Some(name) => next["repository"] = json!(registries::repository(name).ok_or_else(|| told("Enter a repository name like my-app or team/my-app."))?),
            None if builds => return Err(told("Enter the repository to push to, like team/app.")),
            None => {}
        }
    } else {
        next["repository"] = Value::Null;
    }
    let is_balanced = next["loadBalance"] == true && !extras.is_empty();
    let shared = shared_tunnel(app, &s.id).await?;
    if is_balanced {
        if let Some(t) = &shared
            && is_used(app, t).await?
        {
            return Err(told("Closest server is on: Cloudflare already sends each visitor to the nearest server. Turn it off to load balance instead."));
        }
        // One that left the network later goes on running, with a warning.
        let fresh: Vec<String> = extras.iter().filter(|id| !before.contains(id) || was["loadBalance"] != true).cloned().collect();
        if let Some(apart) = Apart::find(call.db(), &s.server_id, &fresh).await? {
            return Err(told(apart.refusal()));
        }
    }
    let removed: Vec<String> = before.iter().filter(|id| !extras.contains(id)).cloned().collect();
    // What is known of copies on servers it leaves is forgotten: one that comes back starts fresh.
    let balance: Option<Value> = sqlx::query_scalar("select balance from service where id = $1").bind(&s.id).fetch_one(call.db()).await?;
    let balance = balance.filter(|b| !b.is_null() && next["loadBalance"] == true).map(|b| json!({ "copies": copies(&b, |id| extras.iter().any(|e| e == id)) }));
    sqlx::query("update service set distribution = $2, balance = $3, updated_at = now() where id = $1").bind(&s.id).bind(&next).bind(balance).execute(call.db()).await?;

    // Its own proxy stops sending visitors to copies before they go.
    warn("The site", proxy::sync_service(app, &s.id, Some(&s.server_id)).await);
    follow(app, shared);
    for id in &removed {
        // In a queue of its own: a server that is away must not hold up the app's next deploy.
        let gone = Gone {
            service_id: s.id.clone(),
            slug: s.slug.clone(),
            kind: "app".into(),
            environment_id: Some(s.environment_id.clone()),
            server_id: id.clone(),
            keep_files: true,
            extra_cleanup: true,
            ..Gone::default()
        };
        enqueue(call.db(), Job { kind: "service.delete", payload: json!(gone), key: Some(&format!("service:{}@{id}", s.id)), ..Job::default() }).await?;
    }
    let names = async |ids: Vec<&String>| {
        sqlx::query_scalar::<_, String>("select name from server where id = any($1) order by array_position($1, id)").bind(ids).fetch_all(call.db()).await
    };
    let added = names(extras.iter().filter(|id| !before.contains(id)).collect()).await?;
    let gone = names(removed.iter().collect()).await?;
    let mut said = vec![format!("Updated where {} builds and runs", s.name)];
    said.extend((!added.is_empty()).then(|| format!("added {}", added.join(", "))));
    said.extend((!gone.is_empty()).then(|| format!("removed {}", gone.join(", "))));
    if (next["loadBalance"] == true) != (was["loadBalance"] == true) {
        said.push(format!("load balancing {}", if next["loadBalance"] == true { "on" } else { "off" }));
    }
    call.log_on(&me, &s, "service.distribution", said.join("; ")).await;
    let deployment =
        if options.unwrap_or_default().deploy { Some(deploys::queue(app, &s.id, "redeploy", New { user_id: Some(me.user.id.clone()), ..New::default() }).await?) } else { None };
    Ok(json!({ "deploymentId": deployment, "added": added, "removed": gone }))
}

/// The health of copies on the servers that stay.
fn copies(balance: &Value, stays: impl Fn(&str) -> bool) -> Value {
    let all = balance["copies"].as_object().into_iter().flatten();
    Value::Object(all.filter(|(key, _)| stays(key.split(':').next().unwrap_or_default())).map(|(k, v)| (k.clone(), v.clone())).collect())
}

/* The main server */

/// That nothing changes the app's containers meanwhile.
async fn need_quiet(call: &Call, s: &Service) -> Result<()> {
    let deploys: bool = sqlx::query_scalar("select exists (select 1 from deployment where service_id = $1 and status in ('queued', 'building', 'deploying'))")
        .bind(&s.id)
        .fetch_one(call.db())
        .await?;
    if deploys {
        return Err(told("Wait for the running deployment to finish first."));
    }
    let works: bool = sqlx::query_scalar("select exists (select 1 from job where concurrency_key = 'service:' || $1 and status in ('pending', 'running'))")
        .bind(&s.id)
        .fetch_one(call.db())
        .await?;
    if works {
        return Err(told("Wait for the app's running task (a start, stop or restart) to finish first."));
    }
    if s.status == "stopped" {
        return Err(told("Start the app first. A stopped app has nothing for the new main server to serve."));
    }
    if s.current_deployment_id.is_none() { Err(told("Deploy the app first.")) } else { Ok(()) }
}

/// Asks the server itself: its proxy can have crashed, and the containers can have stopped.
async fn need_running(app: &App, s: &Service, next: &Entry) -> Result<()> {
    let m = app.machine(&next.id).await.map_err(|e| told(format!("{e:#}")))?;
    let proxy = m.docker.inspect_container(&m.proxy_container(), None).await.ok().and_then(|c| c.state?.running);
    if proxy != Some(true) {
        return Err(told(format!("The proxy on {} is not running, so it cannot take visitors. Start it in the server's Proxy settings.", next.name)));
    }
    let own = docker::of_service(&m.docker, &s.id, false).await.unwrap_or_default();
    let is_current = own
        .iter()
        .filter_map(|c| c.labels.as_ref())
        .any(|l| l.get(docker::label::DEPLOYMENT) == s.current_deployment_id.as_ref() && l.get(docker::label::KIND).is_none_or(|k| k != "predeploy"));
    if is_current { Ok(()) } else { Err(told(format!("The current version of this app is not running on {}. Redeploy, then try again.", next.name))) }
}

/// Services that use this one's private name through the old main server have to reach the new one too.
async fn need_neighbours(call: &Call, s: &Service, next: &Entry) -> Result<()> {
    let mesh = Mesh::load(call.db()).await?;
    let all: Vec<(String, String, String, Option<Value>)> =
        sqlx::query_as("select name, type, server_id, distribution from service where environment_id = $1 and id <> $2 order by created_at, id")
            .bind(&s.environment_id)
            .bind(&s.id)
            .fetch_all(call.db())
            .await?;
    let on = s.servers();
    let lost: Vec<String> = all
        .into_iter()
        .filter(|(_, kind, own, distribution)| {
            let from = service_servers(own, distribution.as_ref().filter(|_| kind == "app"));
            mesh.reaches(&from, &s.server_id, &on) && !mesh.reaches(&from, &next.id, &on)
        })
        .map(|(name, ..)| name)
        .collect();
    if lost.is_empty() {
        return Ok(());
    }
    let (reach, have) = if lost.len() == 1 { ("reaches", "has") } else { ("reach", "have") };
    Err(told(format!("{} {reach} this app by its private name and {have} no private network with {}. Connect the servers first.", lost.join(", "), next.name)))
}

/// Gives the new main server the certificates that the old one serves, so HTTPS works at once. The answer: domains
/// that chose one, with the one they get.
async fn bring_certificates(app: &App, s: &Service, organization_id: &str, next: &Entry, warnings: &mut Vec<String>) -> Result<Vec<(String, String)>> {
    let mut all: Vec<Certificate> = Vec::new();
    let ids: Vec<String> = sqlx::query_scalar("select id from certificate where organization_id = $1 and server_id = any($2) order by created_at, id")
        .bind(organization_id)
        .bind(vec![&s.server_id, &next.id])
        .fetch_all(&app.db)
        .await?;
    for id in ids {
        all.extend(Certificate::find(app, &id).await?);
    }
    let mut chosen = Vec::new();
    for d in Domain::of(app, &s.id).await?.into_iter().filter(|d| d.https) {
        let fits = |c: &Certificate| c.status == "active" && covers(&c.domains, &d.hostname);
        if let Some(have) = all.iter().find(|c| c.server_id == next.id && fits(c)) {
            if d.certificate_id.as_ref().is_some_and(|id| *id != have.id) {
                chosen.push((d.id, have.id.clone()));
            }
            continue;
        }
        let from = all.iter().find(|c| {
            c.server_id == s.server_id
                && c.status == "active"
                && c.cert_path.as_ref().is_some_and(|p| !p.is_empty())
                && (d.certificate_id.as_ref() == Some(&c.id) || covers(&c.domains, &d.hostname))
        });
        let Some(from) = from else { continue };
        match certificates::copy_to(app, from, &next.id).await {
            Ok(id) => {
                all.extend(Certificate::find(app, &id).await?);
                if d.certificate_id.is_some() {
                    chosen.push((d.id, id));
                }
            }
            Err(e) => warnings.push(format!("The certificate of {} was not copied ({e:#}). Serve requests a new one.", d.hostname)),
        }
    }
    Ok(chosen)
}

/// Makes one of an app's extra servers its main one. Nothing is deployed: it runs there already. Serve moves the DNS
/// records and routes it made; the answer names what the person has to move.
pub async fn set_main(call: &Call) -> Done {
    let app = &call.app;
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = app_of(call, &me, "Only apps run on several servers.").await?;
    if s.parent_service_id.is_some() {
        return Err(told("Preview deployments follow their parent service."));
    }
    let server_id = call.text(1)?;
    if s.server_id == server_id {
        return Ok(json!({ "manual": [], "warnings": [] }));
    }
    let on = s.servers();
    if !on.contains(&server_id) {
        return Err(told("Tick that server in Servers & registry and deploy first."));
    }
    for_deploys(app, Some(&server_id), &me.org.id).await?.map_err(told)?;
    require_servers(app, &me.org.id, std::slice::from_ref(&server_id)).await?;
    need_quiet(call, &s).await?;
    let servers = Entry::all(app, &s, &me.org.id).await?;
    let (Some(next), Some(old)) = (servers.iter().find(|x| x.id == server_id), servers.iter().find(|x| x.main)) else { return Err(told("Server not found.")) };
    if let Some(why) = next.problem() {
        return Err(told(why));
    }
    // One whose Cloudflare account was connected again finds it first, so that its record moves too.
    for d in Domain::of(app, &s.id).await?.iter().filter(|d| d.cloudflare_zone_id.is_some() && d.tunnel_id.is_none() && !d.generated) {
        warn("A domain's account", cloudflare::of_domain(app, &d.id, &me.org.id).await.map(drop));
    }
    let names: Vec<Name> = entry_domains(call.db(), &s.id).await?.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
    let plan = plan(next, &names);
    if !plan.blockers.is_empty() {
        return Err(told(plan.blockers.join(" ")));
    }
    need_running(app, &s, next).await?;
    need_neighbours(call, &s, next).await?;

    let mut warnings = Vec::new();
    // Servers that the new one cannot reach get no visitors. That is allowed: this is how to leave a server that
    // fails, and they may have had none before.
    if balances(&s) {
        let others: Vec<String> = on.iter().filter(|id| **id != server_id).cloned().collect();
        warnings.extend(Apart::find(call.db(), &server_id, &others).await?.map(|a| a.warning()));
    }
    let chosen = if next.proxy_kind == "nginx" {
        bring_certificates(app, &s, &me.org.id, next, &mut warnings).await?
    } else {
        if names.iter().any(|d| d.tunnel_id.is_none()) {
            let proxy = if next.proxy_kind == "caddy" { "Caddy" } else { "Traefik" };
            warnings.push(format!("{proxy} on {} gets its own certificates. HTTPS can take a minute after DNS points there.", next.name));
        }
        Vec::new()
    };
    let was_current = fingerprint::redeploy_needed(app, &s).await.ok().flatten() == Some(false);
    switch(app, &s, next, &chosen).await?;
    if was_current && let Some(after) = Service::load(call.db(), &s.id).await? {
        // The replicas that run have the old server's variables.
        let (now, running) = (fingerprint::of(app, &after, None).await?, fingerprint::of(app, &after, Some(&old.id)).await?);
        if now == running {
            sqlx::query("update deployment set config_hash = $2 where id = $1").bind(&s.current_deployment_id).bind(now).execute(call.db()).await?;
        } else {
            warnings.push(format!("Server variables of {} differ from {}. Redeploy to use them.", next.name, old.name));
        }
    }
    // The private network first: the new main server needs the way to the other copies.
    if let Err(e) = mesh::sync(app, Scope { servers: Some(on.iter().cloned().collect()), kick: on.clone() }).await {
        warnings.push(format!("Private network: {e:#}"));
    }
    let mut manual: Vec<(String, String)> = Vec::new();
    let mut touched = BTreeSet::new();
    let rows = Domain::of(app, &s.id).await?;
    for step in plan.moves {
        let Some(d) = rows.iter().find(|d| d.id == step.domain_id) else { continue };
        let done = lead(app, &s, &me.org.id, d, &step.way, old, next, &mut warnings, &mut touched).await;
        let ip = match &step.way {
            Way::Record { ip } | Way::Manual { ip } | Way::Untunnel { ip } => ip.clone(),
            _ => format!("the tunnel of {}", next.name),
        };
        match done {
            Ok(true) => {}
            Ok(false) => manual.push((d.hostname.clone(), ip)),
            Err(e) => {
                warnings.push(format!("{}: {e:#}", d.hostname));
                if step.way != Way::Rename {
                    manual.push((d.hostname.clone(), ip));
                }
            }
        }
    }
    for id in &touched {
        warn("The routes of a tunnel", tunnels::sync_routes(app, id).await);
    }
    warn("Waiting domains", tunnels::reattach_on(app, &server_id, None).await.map(drop));
    if next.proxy_kind == "nginx" {
        for d in Domain::of(app, &s.id).await?.iter().filter(|d| d.https) {
            warn("A certificate", certificates::ensure_for(app, &d.id, &me.org.id, true).await.map(drop));
        }
    }
    // Every server: the new main one with the others' copies, the old one with its own.
    if let Err(e) = proxy::sync_service(app, &s.id, None).await {
        warnings.push(format!("Proxy not updated: {e:#}"));
    }
    call.log_on(&me, &s, "service.main-server", format!("Visitors of {} now enter through {} (was {})", s.name, next.name, old.name)).await;
    let manual: Vec<Value> = manual.into_iter().map(|(hostname, ip)| json!({ "hostname": hostname, "ip": ip })).collect();
    Ok(json!({ "manual": manual, "warnings": warnings }))
}

/// The switch itself, at once: every reader sees the old roles or the new ones.
async fn switch(app: &App, s: &Service, next: &Entry, chosen: &[(String, String)]) -> sqlx::Result<()> {
    let was = normalized(s);
    let mut distribution = s.distribution.clone().filter(Value::is_object).unwrap_or_else(|| json!({}));
    distribution["extraServerIds"] = json!(swapped(&s.server_id, &next.id, &s.servers()[1..]));
    distribution["buildServerId"] = if was["buildServerId"] == next.id.as_str() { Value::Null } else { was["buildServerId"].clone() };
    let mut tx = app.db.begin().await?;
    let balance: Option<Value> = sqlx::query_scalar("select balance from service where id = $1 for update").bind(&s.id).fetch_one(&mut *tx).await?;
    let balance = balance.filter(Value::is_object).map(|mut b| {
        b["copies"] = copies(&b, |id| id != next.id);
        b.as_object_mut().map(|b| b.remove("main"));
        b
    });
    sqlx::query("update service set server_id = $2, distribution = $3, balance = $4, updated_at = now() where id = $1")
        .bind(&s.id)
        .bind(&next.id)
        .bind(distribution)
        .bind(balance)
        .execute(&mut *tx)
        .await?;
    for (domain, certificate) in chosen {
        sqlx::query("update domain set certificate_id = $2 where id = $1").bind(domain).bind(certificate).execute(&mut *tx).await?;
    }
    sqlx::query("update cloudflare_tunnel set server_id = $2 where service_id = $1").bind(&s.id).bind(&next.id).execute(&mut *tx).await?;
    tx.commit().await
}

/// Leads one domain to the new main server. False: the person has to.
#[allow(clippy::too_many_arguments)]
async fn lead(
    app: &App,
    s: &Service,
    organization_id: &str,
    d: &Domain,
    way: &Way,
    old: &Entry,
    next: &Entry,
    warnings: &mut Vec<String>,
    touched: &mut BTreeSet<String>,
) -> anyhow::Result<bool> {
    let save_record = async |id: Option<String>| sqlx::query("update domain set cloudflare_record_id = $2 where id = $1").bind(&d.id).bind(id).execute(&app.db).await;
    match way {
        Way::Keep => {}
        Way::Manual { .. } => return Ok(false),
        Way::Rename => {
            let Some((name, https)) = domains::automatic(app, &s.slug, &next.id).await?.filter(|(name, _)| *name != d.hostname) else { return Ok(true) };
            let done = sqlx::query("update domain set hostname = $2, https = $3, force_https = $3 where id = $1 and not exists (select 1 from domain where hostname = $2)")
                .bind(&d.id)
                .bind(&name)
                .bind(https)
                .execute(&app.db)
                .await?;
            if done.rows_affected() == 0 {
                warnings.push(format!("{} still leads to {}: {name} is taken.", d.hostname, old.name));
            }
        }
        Way::Record { ip } => {
            if d.cloudflare_account_id.is_none() {
                return Ok(true);
            }
            let (client, zone) = d.zone(app).await?;
            if let Some(record) = &d.cloudflare_record_id {
                let all = client.records(&zone, Some(&d.hostname), None).await?;
                let proxied = all.iter().find(|r| r.id == *record).is_some_and(|r| r.proxied);
                let record = client.point(&zone, &d.hostname, ip, proxied, MARK).await?;
                save_record(record.map(|r| r.id)).await?;
                return Ok(true);
            }
            // The person's own: only when it led to the old main server.
            let Some(from) = old.ip() else { return Ok(false) };
            match client.move_to(&zone, &d.hostname, from, ip, MARK).await? {
                Moved::Untouched => return Ok(false),
                Moved::Created(record) => save_record(Some(record.id)).await.map(drop)?,
                Moved::Changed(_) => {}
            }
        }
        Way::Tunnel { id } => {
            let (Some(zone), Some(t)) = (&d.cloudflare_zone_id, Tunnel::find(app, id).await?) else { return Ok(true) };
            let (client, zone) = Domain::zone_of(app, &t.cloudflare_account_id, zone).await?;
            let record = client.point_at_tunnel(&zone, &d.hostname, &t.cf_tunnel_id, MARK).await?;
            touched.extend(d.tunnel_id.clone());
            touched.insert(t.id.clone());
            d.save_tunnel(app, &t, &record).await?;
        }
        Way::Untunnel { ip } => {
            if d.cloudflare_account_id.is_some() {
                touched.extend(d.tunnel_id.clone());
                d.to_address(app, ip, true, (true, true), organization_id).await?;
            }
        }
    }
    Ok(true)
}

/* The closest server */

/// How a domain was reached before, to go back to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Before {
    /// "tunnel", "a" or "none".
    record: String,
    tunnel_id: Option<String>,
    proxied: bool,
    https: bool,
    force_https: bool,
    certificate_id: Option<String>,
    wants_tunnel: bool,
}

/// How it was before, kept on the shared tunnel.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Restore {
    load_balance: Option<bool>,
    domains: BTreeMap<String, Before>,
}

/// Why a domain cannot go through a shared tunnel, or its zone.
fn zone_for<'a>(d: &Domain, zones: &'a [Zone]) -> std::result::Result<&'a Zone, &'static str> {
    if d.generated {
        return Err("a generated address of the main server");
    }
    if d.hostname.starts_with("*.") {
        return Err("a wildcard, which cannot go through a tunnel");
    }
    let host = d.hostname.to_lowercase();
    // The longest one: a zone for a part of a name goes before the one of the whole name.
    let holds = |z: &&Zone| host.strip_suffix(z.name.as_str()).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
    zones.iter().filter(holds).max_by_key(|z| z.name.len()).ok_or("not in a zone of this Cloudflare account")
}

/// Tunnels and DNS records are work for admins, as for a domain's route.
async fn closest_of(call: &Call) -> Result<(Member, Service, Option<Tunnel>)> {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    if !me.is_admin {
        return Err(told("Only organization admins can change how visitors reach an app."));
    }
    let s = app_of(call, &me, "Only apps run on several servers.").await?;
    if s.parent_service_id.is_some() {
        return Err(told("Preview deployments follow their parent service."));
    }
    let shared = shared_tunnel(&call.app, &s.id).await?;
    Ok((me, s, shared))
}

/// One Cloudflare tunnel with a connector on every server of the app: Cloudflare sends each visitor to the nearest.
/// Domains outside the account go on leading to the main server.
pub async fn enable_closest(call: &Call) -> Done {
    let app = &call.app;
    let (me, s, shared) = closest_of(call).await?;
    if let Some(t) = shared {
        if is_used(app, &t).await? {
            return Err(told("Closest server is already on."));
        }
        tunnels::delete(app, &t.id).await?;
    }
    if s.servers().len() < 2 {
        return Err(told("Run the app on another server first: tick one in Servers and deploy."));
    }
    let account: Option<(String, String)> = sqlx::query_as("select id, name from cloudflare_account where id = $1 and organization_id = $2 and provider = 'cloudflare'")
        .bind(call.text(1)?)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    let Some((account, account_name)) = account else { return Err(told("Cloudflare account not found.")) };
    for mut x in Entry::all(app, &s, &me.org.id).await? {
        x.shared_tunnel = true;
        if let Some(why) = x.problem() {
            return Err(told(why));
        }
        let proxy = app.machine(&x.id).await.map_err(|e| told(format!("{e:#}")))?.proxy_container();
        if proxy != "serve-proxy" {
            return Err(told(format!("The proxy on {} is named {proxy}, not serve-proxy, so the shared tunnel cannot reach it.", x.name)));
        }
    }
    let client = Client::of_account(app, &account).await?;
    let zones = client.zones().await.map_err(|e| told(format!("Could not read the zones of {account_name}: {e:#}")))?;
    let domains = Domain::of(app, &s.id).await?;
    let (mut goes, mut stays) = (Vec::new(), Vec::new());
    for d in &domains {
        match zone_for(d, &zones) {
            Ok(zone) => goes.push((d, zone)),
            Err(why) => stays.push((&d.hostname, why)),
        }
    }
    if goes.is_empty() {
        let each: Vec<String> = stays.iter().map(|(name, why)| format!("{name} is {why}")).collect();
        return Err(told(if each.is_empty() {
            "Add a domain to the app first.".into()
        } else {
            format!("No domain of this app can go through {account_name}: {}.", each.join("; "))
        }));
    }
    let wanted = Shared { organization_id: &me.org.id, account_id: &account, service_id: &s.id, slug: &s.slug, server_id: &s.server_id };
    let names: Vec<String> = goes.iter().map(|(d, _)| d.hostname.clone()).collect();
    let t = tunnels::create_shared(app, &wanted, &names).await.map_err(|e| told(format!("{e:#}")))?;

    let (mut moved, mut warnings, mut left) = (Vec::new(), Vec::new(), BTreeSet::new());
    let mut before = Restore { load_balance: s.distribution.as_ref().and_then(|d| d["loadBalance"].as_bool()), ..Restore::default() };
    for (d, zone) in goes {
        let done = async {
            let a = if d.tunnel_id.is_some() { None } else { client.records(zone, Some(&d.hostname), Some("A")).await?.into_iter().next() };
            let record = if d.tunnel_id.is_some() {
                "tunnel"
            } else if a.is_some() {
                "a"
            } else {
                "none"
            };
            let was = Before {
                record: record.into(),
                tunnel_id: d.tunnel_id.clone(),
                proxied: a.is_none_or(|a| a.proxied),
                https: d.https,
                force_https: d.force_https,
                certificate_id: d.certificate_id.clone(),
                wants_tunnel: d.wants_tunnel,
            };
            // Before the name moves: also a request that was cut off knows the way back.
            before.domains.insert(d.id.clone(), was);
            sqlx::query("update cloudflare_tunnel set restore = $2 where id = $1").bind(&t.id).bind(json!(before)).execute(call.db()).await?;
            let record = client.point_at_tunnel(zone, &d.hostname, &t.cf_tunnel_id, MARK).await?;
            sqlx::query("update domain set cloudflare_zone_id = $2 where id = $1").bind(&d.id).bind(&zone.id).execute(call.db()).await?;
            anyhow::Ok(d.save_tunnel(app, &t, &record).await?)
        };
        match done.await {
            Ok(()) => {
                left.extend(d.tunnel_id.clone());
                moved.push(d.hostname.clone());
            }
            Err(e) => warnings.push(format!("{}: {e:#}", d.hostname)),
        }
    }
    if moved.is_empty() {
        warn("The shared tunnel", tunnels::delete(app, &t.id).await);
        return Err(told(format!("No domain moved to the shared tunnel. {}", warnings.join(" "))));
    }
    // Each server serves its own visitors: the main one stops sending them to the others.
    sqlx::query("update service set distribution = coalesce(distribution, '{}') || '{\"loadBalance\": false}', balance = null where id = $1")
        .bind(&s.id)
        .execute(call.db())
        .await?;
    if let Err(e) = tunnels::sync_routes(app, &t.id).await {
        warnings.push(format!("Tunnel routes: {e:#}"));
    }
    // The tunnels they left keep their routes until Cloudflare sends the names here.
    if !left.is_empty() {
        settle_later(app, left.into_iter().collect(), Vec::new()).await?;
    }
    if let Err(e) = proxy::sync_service(app, &s.id, None).await {
        warnings.push(format!("Proxy not updated: {e:#}"));
    }
    call.log_on(&me, &s, "service.closest-server", format!("Visitors of {} now reach their closest server through {account_name} ({})", s.name, moved.join(", "))).await;
    let stay: Vec<String> = stays.iter().map(|(name, why)| format!("{name} stays on the main server: it is {why}.")).collect();
    Ok(json!({ "moved": moved, "stay": stay, "warnings": warnings }))
}

/// Every domain goes back to how it was reached before. One that came later, or whose tunnel is gone, goes to the
/// main server the usual way. One that has nowhere to go stops it before anything changes.
pub async fn disable_closest(call: &Call) -> Done {
    let app = &call.app;
    let (me, s, shared) = closest_of(call).await?;
    let nothing = || json!({ "warnings": [] });
    let Some(t) = shared else { return Ok(nothing()) };
    if !is_used(app, &t).await? {
        return Ok(nothing());
    }
    let servers = Entry::all(app, &s, &me.org.id).await?;
    let main = servers.iter().find(|x| x.main).ok_or_else(|| told("Main server not found."))?;
    let before: Restore = t.restore.clone().and_then(|r| serde_json::from_value(r).ok()).unwrap_or_default();
    let names: Vec<Name> = entry_domains(call.db(), &s.id).await?.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
    let (mut back, mut rest, mut blockers) = (Vec::new(), Vec::new(), Vec::new());
    for d in names.into_iter().filter(|d| d.tunnel_id.as_ref() == Some(&t.id)) {
        let usual = Name { shared_tunnel: false, ..d.clone() };
        match before.domains.get(&d.id) {
            None => rest.push(usual),
            Some(b) if b.record == "tunnel" => match b.tunnel_id.clone().filter(|id| main.tunnels.iter().any(|t| t.id == *id)) {
                Some(id) => back.push((d.id, b, Way::Tunnel { id })),
                None => rest.push(usual),
            },
            Some(b) if b.record == "a" => match main.ip().cloned() {
                Some(ip) => back.push((d.id, b, Way::Untunnel { ip })),
                None => blockers.push(format!("{} had an A record, and {} has no public IP to point it at.", d.hostname, main.name)),
            },
            Some(b) => back.push((d.id, b, Way::Keep)),
        }
    }
    let plan = plan(main, &rest);
    blockers.extend(plan.blockers);
    if !blockers.is_empty() {
        return Err(told(blockers.join(" ")));
    }
    let rows = Domain::of(app, &s.id).await?;
    let row = |id: &str| rows.iter().find(|d| d.id == id && d.cloudflare_zone_id.is_some() && d.cloudflare_account_id.is_some());
    let mut failed = Vec::new();
    for (id, b, way) in back {
        let Some(d) = row(&id) else { continue };
        let done = async {
            sqlx::query("update domain set certificate_id = (select id from certificate where id = $2) where id = $1")
                .bind(&d.id)
                .bind(&b.certificate_id)
                .execute(call.db())
                .await?;
            match way {
                Way::Tunnel { id } => d.to_tunnel(app, &id).await?,
                Way::Untunnel { ip } => d.to_address(app, &ip, b.proxied, (b.https, b.force_https), &me.org.id).await?,
                // It had no record: the name leads nowhere again.
                _ => {
                    let (client, zone) = d.zone(app).await?;
                    if let Some(record) = &d.cloudflare_record_id {
                        client.remove(&zone, record).await?;
                    }
                    sqlx::query(
                        "update domain set tunnel_id = null, wants_tunnel = $2, tunnel_error = null, https = $3, force_https = $4, cloudflare_record_id = null where id = $1",
                    )
                    .bind(&d.id)
                    .bind(b.wants_tunnel)
                    .bind(b.https)
                    .bind(b.force_https)
                    .execute(call.db())
                    .await?;
                }
            }
            anyhow::Ok(())
        };
        if let Err(e) = done.await {
            failed.push(format!("{}: {e:#}", d.hostname));
        }
    }
    for step in plan.moves {
        let Some(d) = row(&step.domain_id) else { continue };
        let done = match &step.way {
            Way::Tunnel { id } => d.to_tunnel(app, id).await,
            Way::Untunnel { ip } => d.to_address(app, ip, true, (true, true), &me.org.id).await,
            _ => Ok(()),
        };
        if let Err(e) = done {
            failed.push(format!("{}: {e:#}", d.hostname));
        }
    }
    warn("The site", proxy::sync_service(app, &s.id, None).await);
    if !failed.is_empty() {
        settle_later(app, vec![t.id], Vec::new()).await?;
        return Err(told(format!("Closest server stays on until every domain has moved back. {}", failed.join(" "))));
    }
    if let Some(on) = before.load_balance {
        sqlx::query("update service set distribution = coalesce(distribution, '{}') || jsonb_build_object('loadBalance', $2::boolean) where id = $1")
            .bind(&s.id)
            .bind(on)
            .execute(call.db())
            .await?;
        warn("The site", proxy::sync_service(app, &s.id, None).await);
    }
    // It serves until Cloudflare no longer sends names to it.
    settle_later(app, Vec::new(), vec![t.id]).await?;
    call.log_on(&me, &s, "service.closest-server", format!("Visitors of {} enter through {} again", s.name, main.name)).await;
    Ok(nothing())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn plans() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../../tests/entry.json")).unwrap();
        assert!(cases.len() > 20);
        for c in cases {
            let target: Entry = serde_json::from_value(c["target"].clone()).unwrap();
            let names: Vec<Name> = serde_json::from_value(c["domains"].clone()).unwrap();
            assert_eq!(json!(plan(&target, &names)), c["plan"], "{c}");
            assert_eq!(json!(target.problem()), c["problem"], "{c}");
        }
    }

    #[test]
    fn order_and_zones() {
        let ids = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(swapped("a", "c", &ids("b c d")), ids("b a d"));
        let zone = |name: &str| Zone { id: name.into(), name: name.into(), active: true, account: None };
        let zones = [zone("example.com"), zone("eu.example.com")];
        let d = |hostname: &str| Domain {
            id: "d".into(),
            hostname: hostname.into(),
            generated: false,
            https: true,
            force_https: true,
            certificate_id: None,
            tunnel_id: None,
            wants_tunnel: false,
            cloudflare_account_id: None,
            cloudflare_zone_id: None,
            cloudflare_record_id: None,
        };
        assert_eq!(zone_for(&d("a.eu.example.com"), &zones).unwrap().name, "eu.example.com");
        assert_eq!(zone_for(&d("Example.com"), &zones).unwrap().name, "example.com");
        assert!(zone_for(&d("notexample.com"), &zones).is_err() && zone_for(&d("*.example.com"), &zones).is_err());
        let left = copies(&json!({ "copies": { "a:1": { "ok": true }, "b:1": { "ok": false } } }), |id| id == "b");
        assert_eq!(left, json!({ "b:1": { "ok": false } }));
    }
}
