//! Builds that reach the services of their environment (a database, for pages made at build time). A BuildKit
//! container in the environment's network runs the build. Its steps do not use Docker's DNS, so the names of the
//! services are passed as host entries.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, Mutex},
};

use regex::Regex;

use super::{Program, Run, args, log::Log};
use crate::{docker, machine::Machine, variables::vars::Vars};

const IMAGE: &str = "moby/buildkit:v0.29.0";
const PREFIX: &str = "serve-build-";
/// Made from the word "local" once; it stays, so builders that exist are found.
const SUFFIX: &str = "25bf8e";

pub struct Network {
    pub name: String,
    /// Every name a container answers to there, with its address.
    pub hosts: BTreeMap<String, String>,
}

/// One builder per network and server.
pub fn builder_of(network: &str) -> String {
    format!("{PREFIX}{}-{SUFFIX}", network.strip_prefix("serve-env-").unwrap_or(network))
}

fn container_of(builder: &str) -> String {
    format!("buildx_buildkit_{builder}0")
}

pub async fn hosts(m: &Machine, network: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let filters = HashMap::from([("network", vec![network])]);
    let options = bollard::query_parameters::ListContainersOptionsBuilder::default().filters(&filters).build();
    let mut out = BTreeMap::new();
    let fine = |n: &str| n.len() < 254 && n.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    for c in m.docker.list_containers(Some(options)).await? {
        let Some(info) = docker::found(m.docker.inspect_container(c.id.as_deref().unwrap_or_default(), None).await)? else { continue };
        let name = info.name.unwrap_or_default().trim_start_matches('/').to_owned();
        let Some(at) = info.network_settings.and_then(|n| n.networks?.remove(network)) else { continue };
        let Some(ip) = at.ip_address.filter(|ip| !ip.is_empty()) else { continue };
        if name.starts_with(&format!("buildx_buildkit_{PREFIX}")) {
            continue;
        }
        for n in at.aliases.into_iter().chain(at.dns_names).flatten().chain([name]).filter(|n| fine(n)) {
            out.entry(n).or_insert_with(|| ip.clone());
        }
    }
    Ok(out)
}

/// Whether a build variable names a service there. Only then the build runs in the environment's builder:
/// others keep Docker's own and its warm cache.
pub fn is_used(env: &Vars, hosts: &BTreeMap<String, String>) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    let names = |value: &str, host: &str| value.match_indices(host).any(|(i, _)| !word(value[..i].chars().next_back()) && !word(value[i + host.len()..].chars().next()));
    env.values().any(|v| hosts.keys().any(|h| names(v, h)))
}

async fn docker_cli<const N: usize>(run: &Run, m: &Machine, list: [&str; N]) -> anyhow::Result<String> {
    run.docker(m, Program { args: args(list), quiet: true, ..Program::default() }).await
}

/// Makes the builder when this server does not know it. False: buildx cannot run one here.
async fn ensure(run: &Run, m: &Machine, builder: &str, network: &str) -> bool {
    if docker_cli(run, m, ["buildx", "inspect", "--bootstrap", builder]).await.is_ok() {
        return true;
    }
    let made = async {
        let (net, image) = (format!("network={network}"), format!("image={IMAGE}"));
        docker_cli(run, m, ["buildx", "create", "--name", builder, "--driver", "docker-container", "--driver-opt", &net, "--driver-opt", &image]).await?;
        docker_cli(run, m, ["buildx", "inspect", "--bootstrap", builder]).await
    };
    match made.await {
        Ok(_) => true,
        Err(e) => {
            let why = e.downcast_ref::<super::Failed>().map_or_else(|| e.to_string(), |f| f.output.trim().lines().last().unwrap_or_default().to_owned());
            run.log.line(format!("Could not start a build container on the environment network ({why}); building without access to its services."));
            false
        }
    }
}

/// Builds that use each builder now. It stops after the last one: its cache stays on the disk.
static IN_USE: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Mutex::default);

fn count(key: &str, up: bool) -> usize {
    let mut all = IN_USE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let n = all.entry(key.to_owned()).or_default();
    *n = if up { *n + 1 } else { n.saturating_sub(1) };
    let left = *n;
    if left == 0 {
        all.remove(key);
    }
    left
}

/// The flags for a build in the environment's builder, or none when it cannot run.
pub async fn flags(run: &Run, m: &Machine, network: &Network) -> Option<Vec<String>> {
    let builder = builder_of(&network.name);
    if !ensure(run, m, &builder, &network.name).await {
        return None;
    }
    run.log.line(format!("Build steps can reach this environment's services ({} names)", network.hosts.len()));
    let mut out = args(["--builder", &builder, "--load"]);
    out.extend(network.hosts.iter().flat_map(|(host, ip)| ["--add-host".to_owned(), format!("{host}:{ip}")]));
    Some(out)
}

/// Runs a build while its builder counts as used.
pub async fn using<T>(m: &Machine, network: &str, work: impl Future<Output = T>) -> T {
    let builder = builder_of(network);
    let key = format!("{}:{builder}", m.row.id);
    count(&key, true);
    let done = work.await;
    if count(&key, false) == 0 {
        // One that does not stop only uses some memory.
        let _ = m.docker.stop_container(&container_of(&builder), None).await;
    }
    done
}

/// Cleanup: empties the caches of the builders of a server, and removes the ones whose network is gone. What
/// each prune said.
pub async fn prune(run: &Run, m: &Machine, hours: u32) -> anyhow::Result<Vec<String>> {
    let start = format!("buildx_buildkit_{PREFIX}");
    let filters = HashMap::from([("name", vec![start.as_str()])]);
    let options = bollard::query_parameters::ListContainersOptionsBuilder::default().all(true).filters(&filters).build();
    let mut said = Vec::new();
    for c in m.docker.list_containers(Some(options)).await? {
        let container = c.names.unwrap_or_default().into_iter().next().unwrap_or_default().trim_start_matches('/').to_owned();
        let Some(builder) = container.strip_prefix("buildx_buildkit_").and_then(|b| b.strip_suffix('0')).filter(|b| b.starts_with(PREFIX)) else { continue };
        let network = c.network_settings.and_then(|n| n.networks).into_iter().flat_map(HashMap::into_keys).find(|n| n.starts_with("serve-env-"));
        let exists = match &network {
            Some(n) => docker::found(m.docker.inspect_network(n, None).await)?.is_some(),
            None => false,
        };
        let Some(network) = network.filter(|_| exists) else {
            if docker_cli(run, m, ["buildx", "rm", "-f", builder]).await.is_err() {
                docker::remove_now(&m.docker, &container).await?;
                docker::done(m.docker.remove_volume(&format!("{container}_state"), None::<bollard::query_parameters::RemoveVolumeOptions>).await, &[404, 409])?;
            }
            continue;
        };
        let quiet = Run { log: Log::nowhere(), ..run.clone() };
        using(m, &network, async {
            if ensure(&quiet, m, builder, &network).await {
                let until = format!("until={hours}h");
                said.push(docker_cli(run, m, ["buildx", "prune", "--builder", builder, "-f", "--filter", &until]).await.unwrap_or_default());
            }
        })
        .await;
    }
    Ok(said)
}

/// The space a prune gave back, from its last line ("Total: 1.2GB").
pub fn freed(said: &str) -> Option<&str> {
    static TOTAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)total[^:]*:\s*([\d.]+\s*[kmgt]?i?b)").expect("the pattern is valid"));
    TOTAL.captures(said).and_then(|c| c.get(1)).map(|m| m.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(builder_of("serve-env-e1"), format!("serve-build-e1-{}", &crate::common::crypto::sha256_hex("local")[..6]));
        let hosts = BTreeMap::from([("db-x1".to_owned(), "10.0.0.2".to_owned())]);
        let used = |v: &str| is_used(&Vars::from_iter([("A".to_owned(), v.to_owned())]), &hosts);
        assert!(used("postgres://u:p@db-x1:5432/a") && used("db-x1") && !used("my-db-x1") && !used("db-x12") && !used("x"));
    }
}
