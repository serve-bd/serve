//! Volumes and folders that containers mount, packed and put back.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::LazyLock,
};

use anyhow::bail;
use bollard::{
    Docker,
    models::{ContainerCreateBody, ContainerSummary, HostConfig, MountPointTypeEnum},
    query_parameters::{CreateContainerOptionsBuilder, StopContainerOptionsBuilder},
};
use regex::Regex;
use serde::Serialize;

use super::{
    Journal,
    pipe::{Input, Inside, Saving},
};
use crate::{
    common::ids::new_id,
    deploy::Cancel,
    docker::{self, label},
    instance::data_dir,
    machine::{Machine, sh},
};

const HELPER: &str = "alpine:3.22.6";
const STAGING: &str = ".serve-restore";

/// A volume, or a folder of the host.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mounted {
    /// "volume" or "dir".
    pub kind: &'static str,
    pub source: String,
    pub containers: Vec<String>,
    pub destinations: Vec<String>,
}

/// A path without its dots and double slashes.
fn plain(path: &str) -> String {
    let mut parts = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => drop(parts.pop()),
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Whether a folder of the host is off limits: the system's, or Serve's own. In the service's own folder only
/// what is below the stack's folder is free (a file's `./data`): the folder itself holds its secrets.
pub fn is_blocked(path: &str, root: &str, service_id: &str, projects: &[&str]) -> bool {
    static SYSTEM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^/$|^/(var/)?run/docker\.sock$|^/(proc|sys|dev|boot|etc|root|usr|bin|sbin|lib|lib64|var/lib/docker|run)(/|$)").expect("the pattern is valid")
    });
    let path = plain(path);
    if SYSTEM.is_match(&path) {
        return true;
    }
    let root = root.trim_end_matches('/');
    if path.starts_with(&format!("{root}/services/{service_id}/")) {
        return !projects.iter().any(|p| path.strip_prefix(&format!("{}/", plain(p))).is_some_and(|rest| ![".env", ".serve-compose.yml"].contains(&rest)));
    }
    let own = data_dir().to_string_lossy().trim_end_matches('/').to_owned();
    [own.as_str(), "/data/serve", root].iter().any(|r| path == *r || path.starts_with(&format!("{r}/")))
}

/// Where each folder really is, behind links. Unknown ones are left out.
async fn real_paths(m: &Machine, dirs: &[String]) -> HashMap<String, String> {
    if dirs.is_empty() {
        return HashMap::new();
    }
    let all = dirs.iter().map(|d| sh(d)).collect::<Vec<_>>().join(" ");
    let command = format!(r#"i=0; for p in {all}; do [ -e "$p" ] && printf '%s\t%s\n' "$i" "$(readlink -f "$p")"; i=$((i+1)); done; true"#);
    let Ok(out) = m.run(&command).await else { return HashMap::new() };
    out.stdout
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, to)| to.starts_with('/'))
        .filter_map(|(i, to)| Some((dirs.get(i.parse::<usize>().ok()?)?.clone(), to.to_owned())))
        .collect()
}

fn name_of(c: &ContainerSummary) -> String {
    let named = c.labels.as_ref().and_then(|l| l.get("com.docker.compose.service")).cloned();
    named.or_else(|| c.names.as_ref()?.first().map(|n| n.trim_start_matches('/').to_owned())).unwrap_or_default()
}

/// What a container has mounted: the kind, and the volume's name or the folder.
fn mounts(c: &ContainerSummary) -> Vec<(&'static str, String, String)> {
    let some = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
    c.mounts
        .iter()
        .flatten()
        .filter_map(|m| {
            let (kind, source) = match m.typ? {
                MountPointTypeEnum::VOLUME => ("volume", some(&m.name)?),
                MountPointTypeEnum::BIND => ("dir", some(&m.source)?),
                _ => return None,
            };
            Some((kind, source, m.destination.clone().unwrap_or_default()))
        })
        .collect()
}

/// The volumes and folders the containers of a service mount, from Docker itself: whatever the file wrote.
pub async fn of_service(m: &Machine, service_id: &str) -> anyhow::Result<Vec<Mounted>> {
    let all = docker::of_service(&m.docker, service_id, true).await?;
    let projects: Vec<&str> = all.iter().filter_map(|c| c.labels.as_ref()?.get("com.docker.compose.project.working_dir")).map(String::as_str).collect();
    let mut dirs: Vec<String> = all.iter().flat_map(mounts).filter(|(kind, ..)| *kind == "dir").map(|(_, source, _)| source).collect();
    dirs.sort();
    dirs.dedup();
    let real = real_paths(m, &dirs).await;
    let root = m.dir();
    let blocked = |path: &str| is_blocked(path, &root, service_id, &projects);
    let mut out: BTreeMap<(&str, String), Mounted> = BTreeMap::new();
    for c in &all {
        let name = name_of(c);
        for (kind, source, destination) in mounts(c) {
            if kind == "dir" && (blocked(&source) || real.get(&source).is_some_and(|r| blocked(r))) {
                continue;
            }
            let one = out.entry((kind, source.clone())).or_insert_with(|| Mounted { kind, source, containers: Vec::new(), destinations: Vec::new() });
            if !one.containers.contains(&name) {
                one.containers.push(name.clone());
            }
            if !one.destinations.contains(&destination) {
                one.destinations.push(destination);
            }
        }
    }
    Ok(out.into_values().collect())
}

/// A container with the volume or folder in /mnt/data. It goes when this is dropped, and all that runs in it.
pub struct Helper {
    pub inside: Inside,
}

impl Helper {
    async fn start(d: &Docker, source: &str, read_only: bool) -> anyhow::Result<Self> {
        docker::need_image(d, HELPER).await?;
        let binds = vec![format!("{source}:/mnt/data{}", if read_only { ":ro" } else { "" })];
        Self::of(d, format!("serve-once-{}", new_id()), HELPER, binds, "none").await
    }

    /// One of any image, on a network of its own.
    pub async fn of(d: &Docker, name: String, image: &str, binds: Vec<String>, network: &str) -> anyhow::Result<Self> {
        let helper = Self { inside: Inside { docker: d.clone(), container: name.clone(), secrets: Vec::new() } };
        let labels = [(label::MANAGED, "true"), (label::KIND, "storage-backup")].map(|(k, v)| (k.to_owned(), v.to_owned()));
        let body = ContainerCreateBody {
            image: Some(image.into()),
            // It ends itself when Serve is not there any more to do so.
            entrypoint: Some(vec!["sleep".into()]),
            cmd: Some(vec!["86400".into()]),
            labels: Some(labels.into()),
            host_config: Some(HostConfig { binds: Some(binds), network_mode: Some(network.into()), init: Some(true), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        d.create_container(Some(CreateContainerOptionsBuilder::default().name(&name).build()), body).await?;
        d.start_container(&name, None).await?;
        Ok(helper)
    }

    pub async fn end(self) {
        let _ = docker::remove_now(&self.inside.docker, &self.inside.container).await;
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let Inside { docker, container, .. } = self.inside.clone();
        tokio::spawn(async move { docker::remove_now(&docker, &container).await });
    }
}

/// Packs a volume or folder into a .tar.gz.
pub async fn save(cancel: &Cancel, d: &Docker, source: &str, file: &Path) -> anyhow::Result<u64> {
    let helper = Helper::start(d, source, true).await?;
    let size = helper.inside.save(cancel, "cd /mnt && tar czf - data", file, Saving::default()).await;
    helper.end().await;
    size
}

/// Replaces what is in a volume or folder. The file is unpacked beside it first, while the app runs: a damaged
/// one fails there, and nothing is changed. Then the containers that use it stop, the files change places, and
/// the containers start again, also when that failed. `stopped` gets the containers that wait.
pub async fn restore<F: Future<Output = ()>>(
    cancel: &Cancel,
    d: &Docker,
    service_id: &str,
    (kind, source): (&str, &str),
    file: &Path,
    log: &Journal,
    stopped: impl Fn(Vec<String>) -> F,
) -> anyhow::Result<()> {
    let helper = Helper::start(d, source, false).await?;
    log.line("Unpacking the backup").await;
    let unpack = format!(
        r#"[ -d /mnt/data ] || {{ echo "This mount is a single file; download the backup and copy it by hand." >&2; exit 3; }}
cd /mnt/data && rm -rf {STAGING} && mkdir {STAGING} || exit 1
if ! tar xzf - -C {STAGING} || [ ! -d {STAGING}/data ]; then rm -rf {STAGING}; echo "The backup is damaged or incomplete. Nothing was changed." >&2; exit 4; fi"#
    );
    helper.inside.feed(cancel, &unpack, Input::File { path: file, gzip: false, filter: None }, None).await?;
    let users: Vec<(String, String)> = docker::of_service(d, service_id, false)
        .await?
        .into_iter()
        .filter(|c| mounts(c).iter().any(|(k, s, _)| *k == kind && s == source))
        .map(|c| (c.id.clone().unwrap_or_default(), name_of(&c)))
        .collect();
    stopped(users.iter().map(|(id, _)| id.clone()).collect()).await;
    for (id, name) in &users {
        log.line(&format!("Stopping {name}")).await;
        let _ = d.stop_container(id, Some(StopContainerOptionsBuilder::default().t(20).build())).await;
    }
    log.line("Replacing the files").await;
    let swap = format!(
        "cd /mnt/data && find . -mindepth 1 -maxdepth 1 ! -name {STAGING} -exec rm -rf {{}} + && find {STAGING}/data -mindepth 1 -maxdepth 1 -exec mv {{}} . \\; && rm -rf {STAGING}"
    );
    let done = helper.inside.quiet(cancel, &swap).await;
    helper.end().await;
    let mut dead = Vec::new();
    for (id, name) in &users {
        log.line(&format!("Starting {name}")).await;
        if let Err(e) = d.start_container(id, None).await {
            dead.push(format!("{name} did not start again: {}", docker::reason(&e)));
        }
    }
    stopped(Vec::new()).await;
    done?;
    if !dead.is_empty() {
        bail!(dead.join("\n"));
    }
    Ok(())
}

/// After a restore that was cut off: starts what it had stopped, when it still is.
pub async fn start_again(d: &Docker, ids: &[String]) {
    for id in ids {
        let running = d.inspect_container(id, None).await.ok().and_then(|i| i.state?.running);
        if running == Some(false) {
            let _ = d.start_container(id, None).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// What the Node version of Serve made from the same input.
    #[test]
    fn folders_off_limits_as_with_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/sql-filter.json")).unwrap();
        for c in cases.iter().filter(|c| c["kind"] == "path") {
            let path = c["path"].as_str().unwrap();
            assert_eq!(is_blocked(path, "/srv/serve", "s1", &["/srv/serve/services/s1/repo"]), c["blocked"] == true, "{path}");
        }
    }
}
