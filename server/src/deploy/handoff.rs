//! Containers made outside Serve that a deployment takes over or copies.

use bollard::{
    Docker,
    models::{ContainerInspectResponse, ContainerUpdateBody, RestartPolicy, RestartPolicyNameEnum},
    query_parameters::{RenameContainerOptionsBuilder, StopContainerOptionsBuilder},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{log::Log, volumes};
use crate::docker;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Handoff {
    pub container_id: String,
    pub name: String,
    /// "copy": the old one keeps running. Else it is taken over.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Volumes or folders copied into the service's own volumes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<Pair>,
    /// Built from this repository from the next deployment on: the first one runs the image as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pair {
    pub from: String,
    pub to: String,
}

impl Handoff {
    pub fn is_copy(&self) -> bool {
        self.mode.as_deref() == Some("copy")
    }

    /// The name the old one keeps once a service runs in its place.
    fn kept(&self) -> String {
        format!("{}-before-serve", self.name)
    }

    async fn look(&self, d: &Docker) -> anyhow::Result<Option<ContainerInspectResponse>> {
        Ok(docker::found(d.inspect_container(&self.container_id, None).await)?)
    }

    async fn rename(&self, d: &Docker, to: &str) {
        let _ = d.rename_container(&self.container_id, RenameContainerOptionsBuilder::default().name(to).build()).await;
    }

    async fn restart(&self, d: &Docker, policy: RestartPolicy) {
        let _ = d.update_container(&self.container_id, ContainerUpdateBody { restart_policy: Some(policy), ..ContainerUpdateBody::default() }).await;
    }

    async fn stop(&self, d: &Docker, seconds: i32) -> anyhow::Result<()> {
        let options = StopContainerOptionsBuilder::default().t(seconds).build();
        Ok(docker::done(d.stop_container(&self.container_id, Some(options)).await, &[304])?)
    }

    /// The old one's restart policy, read before it is changed.
    pub async fn policy(&self, d: &Docker) -> anyhow::Result<Option<RestartPolicy>> {
        Ok(self.look(d).await?.and_then(|i| i.host_config?.restart_policy))
    }

    /// Stops the old container and keeps it: its restart policy goes off, so its own tools do not start it by
    /// accident, and it gives up its name.
    pub async fn retire(&self, d: &Docker, log: &Log, seconds: i32) -> anyhow::Result<()> {
        let Some(info) = self.look(d).await? else {
            log.line(format!("{} is gone already", self.name));
            return Ok(());
        };
        self.restart(d, RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None }).await;
        if info.state.and_then(|s| s.running) == Some(true) {
            log.line(format!("Stopping {}", self.name));
            self.stop(d, seconds).await?;
        }
        if info.name.as_deref().map(|n| n.trim_start_matches('/')) == Some(&self.name) {
            self.rename(d, &self.kept()).await;
        }
        log.line(format!("{} is stopped and kept as {}, with its restart policy off", self.name, self.kept()));
        Ok(())
    }

    /// Puts it back as it was, after a takeover that failed.
    pub async fn restore(&self, d: &Docker, policy: Option<RestartPolicy>, log: &Log) -> anyhow::Result<()> {
        let Some(info) = self.look(d).await? else { return Ok(()) };
        if info.name.as_deref().map(|n| n.trim_start_matches('/')) != Some(&self.name) {
            self.rename(d, &self.name).await;
        }
        if let Some(policy) = policy {
            self.restart(d, policy).await;
        }
        if info.state.and_then(|s| s.running) != Some(true) && d.start_container(&self.container_id, None).await.is_ok() {
            log.line(format!("Started {} again", self.name));
        }
        Ok(())
    }

    /// Copies its volumes and folders into the service's own. It stops meanwhile: files are not copied while it
    /// writes them.
    pub async fn copy_volumes(&self, d: &Docker, service_id: &str, log: &Log) -> anyhow::Result<()> {
        if self.volumes.is_empty() {
            return Ok(());
        }
        let ran = self.look(d).await?.and_then(|i| i.state?.running) == Some(true);
        if ran {
            log.line(format!("Stopping {} while its data is copied", self.name));
            self.stop(d, 30).await?;
        }
        let mut done = Ok(());
        for p in &self.volumes {
            log.line(format!("Copying {} into {}", p.from, p.to));
            done = volumes::copy(d, service_id, &p.from, &p.to).await;
            if done.is_err() {
                break;
            }
        }
        if ran {
            match d.start_container(&self.container_id, None).await {
                Ok(()) => log.line(format!("Started {} again", self.name)),
                Err(e) => log.line(format!("Warning: {} did not start again: {}", self.name, docker::reason(&e))),
            }
        }
        done
    }
}
