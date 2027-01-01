//! Keeps the disks of servers free. A usual run touches only Serve's own images and containers; one that someone
//! asked for, or that a full disk started, also takes caches of the whole machine.

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::Instant,
};

use bollard::query_parameters::{ListContainersOptionsBuilder, ListImagesOptionsBuilder, RemoveImageOptions};
use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::{
    App, Shared,
    common::settings,
    deploy::{Program, Run, args, network},
    docker::{self, label},
    instance::now_iso,
    machine::{LOCAL, Machine},
    monitoring::metrics,
    notify::{Event, notify_later},
};

/// Bytes from "Total reclaimed space: 1.2GB" or "Total: 1.2GB".
fn freed(said: &str) -> f64 {
    static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^([\d.]+)\s*([kmgt]?)i?b$").expect("the pattern is valid"));
    let Some(c) = network::freed(said).and_then(|t| SIZE.captures(t)) else { return 0.0 };
    let unit = match c[2].to_lowercase().as_str() {
        "k" => 1e3,
        "m" => 1e6,
        "g" => 1e9,
        "t" => 1e12,
        _ => 1.0,
    };
    (c[1].parse::<f64>().unwrap_or(0.0) * unit).round()
}

fn size(bytes: f64) -> String {
    match bytes {
        b if b < 1e6 => format!("{:.0} KB", b / 1e3),
        b if b < 1e9 => format!("{:.1} MB", b / 1e6),
        b => format!("{:.2} GB", b / 1e9),
    }
}

async fn prune<const N: usize>(run: &Run, m: &Machine, list: [&str; N]) -> f64 {
    run.docker(m, Program { args: args(list), quiet: true, ..Program::default() }).await.map_or(0.0, |said| freed(&said))
}

/// Containers of older deployments that stopped, as after a switch that failed. Only those of services that are known here;
/// never of the current deployment, or of a service that is stopped or on its way.
async fn old_containers(app: &App, m: &Machine) -> anyhow::Result<()> {
    let filters = HashMap::from([("label", vec![format!("{}=true", label::MANAGED)]), ("status", ["exited", "created", "dead"].map(str::to_owned).into())]);
    let all = m.docker.list_containers(Some(ListContainersOptionsBuilder::default().all(true).filters(&filters).build())).await?;
    let known: HashMap<String, Option<String>> = sqlx::query_as::<_, (String, Option<String>)>(
        "select id, current_deployment_id from service s where server_id = $1 and type = 'app' and status <> 'stopped'
         and not exists (select 1 from deployment d where d.service_id = s.id and d.status in ('queued', 'building', 'deploying'))",
    )
    .bind(&m.row.id)
    .fetch_all(&app.db)
    .await?
    .into_iter()
    .collect();
    for c in all {
        let has = |key: &str| c.labels.as_ref().and_then(|l| l.get(key));
        let (Some(current), Some(deployment), Some(id)) = (has(label::SERVICE).and_then(|s| known.get(s)), has(label::DEPLOYMENT), &c.id) else { continue };
        if current.as_ref() != Some(deployment) {
            docker::remove_now(&m.docker, id).await?;
        }
    }
    Ok(())
}

/// Images that are older than a day and that no container uses. Serve's own stay: going back needs them. So do named ones
/// that were built here: nothing could download them again.
async fn unused_images(m: &Machine) -> anyhow::Result<f64> {
    let d = &m.docker;
    let used: HashSet<String> = d.list_containers(Some(ListContainersOptionsBuilder::default().all(true).build())).await?.into_iter().filter_map(|c| c.image_id).collect();
    let before = (Utc::now() - TimeDelta::days(1)).timestamp();
    let mut total = 0.0;
    for i in d.list_images(Some(ListImagesOptionsBuilder::default().build())).await? {
        let tags: Vec<&String> = i.repo_tags.iter().filter(|t| *t != "<none>:<none>").collect();
        let is_ours = i.labels.contains_key(label::MANAGED) || tags.iter().any(|t| t.starts_with("serve/"));
        if used.contains(&i.id) || i.created > before || is_ours || (!tags.is_empty() && i.repo_digests.is_empty()) {
            continue;
        }
        // By name: an image with more than one cannot be removed by its id.
        let names = if tags.is_empty() { vec![&i.id] } else { tags };
        let mut gone = true;
        for name in names {
            gone &= d.remove_image(name, None::<RemoveImageOptions>, None).await.is_ok();
        }
        if gone {
            total += i.size as f64;
        }
    }
    Ok(total)
}

/// Networks that no container uses. Serve's own stay, and the ones that services join, also while those are stopped.
async fn unused_networks(app: &App, m: &Machine) -> anyhow::Result<()> {
    let d = &m.docker;
    let named: Vec<String> =
        sqlx::query_scalar("select n->>'name' from service, jsonb_array_elements(case when jsonb_typeof(runtime->'networks') = 'array' then runtime->'networks' else '[]' end) n where server_id = $1 and n ? 'name'")
            .bind(&m.row.id)
            .fetch_all(&app.db)
            .await?;
    let mut joined: HashSet<String> = named.into_iter().collect();
    // A stopped container keeps its networks, and cannot start again without them.
    for c in d.list_containers(Some(ListContainersOptionsBuilder::default().all(true).build())).await? {
        joined.extend(c.network_settings.and_then(|n| n.networks).unwrap_or_default().into_keys());
    }
    for n in d.list_networks(None).await? {
        let name = n.name.unwrap_or_default();
        let is_ours = n.labels.as_ref().and_then(|l| l.get(label::MANAGED)).is_some_and(|v| v == "true");
        if matches!(name.as_str(), "bridge" | "host" | "none") || is_ours || joined.contains(&name) || n.driver.as_deref() == Some("overlay") || n.scope.as_deref() == Some("swarm")
        {
            continue;
        }
        // One that is used after all is refused by Docker.
        let _ = d.remove_network(&n.id.unwrap_or(name)).await;
    }
    Ok(())
}

/// Volumes without a name that no container uses. Docker before its API 1.42 would take those with a name too, which have
/// data that was kept on purpose: nothing is done there.
async fn nameless_volumes(run: &Run, m: &Machine) -> f64 {
    let version = m.docker.version().await.ok().and_then(|v| v.api_version).unwrap_or_default();
    let number = |v: &str| v.parse::<u32>().unwrap_or(0);
    let new = version.split_once('.').is_some_and(|(major, minor)| (number(major), number(minor)) >= (1, 42));
    if new { prune(run, m, ["volume", "prune", "-f"]).await } else { 0.0 }
}

/// Serve's own rows that are past their time.
async fn old_rows(app: &App) -> sqlx::Result<()> {
    for sql in [
        "delete from job where status in ('done', 'failed') and created_at < now() - interval '7 days'",
        "delete from request_metric where minute < now() - interval '30 days'",
        "delete from activity where created_at < now() - interval '90 days'",
    ] {
        sqlx::query(sql).execute(&app.db).await?;
    }
    metrics::prune(app).await
}

async fn turn(server_id: &str) -> OwnedMutexGuard<()> {
    static TURNS: LazyLock<std::sync::Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>> = LazyLock::new(std::sync::Mutex::default);
    let turn = TURNS.lock().expect("nothing panics while it is held").entry(server_id.to_owned()).or_default().clone();
    turn.lock_owned().await
}

/// Cleans one server. `trigger`: "schedule", "manual" or "disk". One at a time for each server. Gives the run as Settings
/// show it; a failure is in there.
pub async fn clean(app: &Shared, trigger: &str, server_id: &str) -> anyhow::Result<Value> {
    let _turn = turn(server_id).await;
    let started = Instant::now();
    let keys = ["cleanupBuildCacheDays", "cleanupUnusedImages", "cleanupUnusedVolumes", "cleanupUnusedNetworks"];
    let s = settings::many(&app.db, &keys.map(str::to_owned)).await?;
    let is_on = |key: &str| s.get(key).is_some_and(|v| v == true);
    let (mut total, mut name) = (0.0, server_id.to_owned());
    let work = async {
        let m = app.machine(server_id).await?;
        name.clone_from(&m.row.name);
        if m.is_local() {
            old_rows(app).await?;
        }
        let run = Run::quiet(app);
        old_containers(app, &m).await?;
        // Layers that Serve's builds left.
        total += prune(&run, &m, ["image", "prune", "-f", "--filter", &format!("label={}=true", label::MANAGED)]).await;
        let days = if trigger == "disk" { 1 } else { s.get("cleanupBuildCacheDays").and_then(Value::as_u64).unwrap_or(7) };
        if days > 0 {
            total += prune(&run, &m, ["builder", "prune", "-f", "--filter", &format!("until={}h", days * 24)]).await;
            // Builders of environments have a cache of their own.
            total += network::prune(&run, &m, u32::try_from(days * 24).unwrap_or(168)).await.unwrap_or_default().iter().map(|said| freed(said)).sum::<f64>();
        }
        if trigger != "schedule" {
            total += prune(&run, &m, ["image", "prune", "-f"]).await;
        }
        if is_on("cleanupUnusedImages") || trigger == "disk" {
            total += unused_images(&m).await.unwrap_or(0.0);
        }
        if is_on("cleanupUnusedVolumes") {
            total += nameless_volumes(&run, &m).await;
        }
        if is_on("cleanupUnusedNetworks") {
            let _ = unused_networks(app, &m).await;
        }
        anyhow::Ok(())
    };
    let error = work.await.err().map(|e| format!("{e:#}"));
    let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    let run = json!({ "at": now_iso(), "trigger": trigger, "reclaimed": total, "durationMs": took, "error": error, "serverId": server_id, "serverName": name });
    settings::save(&app.db, "lastCleanup", Some(&run)).await?;
    // Put first in one statement: runs on several servers end together, and one that is lost runs again. The newest 30
    // stay, and the last of each server by schedule and by a full disk, which the schedule reads.
    sqlx::query(
        "insert into setting (key, value, updated_at) values ('cleanupHistory', $1, now())
         on conflict (key) do update set updated_at = now(), value = (select coalesce(jsonb_agg(e order by i), '[]') from (
           select e, i, row_number() over (partition by coalesce(e->>'serverId', 'local'), e->>'trigger' order by i) as r
           from jsonb_array_elements($1 || setting.value) with ordinality as t(e, i)) runs
         where i <= 30 or (r = 1 and e->>'trigger' in ('schedule', 'disk')))",
    )
    .bind(json!([run]))
    .execute(&app.db)
    .await?;
    Ok(run)
}

/// How full the disk is, from 0 to 100.
async fn fill(app: &App, m: &Machine) -> f64 {
    let disk = metrics::snapshot(app, m).await.map(|s| s.disk).unwrap_or_default();
    if disk.1 == 0 { 0.0 } else { disk.0 as f64 / disk.1 as f64 * 100.0 }
}

/// Every few minutes: runs by the clock, and where a disk is nearly full.
pub async fn due(app: &Shared) -> anyhow::Result<()> {
    let servers = crate::monitoring::reachable(app).await?;
    let done = futures_util::future::join_all(servers.iter().map(|id| due_on(app, id))).await;
    done.into_iter().collect::<anyhow::Result<Vec<_>>>().map(drop)
}

async fn due_on(app: &Shared, id: &str) -> anyhow::Result<()> {
    let keys = ["cleanupDiskThreshold", "cleanupEnabled", "cleanupIntervalHours", "cleanupHistory", "rootOrganizationId"];
    let s = settings::many(&app.db, &keys.map(str::to_owned)).await?;
    // Runs from before there were more servers are this one's.
    let last = |trigger: &str| {
        let all = s.get("cleanupHistory").and_then(Value::as_array).into_iter().flatten();
        all.filter(|r| r["serverId"].as_str().unwrap_or(LOCAL) == id && r["trigger"] == trigger).find_map(|r| r["at"].as_str()?.parse::<DateTime<Utc>>().ok())
    };
    let m = app.machine(id).await?;
    let before = fill(app, &m).await;
    if before >= s.get("cleanupDiskThreshold").and_then(Value::as_f64).unwrap_or(80.0) && last("disk").is_none_or(|t| Utc::now() - t > TimeDelta::hours(1)) {
        let run = clean(app, "disk", id).await?;
        let after = fill(app, &m).await.round();
        // An organization's own server tells that one; the instance's tell Root.
        let owner: Option<String> = sqlx::query_scalar("select owner_organization_id from server where id = $1").bind(id).fetch_optional(&app.db).await?.flatten();
        if let Some(to) = owner.or_else(|| s.get("rootOrganizationId")?.as_str().map(str::to_owned)) {
            let e = Event {
                title: format!("Disk is {:.0}% full{}", before, if m.is_local() { String::new() } else { format!(" on {}", m.row.name) }),
                body: format!("An automatic cleanup freed {}. The disk is now {after:.0}% full.", size(run["reclaimed"].as_f64().unwrap_or(0.0))),
                url: Some(format!("/servers/{id}/cleanup")),
                server_id: Some(id.to_owned()),
                data: json!({ "percent": before.round(), "nowPercent": after, "reclaimedBytes": run["reclaimed"] }),
                ..Event::default()
            };
            notify_later(app, to, "server.disk", e);
        }
        return Ok(());
    }
    let hours = s.get("cleanupIntervalHours").and_then(Value::as_f64).unwrap_or(24.0);
    let is_on = s.get("cleanupEnabled").is_none_or(|v| v != false);
    let waits = last("schedule").is_some_and(|t| (Utc::now() - t).as_seconds_f64() < hours * 3600.0);
    if is_on && !waits { clean(app, "schedule", id).await.map(drop) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert!((freed("deleted: a\nTotal reclaimed space: 1.2GB\n") - 1.2e9).abs() < 1.0 && (freed("ID\nTotal:\t3.5kB") - 3500.0).abs() < 1.0 && freed("x").abs() < 1.0);
        assert_eq!((size(1500.0), size(2.5e6), size(3.25e9)), ("2 KB".into(), "2.5 MB".into(), "3.25 GB".into()));
    }
}
