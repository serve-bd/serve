//! Removing services: what they run is stopped, their rows go, and their containers, DNS records and certificates
//! with them.

use std::{collections::HashSet, time::Duration};

use anyhow::Context;
use bollard::query_parameters::ListVolumesOptionsBuilder;
use serde_json::Value;
use sqlx::FromRow;
use tokio::time::timeout;

use super::lifecycle::{self, Gone};
use crate::{
    App, Shared,
    cloudflare::tunnels,
    common::{activity::Entry, ids::new_id},
    dashboard::Service,
    databases::{addons, branches},
    deploy::{queue as deploys, volumes},
    domains::{
        certificates,
        dns::{self, Client},
    },
    git::{status, webhooks},
    services::leftovers::Leftovers,
    worker::queue::{Job, enqueue},
};

/// Marks the DNS records Serve made for a database's own name.
pub const DATABASE_MARK: &str = "Serve database domain";

#[derive(Default)]
pub struct How<'a> {
    /// The data goes too.
    pub volumes: bool,
    /// Serve only forgets them: a server that is removed with its services kept. What runs stays as it is.
    pub leave_running: bool,
    /// The containers go now, not in a job: the server's row goes right after.
    pub now: bool,
    pub user_id: Option<&'a str>,
}

#[derive(FromRow)]
struct Domain {
    hostname: String,
    cloudflare_account_id: Option<String>,
    cloudflare_zone_id: Option<String>,
    cloudflare_record_id: Option<String>,
    tunnel_id: Option<String>,
}

/// A certificate nobody may need any more: the name, the server and the organization.
type Retired = (String, String, String);

/// Removes services with their previews. Returns what could not be removed, for whoever waits.
pub async fn teardown(app: &Shared, services: &[Service], how: How<'_>) -> anyhow::Result<Option<String>> {
    let Some(first) = services.first() else { return Ok(None) };
    let db = &app.db;
    let mut left = Leftovers::default();
    let chosen: Vec<&str> = services.iter().map(|s| s.id.as_str()).collect();
    let ids: Vec<String> = sqlx::query_scalar(
        "with recursive all_of as (select id from service where id = any($1) union select s.id from service s join all_of a on s.parent_service_id = a.id) select id from all_of",
    )
    .bind(&chosen)
    .fetch_all(db)
    .await?;
    let mut all = Vec::new();
    for id in &ids {
        all.extend(Service::load(db, id).await?);
    }
    branches::remove_of_previews(app, &ids).await?;
    // A deployment that waits is over; one that runs is told to stop.
    let running: Vec<(String, bool)> = sqlx::query_as(
        "update deployment d set status = case when d.status = 'queued' then 'cancelled' else d.status end, finished_at = case when d.status = 'queued' then now() else d.finished_at end
         from (select id, status from deployment where service_id = any($1) and status in ('queued', 'building', 'deploying') for update) old
         where d.id = old.id returning d.id, old.status = 'queued'",
    )
    .bind(&ids)
    .fetch_all(db)
    .await?;
    for (id, was_queued) in running {
        if !was_queued {
            deploys::tell_to_stop(db, &id).await?;
        }
    }
    if !how.leave_running {
        status::retire_live(app, &all).await?;
    }
    for s in services.iter().filter(|s| s.parent_service_id.is_none() && s.source()["type"] == "git" && s.source()["webhook"]["id"] != Value::Null) {
        webhooks::remove(app, s.source()).await;
    }
    let domains: Vec<Domain> = sqlx::query_as("select hostname, cloudflare_account_id, cloudflare_zone_id, cloudflare_record_id, tunnel_id from domain where service_id = any($1)")
        .bind(&ids)
        .fetch_all(db)
        .await?;
    let mut retired = Vec::new();
    if !how.leave_running {
        for d in &domains {
            left.note(format!("DNS record of {}", d.hostname), remove_record(app, d).await);
        }
        for s in &all {
            for r in addons::instances(s).iter().filter(|r| r.server_id != s.server_id) {
                left.note(format!("Read replica {} of {}", r.id, s.name), addons::remove_replica(app, s, r).await);
            }
        }
        remove_database_names(app, &all, &mut retired, &mut left).await?;
    }
    // Data that stays is listed, so that someone can use it again or delete it.
    if !how.volumes {
        let ran = |s: &&Service| s.parent_service_id.is_none() && s.current_deployment_id.is_some();
        for s in services.iter().filter(ran) {
            match s.r#type.as_str() {
                "database" => keep_database(app, s).await?,
                _ if !how.leave_running => keep_volumes(app, s, &mut left).await?,
                _ => {}
            }
        }
    }
    if !how.leave_running {
        let shared: Vec<String> = sqlx::query_scalar("select id from cloudflare_tunnel where service_id = any($1)").bind(&ids).fetch_all(db).await?;
        for id in shared {
            left.note("Cloudflare Tunnel of the closest server", tunnels::delete(app, &id).await);
        }
    }
    sqlx::query("delete from service where id = any($1)").bind(&ids).execute(db).await?;
    // Asked now: another service with the name still needs its certificate.
    for (name, server, organization) in retired {
        left.note(format!("Certificate for {name}"), certificates::retire_for(app, &name, &server, &organization).await.map_err(Into::into));
    }
    let of_databases = all.iter().flat_map(|s| [&s.database()["domainTunnelId"], &s.database()["pooler"]["public"]["tunnelId"]]).filter_map(Value::as_str);
    let tunnels: HashSet<&str> = domains.iter().filter_map(|d| d.tunnel_id.as_deref()).chain(of_databases).filter(|t| !t.is_empty()).collect();
    for id in tunnels {
        left.note("Cloudflare Tunnel routes", tunnels::sync_routes(app, id).await);
    }
    if !how.leave_running {
        for s in &all {
            let cfg = s.database();
            let own = cfg["dataVolume"].as_str().filter(|v| cfg["dataVolumeOwned"] == true && !v.is_empty() && !v.starts_with('/'));
            let gone = Gone {
                service_id: s.id.clone(),
                slug: s.slug.clone(),
                kind: s.r#type.clone(),
                remove_volumes: how.volumes,
                keep_backups: !how.volumes,
                environment_id: Some(s.environment_id.clone()),
                server_id: s.server_id.clone(),
                volumes: own.into_iter().map(str::to_owned).collect(),
                ..Gone::default()
            };
            for server_id in s.servers().into_iter().skip(1) {
                queue_removal(app, &Gone { server_id, keep_files: true, keep_backups: false, volumes: Vec::new(), ..gone.clone() }).await?;
            }
            if how.now {
                left.note(format!("Containers of {}", s.name), lifecycle::destroy(app, &gone).await);
            } else {
                queue_removal(app, &gone).await?;
            }
        }
    }
    Ok(left.record(db, Entry { user_id: how.user_id, project_id: Some(&first.project_id), ..Entry::default() }).await)
}

/// Leaves the containers to a job. It waits its turn after what the service does now.
pub async fn queue_removal(app: &App, gone: &Gone) -> anyhow::Result<()> {
    let key = format!("service:{}", gone.service_id);
    enqueue(&app.db, Job { kind: "service.delete", payload: serde_json::to_value(gone)?, key: Some(&key), ..Job::default() }).await?;
    Ok(())
}

/// The DNS record Serve made for a domain; nothing without one.
async fn remove_record(app: &App, d: &Domain) -> anyhow::Result<()> {
    let (Some(account), Some(zone), Some(record)) = (&d.cloudflare_account_id, &d.cloudflare_zone_id, &d.cloudflare_record_id) else { return Ok(()) };
    let client = Client::of_account(app, account).await?;
    match client.zone(zone).await? {
        Some(zone) => client.remove(&zone, record).await,
        None => Ok(()),
    }
}

/// Removes the records Serve made for a database's name, never anyone else's.
pub async fn remove_database_records(app: &App, name: &str, organization_id: &str) -> anyhow::Result<()> {
    let Some(account) = dns::account_for(app, &[name.to_owned()], organization_id, None).await? else { return Ok(()) };
    let client = Client::of_account(app, &account).await?;
    let Some(zone) = client.zone_of(name).await? else { return Ok(()) };
    for r in client.records(&zone, Some(name), None).await?.iter().filter(|r| r.comment.as_deref() == Some(DATABASE_MARK)) {
        client.remove(&zone, &r.id).await?;
    }
    Ok(())
}

async fn remove_database_names(app: &App, services: &[Service], retired: &mut Vec<Retired>, left: &mut Leftovers) -> anyhow::Result<()> {
    let removed: Vec<&str> = services.iter().map(|s| s.id.as_str()).collect();
    for s in services.iter().filter(|s| s.parent_service_id.is_none() && s.database.is_some()) {
        let cfg = s.database();
        let replicas: Vec<String> = addons::instances(s).into_iter().map(|r| r.server_id).collect();
        for (name, servers, own) in [
            (&cfg["domain"], vec![s.server_id.clone()], true),
            (&cfg["pooler"]["public"]["domain"], vec![s.server_id.clone()], false),
            (&cfg["replica"]["public"]["domain"], replicas, false),
        ] {
            let Some(name) = name.as_str().filter(|n| !n.is_empty()) else { continue };
            if own {
                let shared: bool = sqlx::query_scalar("select exists (select 1 from service where lower(database->>'domain') = lower($1) and id <> all($2))")
                    .bind(name)
                    .bind(&removed)
                    .fetch_one(&app.db)
                    .await?;
                if shared {
                    continue;
                }
            }
            retired.extend(servers.into_iter().map(|server| (name.to_owned(), server, s.organization_id.clone())));
            left.note(format!("DNS record of {name}"), remove_database_records(app, name, &s.organization_id).await);
        }
    }
    Ok(())
}

async fn keep_database(app: &App, s: &Service) -> sqlx::Result<()> {
    let cfg = s.database();
    let text = |key: &str| cfg[key].as_str().filter(|v| !v.is_empty());
    let volume = text("dataVolume");
    sqlx::query(
        "insert into kept_database (id, organization_id, server_id, name, engine, version, image, username, password, token, database, volume, owned, data_mount_path, pgdata, project_id, environment_id)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)",
    )
    .bind(new_id())
    .bind(&s.organization_id)
    .bind(&s.server_id)
    .bind(&s.name)
    .bind(text("engine").unwrap_or_default())
    .bind(text("version").unwrap_or_default())
    .bind(text("image"))
    .bind(text("username").unwrap_or_default())
    .bind(text("password").unwrap_or_default())
    .bind(text("token"))
    .bind(text("database").unwrap_or_default())
    .bind(volume.map_or_else(|| volumes::name(&s.slug, "data"), str::to_owned))
    .bind(volume.is_none() || cfg["dataVolumeOwned"] == true)
    .bind(text("dataMountPath"))
    .bind(text("pgdata"))
    .bind(&s.project_id)
    .bind(&s.environment_id)
    .execute(&app.db)
    .await?;
    Ok(())
}

/// Volumes made outside Serve are not its own to show or delete.
async fn keep_volumes(app: &App, s: &Service, left: &mut Leftovers) -> anyhow::Result<()> {
    let mut rows: Vec<(String, String, Option<String>)> = Vec::new();
    if s.r#type == "app" {
        for server in s.servers() {
            for v in volumes::list(&s.runtime, "volumes").iter().filter(|v| v["kind"] == "volume" && v["external"] != true) {
                rows.push((server.clone(), volumes::name(&s.slug, v["source"].as_str().unwrap_or_default()), v["mountPath"].as_str().map(str::to_owned)));
            }
        }
    } else {
        // Compose marks them with its project. A server that is gone does not hold up the removal.
        let listed = async {
            let m = app.machine(&s.server_id).await?;
            let filters = std::collections::HashMap::from([("label", vec![format!("com.docker.compose.project={}", s.slug)])]);
            anyhow::Ok(m.docker.list_volumes(Some(ListVolumesOptionsBuilder::default().filters(&filters).build())).await?)
        };
        match timeout(Duration::from_secs(15), listed).await.context("The server did not answer in time.").flatten() {
            Ok(found) => rows.extend(found.volumes.unwrap_or_default().into_iter().map(|v| (s.server_id.clone(), v.name, None))),
            Err(e) => left.note(format!("Volumes of {} stay on its server but could not be listed in Serve", s.name), anyhow::Result::<()>::Err(e)),
        }
    }
    for (server, volume, path) in rows {
        sqlx::query(
            "insert into kept_volume (id, organization_id, project_id, environment_id, service_name, service_type, server_id, volume, mount_path, owned)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, true)",
        )
        .bind(new_id())
        .bind(&s.organization_id)
        .bind(&s.project_id)
        .bind(&s.environment_id)
        .bind(&s.name)
        .bind(&s.r#type)
        .bind(server)
        .bind(volume)
        .bind(path)
        .execute(&app.db)
        .await?;
    }
    Ok(())
}

/// What a move leaves behind on the old server.
pub fn moved(s: &Service) -> Gone {
    Gone {
        service_id: s.id.clone(),
        slug: s.slug.clone(),
        kind: s.r#type.clone(),
        environment_id: Some(s.environment_id.clone()),
        server_id: s.server_id.clone(),
        keep_files: true,
        keep_server_files: true,
        ..Gone::default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn jobs_read_what_node_wrote() {
        let old = json!({ "serviceId": "s", "slug": "web", "type": "app", "removeVolumes": true, "keepBackups": false, "environmentId": "e", "serverId": "local", "volumes": [] });
        let gone: Gone = serde_json::from_value(old).unwrap();
        assert!(gone.remove_volumes && gone.kind == "app" && !gone.keep_files);
        assert_eq!(serde_json::to_value(&gone).unwrap()["serviceId"], "s");
    }
}
