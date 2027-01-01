//! The private network of each environment.

use std::collections::HashMap;

use bollard::{
    models::{NetworkConnectRequest, NetworkCreateRequest, NetworkDisconnectRequest},
    query_parameters::{ListContainersOptionsBuilder, RemoveContainerOptionsBuilder, RemoveVolumeOptions},
};

use crate::{docker, machine::Machine};

/// On an isolated stack's own network: the proxy joins every network that has it.
pub const STACK_LABEL: &str = "serve.stack-network";

/// Shared only by the services of one environment.
pub fn name_of(environment_id: &str) -> String {
    format!("serve-env-{environment_id}")
}

/// Makes the network of an environment and lets the proxy in.
pub async fn ensure(m: &Machine, environment_id: &str) -> anyhow::Result<String> {
    let name = name_of(environment_id);
    if docker::found(m.docker.inspect_network(&name, None).await)?.is_none() {
        let labels = HashMap::from([(docker::label::MANAGED.to_owned(), "true".to_owned()), ("serve.environment".to_owned(), environment_id.to_owned())]);
        let wanted = NetworkCreateRequest { name: name.clone(), driver: Some("bridge".into()), attachable: Some(true), labels: Some(labels), ..NetworkCreateRequest::default() };
        docker::create_network(&m.docker, wanted, docker::environment_subnet).await?;
    }
    docker::join(&m.docker, &m.proxy_container(), &name).await?;
    Ok(name)
}

/// Puts a container in a network under these names.
pub async fn join_as(m: &Machine, container: &str, network: &str, aliases: Vec<String>) -> Result<(), bollard::errors::Error> {
    let config = bollard::models::EndpointSettings { aliases: Some(aliases), ..Default::default() };
    m.docker.connect_network(network, NetworkConnectRequest { container: container.into(), endpoint_config: Some(config) }).await
}

pub async fn leave(m: &Machine, container: &str, network: &str) -> Result<(), bollard::errors::Error> {
    docker::done(m.docker.disconnect_network(network, NetworkDisconnectRequest { container: container.into(), force: Some(true) }).await, &[403, 404, 500])
}

/// Removes the network of an environment once only Serve's own helpers use it.
pub async fn remove_if_unused(m: &Machine, environment_id: &str) -> anyhow::Result<()> {
    let name = name_of(environment_id);
    let filters = HashMap::from([("network", vec![name.clone()])]);
    let all = m.docker.list_containers(Some(ListContainersOptionsBuilder::default().all(true).filters(&filters).build())).await?;
    let names: Vec<String> = all.iter().filter_map(|c| Some(c.names.as_ref()?.first()?.trim_start_matches('/').to_owned())).collect();
    let is_shared = |n: &str| n == m.proxy_container() || n.starts_with("serve-tunnel-");
    let is_builder = |n: &str| n.starts_with("buildx_buildkit_serve-build-");
    if names.iter().any(|n| !is_shared(n) && !n.starts_with("serve-link-") && !is_builder(n)) {
        return Ok(());
    }
    for n in &names {
        if is_shared(n) {
            leave(m, n, &name).await?;
            continue;
        }
        docker::done(m.docker.remove_container(n, Some(RemoveContainerOptionsBuilder::default().force(true).build())).await, &[404, 409])?;
        if is_builder(n) {
            docker::done(m.docker.remove_volume(&format!("{n}_state"), None::<RemoveVolumeOptions>).await, &[404, 409])?;
        }
    }
    docker::done(m.docker.remove_network(&name).await, &[404])?;
    Ok(())
}
