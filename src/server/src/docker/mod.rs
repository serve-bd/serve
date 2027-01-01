//! Common work with a Docker Engine.

pub mod console;
pub mod exec;
pub mod networks;
pub mod registries;
pub mod removed;
pub mod terminal;

use std::collections::{HashMap, HashSet};

use anyhow::{Context, bail};
use bollard::{
    Docker,
    auth::DockerCredentials,
    exec::{CreateExecOptions, StartExecResults},
    models::{ContainerCreateBody, ContainerSummary, HostConfigLogConfig, Ipam, IpamConfig, NetworkConnectRequest, NetworkCreateRequest, RestartPolicy, RestartPolicyNameEnum},
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptionsBuilder, ListContainersOptionsBuilder, ListNetworksOptionsBuilder, LogsOptionsBuilder, RemoveContainerOptionsBuilder,
        RemoveImageOptionsBuilder, TagImageOptionsBuilder,
    },
};
use futures_util::StreamExt;
use tokio::sync::mpsc::Sender;

use crate::common::retry::retry;

pub mod label {
    pub const MANAGED: &str = "serve.managed";
    pub const SERVICE: &str = "serve.service";
    pub const KIND: &str = "serve.kind";
    pub const SLUG: &str = "serve.slug";
    pub const DEPLOYMENT: &str = "serve.deployment";
    /// Images built from a repository: their branch, and a key of all that the build used.
    pub const BRANCH: &str = "serve.branch";
    pub const BUILD_KEY: &str = "serve.build-key";
}

/// The code of an answer that refuses something.
pub fn status(e: &bollard::errors::Error) -> Option<u16> {
    match e {
        bollard::errors::Error::DockerResponseServerError { status_code, .. } => Some(*status_code),
        _ => None,
    }
}

/// What Docker said, without the library's words around it.
pub fn reason(e: &bollard::errors::Error) -> String {
    match e {
        bollard::errors::Error::DockerResponseServerError { message, .. } => message.clone(),
        e => e.to_string(),
    }
}

/// None for "there is no such thing"; other errors stay.
pub fn found<T>(answer: Result<T, bollard::errors::Error>) -> Result<Option<T>, bollard::errors::Error> {
    match answer {
        Ok(v) => Ok(Some(v)),
        Err(e) if status(&e) == Some(404) => Ok(None),
        Err(e) => Err(e),
    }
}

/// An answer that says the thing is so already is fine.
pub fn done<T>(answer: Result<T, bollard::errors::Error>, codes: &[u16]) -> Result<(), bollard::errors::Error> {
    match answer {
        Err(e) if status(&e).is_some_and(|c| codes.contains(&c)) => Ok(()),
        answer => answer.map(drop),
    }
}

pub async fn image_exists(docker: &Docker, image: &str) -> Result<bool, bollard::errors::Error> {
    Ok(found(docker.inspect_image(image).await)?.is_some())
}

/// Name and tag of an image; a digest counts as the tag. Without either Docker would fetch every tag.
pub fn with_tag(image: &str) -> (&str, &str) {
    if let Some((name, digest)) = image.split_once('@') {
        return (name, digest);
    }
    match image.rsplit_once(':').filter(|(_, tag)| !tag.contains('/')) {
        Some(parts) => parts,
        None => (image, "latest"),
    }
}

/// Fetches an image, and again after trouble with the network. `lines` hears about each layer; not about every percent.
pub async fn pull(docker: &Docker, image: &str, login: Option<DockerCredentials>, platform: Option<&str>, lines: Option<&Sender<String>>) -> anyhow::Result<()> {
    let mut say = |line| {
        if let Some(lines) = lines {
            let _ = lines.try_send(line);
        }
    };
    retry("Pulling", &[2, 8], &mut say, || Box::pin(pull_once(docker, image, login.clone(), platform, lines))).await
}

/// The same, once: for a deployment, which tries again in its own way.
pub async fn pull_once(docker: &Docker, image: &str, login: Option<DockerCredentials>, platform: Option<&str>, lines: Option<&Sender<String>>) -> anyhow::Result<()> {
    let (name, tag) = with_tag(image);
    let options = CreateImageOptionsBuilder::default().from_image(name).tag(tag).platform(platform.unwrap_or_default()).build();
    let mut events = docker.create_image(Some(options), None, login);
    let mut seen = HashSet::new();
    while let Some(event) = events.next().await {
        let event = event.map_err(|e| anyhow::anyhow!(reason(&e)))?;
        if let Some(error) = event.error_detail.and_then(|e| e.message) {
            bail!(error);
        }
        let (Some(status), Some(lines)) = (event.status, lines) else { continue };
        if status == "Downloading" || status == "Extracting" {
            continue;
        }
        let line = event.id.map_or_else(|| status.clone(), |id| format!("{id}: {status}"));
        if seen.insert(line.clone()) {
            let _ = lines.send(line).await;
        }
    }
    Ok(())
}

/// Gives an image another name, "repository:tag".
pub async fn tag(docker: &Docker, image: &str, name: &str) -> anyhow::Result<()> {
    let (repo, tag) = with_tag(name);
    let options = TagImageOptionsBuilder::default().repo(repo).tag(tag).build();
    docker.tag_image(image, Some(options)).await.map_err(|e| anyhow::anyhow!(reason(&e)))
}

/// Takes a name from an image. The image goes with its last one, unless something uses it.
pub async fn untag(docker: &Docker, name: &str) {
    let options = RemoveImageOptionsBuilder::default().noprune(true).build();
    if let Err(e) = docker.remove_image(name, Some(options), None).await
        && status(&e) != Some(404)
    {
        tracing::debug!("The image {name} stays: {}", reason(&e));
    }
}

/// Makes sure the network every container of Serve joins is there.
pub async fn ensure_network(docker: &Docker, name: &str) -> anyhow::Result<()> {
    let named = HashMap::from([("name", vec![name])]);
    let list = docker.list_networks(Some(ListNetworksOptionsBuilder::default().filters(&named).build())).await?;
    if list.iter().any(|n| n.name.as_deref() == Some(name)) {
        return Ok(());
    }
    let labels = HashMap::from([(label::MANAGED.to_owned(), "true".to_owned())]);
    let wanted = NetworkCreateRequest { name: name.into(), driver: Some("bridge".into()), attachable: Some(true), labels: Some(labels), ..NetworkCreateRequest::default() };
    create_network(docker, wanted, free_subnet).await
}

/// Makes a network. When Docker has no range left for it, `pick` finds one beside those in use.
pub async fn create_network(docker: &Docker, wanted: NetworkCreateRequest, pick: fn(&[String]) -> Option<String>) -> anyhow::Result<()> {
    match docker.create_network(wanted.clone()).await {
        Ok(_) => Ok(()),
        Err(e) if ["address pools", "overlap"].iter().any(|w| reason(&e).to_lowercase().contains(w)) => {
            let all = docker.list_networks(None::<bollard::query_parameters::ListNetworksOptions>).await?;
            let used: Vec<String> = all.into_iter().filter_map(|n| n.ipam?.config).flatten().filter_map(|c| c.subnet).collect();
            let name = &wanted.name;
            let subnet = pick(&used).with_context(|| format!("Docker has no free address range for the {name} network. Remove unused networks with docker network prune."))?;
            let config = IpamConfig { subnet: Some(subnet), ..IpamConfig::default() };
            let ipam = Ipam { driver: Some("default".into()), config: Some(vec![config]), ..Ipam::default() };
            docker.create_network(NetworkCreateRequest { ipam: Some(ipam), ..wanted }).await?;
            Ok(())
        }
        // Another one made it at this moment.
        Err(e) => done(Err::<(), _>(e), &[409]).map_err(Into::into),
    }
}

fn first_free(used: &[String], mut all: impl Iterator<Item = String>) -> Option<String> {
    let used: Vec<ipnet::Ipv4Net> = used.iter().filter_map(|s| s.parse().ok()).collect();
    all.find(|s| s.parse::<ipnet::Ipv4Net>().is_ok_and(|s| !used.iter().any(|u| u.contains(&s.network()) || s.contains(&u.network()))))
}

/// A /26 of 10.222 for the network of the proxy and cloudflared.
pub fn tunnel_subnet(used: &[String]) -> Option<String> {
    first_free(used, (0..1024).map(|n: u32| format!("10.222.{}.{}/26", n * 64 / 256, n * 64 % 256)))
}

/// A /24 of 10.210 to 10.219 for a stack.
pub fn stack_subnet(used: &[String]) -> Option<String> {
    first_free(used, (210..220).flat_map(|a| (0..256).map(move |b| format!("10.{a}.{b}.0/24"))))
}

/// A /24 of 10.211 to 10.219 for an environment.
pub fn environment_subnet(used: &[String]) -> Option<String> {
    first_free(used, (211..220).flat_map(|a| (0..256).map(move |b| format!("10.{a}.{b}.0/24"))))
}

/// A /16 that overlaps none of these: 10.209, then 10.223 to 10.239. The others around them are for outside
/// stacks (10.210 on), tunnels (10.222) and the private network (10.240 on).
fn free_subnet(used: &[String]) -> Option<String> {
    first_free(used, std::iter::once(209).chain(223..240).map(|n| format!("10.{n}.0.0/16")))
}

/// Puts a container in a network; one that is in it already is fine.
pub async fn join(docker: &Docker, container: &str, network: &str) -> anyhow::Result<()> {
    let Some(info) = found(docker.inspect_container(container, None).await)? else { return Ok(()) };
    if info.network_settings.and_then(|n| n.networks).is_some_and(|n| n.contains_key(network)) {
        return Ok(());
    }
    let request = NetworkConnectRequest { container: container.into(), ..NetworkConnectRequest::default() };
    done(docker.connect_network(network, request).await, &[403, 404, 409]).map_err(Into::into)
}

pub fn log_config(size: &str, files: &str) -> HostConfigLogConfig {
    HostConfigLogConfig { typ: Some("json-file".into()), config: Some(HashMap::from([("max-size".to_owned(), size.to_owned()), ("max-file".to_owned(), files.to_owned())])) }
}

pub fn keep_running() -> RestartPolicy {
    RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: None }
}

pub async fn need_image(docker: &Docker, image: &str) -> anyhow::Result<()> {
    if !image_exists(docker, image).await? {
        pull(docker, image, None, None, None).await?;
    }
    Ok(())
}

/// The last lines a container wrote.
pub async fn last_lines(docker: &Docker, container: &str, count: usize) -> anyhow::Result<String> {
    let options = LogsOptionsBuilder::default().stdout(true).stderr(true).tail(&count.to_string()).build();
    let mut parts = docker.logs(container, Some(options));
    let mut text = Vec::new();
    while let Some(part) = parts.next().await {
        text.extend_from_slice(&part?.into_bytes());
    }
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Runs a container to its end and removes it: its code and all it wrote. Each line goes to `line` as it comes.
pub async fn run_once(docker: &Docker, mut body: ContainerCreateBody, mut line: impl FnMut(&str)) -> anyhow::Result<(i64, String)> {
    need_image(docker, body.image.as_deref().unwrap_or_default()).await?;
    body.labels.get_or_insert_default().insert(label::MANAGED.into(), "true".into());
    // A name: when Serve stops in the middle, the cleanup knows it.
    let name = format!("serve-once-{}", crate::common::ids::new_id());
    docker.create_container(Some(CreateContainerOptionsBuilder::default().name(&name).build()), body).await?;
    let ran = async {
        docker.start_container(&name, None).await?;
        let mut parts = docker.logs(&name, Some(LogsOptionsBuilder::default().stdout(true).stderr(true).follow(true).build()));
        let (mut text, mut open) = (Vec::new(), Vec::new());
        while let Some(part) = parts.next().await {
            let part = part?.into_bytes();
            text.extend_from_slice(&part);
            open.extend_from_slice(&part);
            while let Some(end) = open.iter().position(|b| *b == b'\n') {
                let one: Vec<u8> = open.drain(..=end).collect();
                line(String::from_utf8_lossy(&one).trim_end());
            }
        }
        if !open.is_empty() {
            line(String::from_utf8_lossy(&open).trim_end());
        }
        // Asked after its end: one that failed is no error here.
        let state = docker.inspect_container(&name, None).await?.state.unwrap_or_default();
        anyhow::Ok((state.exit_code.unwrap_or(0), String::from_utf8_lossy(&text).into_owned()))
    }
    .await;
    remove_now(docker, &name).await?;
    ran
}

/// Makes an image of a few files: each a name, its content and its mode.
pub async fn build(docker: &Docker, image: &str, kind: &str, files: &[(&str, Vec<u8>, u32)]) -> anyhow::Result<()> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data, mode) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(*mode);
        tar.append_data(&mut h, name, data.as_slice())?;
    }
    let labels = HashMap::from([(label::MANAGED, "true"), (label::KIND, kind)]);
    let options = bollard::query_parameters::BuildImageOptionsBuilder::default().t(image).labels(&labels).build();
    let mut steps = docker.build_image(options, None, Some(bollard::body_full(tar.into_inner()?.into())));
    while let Some(step) = steps.next().await {
        let step = step.map_err(|e| anyhow::anyhow!(reason(&e)))?;
        if let Some(why) = step.error_detail.and_then(|e| e.message) {
            anyhow::bail!(why);
        }
    }
    Ok(())
}

/// The containers of a service. `all`: also those that do not run.
pub async fn of_service(docker: &Docker, id: &str, all: bool) -> Result<Vec<ContainerSummary>, bollard::errors::Error> {
    let filters = HashMap::from([("label", vec![format!("{}={id}", label::SERVICE)])]);
    docker.list_containers(Some(ListContainersOptionsBuilder::default().all(all).filters(&filters).build())).await
}

/// Containers Serve made for one purpose, also those that ended.
pub async fn of_kind(docker: &Docker, kind: &str) -> Result<Vec<ContainerSummary>, bollard::errors::Error> {
    let filters = HashMap::from([("label", vec![format!("{}={kind}", label::KIND)])]);
    docker.list_containers(Some(ListContainersOptionsBuilder::default().all(true).filters(&filters).build())).await
}

/// Stops and removes a container; one that is gone is fine.
pub async fn remove_now(docker: &Docker, name: &str) -> Result<(), bollard::errors::Error> {
    let options = RemoveContainerOptionsBuilder::default().force(true).build();
    done(docker.remove_container(name, Some(options)).await, &[404, 409])
}

/// Asks this machine's Docker whether a registry takes a login. The library has no call for it.
pub async fn check_login(login: &DockerCredentials) -> anyhow::Result<()> {
    let socket = std::env::var("DOCKER_SOCKET").unwrap_or_else(|_| "/var/run/docker.sock".into());
    let stream = tokio::net::UnixStream::connect(&socket).await.with_context(|| format!("Docker does not answer at {socket}"))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let body = serde_json::json!({ "username": login.username, "password": login.password, "serveraddress": login.serveraddress }).to_string();
    let request =
        hyper::Request::post("/auth").header("host", "docker").header("content-type", "application/json").body(http_body_util::Full::new(hyper::body::Bytes::from(body)))?;
    let answer = tokio::time::timeout(std::time::Duration::from_secs(60), sender.send_request(request)).await.context("The registry did not answer in time.")??;
    let status = answer.status();
    let body = http_body_util::BodyExt::collect(answer.into_body()).await?.to_bytes();
    if status.is_success() {
        return Ok(());
    }
    let said = serde_json::from_slice::<serde_json::Value>(&body).ok().and_then(|v| v["message"].as_str().map(str::to_owned));
    bail!("The registry refused the login: {}", said.unwrap_or_else(|| format!("HTTP {}", status.as_u16())))
}

/// Runs a command in a container: its code and what it wrote.
pub async fn exec(docker: &Docker, container: &str, command: &[&str], env: &[String]) -> anyhow::Result<(i64, String)> {
    let options = CreateExecOptions {
        cmd: Some(command.iter().map(|c| (*c).to_owned()).collect()),
        env: Some(env.to_vec()),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        ..CreateExecOptions::default()
    };
    let id = docker.create_exec(container, options).await?.id;
    let StartExecResults::Attached { mut output, .. } = docker.start_exec(&id, None).await? else { bail!("The command did not start.") };
    let mut text = Vec::new();
    while let Some(part) = output.next().await {
        text.extend_from_slice(&part?.into_bytes());
    }
    // Docker may call it running for a moment after its output ended.
    for _ in 0..30 {
        let state = docker.inspect_exec(&id).await?;
        if state.running != Some(true) {
            return Ok((state.exit_code.unwrap_or(0), String::from_utf8_lossy(&text).into_owned()));
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok((0, String::from_utf8_lossy(&text).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_and_networks() {
        assert_eq!(with_tag("nginx"), ("nginx", "latest"));
        assert_eq!(with_tag("host:5000/a/b"), ("host:5000/a/b", "latest"));
        assert_eq!(with_tag("host:5000/a/b:1.2"), ("host:5000/a/b", "1.2"));
        assert_eq!(with_tag("a/b:1@sha256:00"), ("a/b:1", "sha256:00"));
        assert_eq!(free_subnet(&["10.209.4.0/24".into(), "10.223.0.0/16".into(), "fd00::/64".into()]).as_deref(), Some("10.224.0.0/16"));
        assert_eq!(free_subnet(&["10.0.0.0/8".into()]), None);
        assert_eq!(tunnel_subnet(&["10.222.0.0/25".into()]).as_deref(), Some("10.222.0.128/26"));
        assert_eq!(environment_subnet(&["10.211.0.0/16".into(), "10.212.0.0/24".into()]).as_deref(), Some("10.212.1.0/24"));
    }
}
