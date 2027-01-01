//! Starting, stopping and removing what services run.

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, bail};
use bollard::{
    models::{ContainerSummary, ContainerUpdateBody},
    query_parameters::{
        ListImagesOptionsBuilder, ListVolumesOptions, PruneImagesOptionsBuilder, RemoveImageOptionsBuilder, RemoveVolumeOptions, RestartContainerOptionsBuilder,
        StopContainerOptionsBuilder,
    },
};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};

use crate::{
    App, Shared,
    actions::restart_policy,
    dashboard::Service,
    databases::addons,
    deploy::{Run, compose, database, run::set_status, volumes},
    docker::{self, label},
    instance::data_dir,
    machine::Machine,
    networks, proxy, removed,
};

async fn load(app: &App, id: &str) -> anyhow::Result<Service> {
    Service::load(&app.db, id).await?.context("Service not found")
}

/// The containers of the version that runs now (apps), or all of them.
async fn current(s: &Service, m: &Machine) -> anyhow::Result<Vec<ContainerSummary>> {
    let all = docker::of_service(&m.docker, &s.id, true).await?;
    if s.r#type != "app" {
        return Ok(all);
    }
    let of = |c: &ContainerSummary, key: &str| c.labels.as_ref().and_then(|l| l.get(key)).cloned();
    let (now, old): (Vec<_>, Vec<_>) = all.into_iter().partition(|c| of(c, label::DEPLOYMENT) == s.current_deployment_id);
    // A server the last deployment did not reach runs the version before.
    if now.is_empty() && m.row.id != s.server_id {
        return Ok(old.into_iter().filter(|c| of(c, label::KIND).as_deref() != Some("predeploy")).collect());
    }
    Ok(now)
}

/// The other servers of a service, and those of its read replicas. One that does not answer stops nothing.
async fn others(app: &App, s: &Service) -> Vec<Arc<Machine>> {
    let mut ids: Vec<String> = s.servers().into_iter().skip(1).chain(addons::instances(s).into_iter().map(|r| r.server_id)).filter(|id| *id != s.server_id).collect();
    ids.sort();
    ids.dedup();
    join_all(ids.iter().map(|id| app.machine(id)).collect::<Vec<_>>()).await.into_iter().flatten().collect()
}

fn id_of(c: &ContainerSummary) -> &str {
    c.id.as_deref().unwrap_or_default()
}

/// The limit on crashes takes a container's restart policy away: starting it puts its own back.
async fn put_policy_back(s: &Service, m: &Machine, id: &str) {
    if s.r#type == "app" {
        let body = ContainerUpdateBody { restart_policy: Some(restart_policy(&s.runtime["restartPolicy"])), ..ContainerUpdateBody::default() };
        let _ = m.docker.update_container(id, body).await;
    }
}

/// One that failed part way must not leave the state that was shown when it was asked for.
async fn settle<T>(app: &App, id: &str, pending: &[&str], done: anyhow::Result<T>) -> anyhow::Result<T> {
    if done.is_err()
        && let Ok(s) = load(app, id).await
        && pending.contains(&s.status.as_str())
    {
        settle_from_containers(app, &s).await;
    }
    done
}

/// A service's state as its containers show it.
pub async fn settle_from_containers(app: &App, s: &Service) {
    let runs = match app.machine(&s.server_id).await {
        Ok(m) => docker::of_service(&m.docker, &s.id, false).await.is_ok_and(|c| !c.is_empty()),
        Err(_) => false,
    };
    let status = if runs {
        "running"
    } else if s.status == "stopped" {
        "stopped"
    } else {
        "crashed"
    };
    let _ = set_status(app, &s.id, status).await;
}

pub async fn stop(app: &App, id: &str) -> anyhow::Result<()> {
    settle(app, id, &["stopped"], stop_now(app, id).await).await
}

async fn stop_now(app: &App, id: &str) -> anyhow::Result<()> {
    let s = load(app, id).await?;
    let stop = async |m: &Machine| {
        let all = docker::of_service(&m.docker, &s.id, true).await?;
        let options = StopContainerOptionsBuilder::default().t(15).build();
        join_all(all.iter().map(|c| m.docker.stop_container(id_of(c), Some(options.clone()))).collect::<Vec<_>>()).await;
        anyhow::Ok(())
    };
    let own = app.machine(&s.server_id).await?;
    stop(&own).await?;
    for m in others(app, &s).await {
        let _ = stop(&m).await;
    }
    set_status(app, &s.id, "stopped").await?;
    // Its site shows a page for services that are stopped.
    let _ = proxy::sync_service(app, &s.id, None).await;
    Ok(())
}

/// A database without a container is made anew.
async fn deploy_database(app: &Shared, s: &mut Service) -> anyhow::Result<()> {
    set_status(app, &s.id, "deploying").await?;
    Box::pin(database::deploy(&Run::quiet(app), s, None, false)).await
}

async fn start_replicas(app: &Shared, s: &mut Service) {
    if s.r#type == "database" && s.database()["replica"]["enabled"] == true {
        // One that fails shows as not running on the page of replicas.
        addons::start_replicas(&Run::quiet(app), s).await;
    }
}

/// False: there is nothing to start, it has to be deployed.
pub async fn start(app: &Shared, id: &str) -> anyhow::Result<bool> {
    settle(app, id, &["deploying"], start_now(app, id).await).await
}

async fn start_now(app: &Shared, id: &str) -> anyhow::Result<bool> {
    let mut s = load(app, id).await?;
    let own = app.machine(&s.server_id).await?;
    let all = current(&s, &own).await?;
    if all.is_empty() {
        if s.r#type != "database" {
            return Ok(false);
        }
        deploy_database(app, &mut s).await?;
        return Ok(true);
    }
    let start = async |m: &Machine, all: &[ContainerSummary]| {
        let one = async |c: &ContainerSummary| {
            put_policy_back(&s, m, id_of(c)).await;
            docker::done(m.docker.start_container(id_of(c), None).await, &[304])
        };
        join_all(all.iter().map(one).collect::<Vec<_>>()).await
    };
    let done = start(&own, &all).await;
    for m in others(app, &s).await {
        if let Ok(all) = current(&s, &m).await {
            start(&m, &all).await;
        }
    }
    if let Some(Err(e)) = done.iter().find(|_| done.iter().all(Result::is_err)) {
        set_status(app, &s.id, "crashed").await?;
        bail!("The service could not be started: {}", docker::reason(e));
    }
    set_status(app, &s.id, "running").await?;
    let _ = proxy::sync_service(app, &s.id, None).await;
    start_replicas(app, &mut s).await;
    Ok(true)
}

pub async fn restart(app: &Shared, id: &str) -> anyhow::Result<()> {
    settle(app, id, &["restarting", "deploying"], restart_now(app, id).await).await
}

async fn restart_now(app: &Shared, id: &str) -> anyhow::Result<()> {
    let mut s = load(app, id).await?;
    let own = app.machine(&s.server_id).await?;
    let all = current(&s, &own).await?;
    if all.is_empty() {
        if s.r#type == "database" {
            return deploy_database(app, &mut s).await;
        }
        set_status(app, &s.id, "crashed").await?;
        bail!("No containers exist for this service. Deploy it again.");
    }
    set_status(app, &s.id, "restarting").await?;
    let restart = async |m: &Machine, all: &[ContainerSummary]| {
        let one = async |c: &ContainerSummary| {
            put_policy_back(&s, m, id_of(c)).await;
            m.docker.restart_container(id_of(c), Some(RestartContainerOptionsBuilder::default().t(10).build())).await
        };
        join_all(all.iter().map(one).collect::<Vec<_>>()).await
    };
    let done = restart(&own, &all).await;
    for m in others(app, &s).await {
        if let Ok(all) = current(&s, &m).await {
            restart(&m, &all).await;
        }
    }
    if let Some(Err(e)) = done.iter().find(|_| done.iter().all(Result::is_err)) {
        bail!("The service could not be restarted: {}", docker::reason(e));
    }
    set_status(app, &s.id, "running").await?;
    let _ = proxy::sync_service(app, &s.id, None).await;
    start_replicas(app, &mut s).await;
    Ok(())
}

/* Removal */

/// What a removed service left on one server: the payload of the job "service.delete".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Gone {
    pub service_id: String,
    pub slug: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub remove_volumes: bool,
    pub environment_id: Option<String>,
    pub server_id: String,
    /// Its files on Serve's own machine stay: it only leaves this server.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keep_files: bool,
    /// Its backups stay: they may be all that is left of the data.
    pub keep_backups: bool,
    /// Its folder on that server stays: a stack's `./data` is there.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keep_server_files: bool,
    /// Volumes of its own with names from before.
    pub volumes: Vec<String>,
    /// An app was taken off one of its servers. The server may be gone for good.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub extra_cleanup: bool,
}

pub async fn destroy(app: &Shared, gone: &Gone) -> anyhow::Result<()> {
    if !gone.extra_cleanup {
        return destroy_now(app, gone).await;
    }
    // It may have come back to that server since.
    if let Some(s) = Service::load(&app.db, &gone.service_id).await?
        && s.servers().contains(&gone.server_id)
    {
        return Ok(());
    }
    let late = "The server did not answer. Its containers of this app stay until it is back and cleaned up.";
    tokio::time::timeout(Duration::from_secs(120), destroy_now(app, gone)).await.context(late)?
}

async fn destroy_now(app: &Shared, gone: &Gone) -> anyhow::Result<()> {
    let m = app.machine(if gone.server_id.is_empty() { crate::machine::LOCAL } else { &gone.server_id }).await?;
    let d = &m.docker;
    let _ = proxy::remove_service(app, &gone.service_id, std::slice::from_ref(&m.row.id)).await;
    if gone.kind == "compose" {
        compose::down(&Run::quiet(app), &m, &gone.slug, gone.remove_volumes).await?;
    }
    let all = docker::of_service(d, &gone.service_id, true).await?;
    let mounted: Vec<String> = all.iter().flat_map(|c| c.mounts.iter().flatten().filter_map(|v| v.name.clone())).collect();
    for done in join_all(all.iter().map(|c| removed::remove(&app.db, d, id_of(c), 5)).collect::<Vec<_>>()).await {
        done?;
    }
    if gone.remove_volumes {
        // Volumes start with the service's name; another service's name may start the same way.
        let prefix = volumes::name(&gone.slug, "");
        let slugs: Vec<String> = sqlx::query_scalar("select slug from service where id <> $1").bind(&gone.service_id).fetch_all(&app.db).await?;
        let longer: Vec<String> = slugs.iter().map(|s| volumes::name(s, "")).filter(|p| p.len() > prefix.len() && p.starts_with(&prefix)).collect();
        let kept: Vec<String> = sqlx::query_scalar("select volume from kept_database where server_id = $1").bind(&m.row.id).fetch_all(&app.db).await?;
        let own = |name: &String| name.starts_with(&prefix) && !kept.contains(name) && (mounted.contains(name) || !longer.iter().any(|p| name.starts_with(p)));
        let found = d.list_volumes(None::<ListVolumesOptions>).await?.volumes.unwrap_or_default().into_iter().map(|v| v.name).filter(own);
        for name in found.chain(gone.volumes.iter().cloned()) {
            let _ = d.remove_volume(&name, None::<RemoveVolumeOptions>).await;
        }
    }
    let names = vec![format!("serve/{}:*", gone.slug), format!("serve/compose/{}:*", gone.slug)];
    for i in d.list_images(Some(ListImagesOptionsBuilder::default().filters(&HashMap::from([("reference", names)])).build())).await? {
        for tag in &i.repo_tags {
            let _ = d.remove_image(tag, Some(RemoveImageOptionsBuilder::default().force(true).build()), None).await;
        }
    }
    if !gone.keep_files {
        let own = |folder: &str| data_dir().join(folder).join(&gone.service_id);
        let _ = tokio::fs::remove_dir_all(own("services")).await;
        let _ = tokio::fs::remove_dir_all(own("uploads")).await;
        if !gone.keep_backups {
            let _ = tokio::fs::remove_dir_all(own("backups")).await;
        }
    }
    if !m.is_local() && !gone.keep_server_files {
        let _ = m.remove(&m.path(&format!("services/{}", gone.service_id))).await;
    }
    let old = HashMap::from([("dangling", vec!["true".to_owned()]), ("label", vec![format!("{}={}", label::SERVICE, gone.service_id)])]);
    let _ = d.prune_images(Some(PruneImagesOptionsBuilder::default().filters(&old).build())).await;
    if let Some(environment) = &gone.environment_id {
        networks::remove_if_unused(&m, environment).await?;
    }
    Ok(())
}
