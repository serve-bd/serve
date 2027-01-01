//! Volumes and files of a service's containers.

use std::path::Path;

use anyhow::bail;
use bollard::{
    Docker,
    models::{ContainerCreateBody, ContainerSummary, HostConfig},
};
use serde_json::{Value, json};
use std::collections::HashMap;

use super::log::Log;
use crate::{docker, machine::Machine};

const HELPER: &str = "alpine:3.22.6";
/// Always left free on this server's disk.
const RESERVE: u64 = 256 * 1024 * 1024;

fn free_bytes(dir: &Path) -> Option<u64> {
    fs4::available_space(dir).ok()
}

/// Whether so many more bytes fit on the disk of a folder.
pub fn has_room(dir: &Path, need: u64) -> bool {
    free_bytes(dir).is_none_or(|free| free >= need.saturating_add(RESERVE))
}

/// Why an upload of this size is refused, or None.
pub fn no_room(dir: &Path, need: u64) -> Option<String> {
    let free = free_bytes(dir).filter(|_| !has_room(dir, need))?;
    let size = |n| super::size(n).replacen(".0 ", " ", 1);
    let upload = if need > 0 { format!(", the upload is {}", size(need)) } else { String::new() };
    Some(format!("Not enough disk space on the Serve server: {} free{upload} and {} must stay free.", size(free), size(RESERVE)))
}

/// What Docker calls a volume of a service.
pub fn name(slug: &str, source: &str) -> String {
    format!("serve-{slug}-{source}").to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '-' }).collect()
}

/// Where the content of a mounted file is on the server.
pub fn file_path(service_dir: &str, source: &str) -> String {
    let safe: String = source.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '_' }).collect();
    let rest = safe.trim_start_matches('.');
    let safe = if rest.len() < safe.len() { format!("_{rest}") } else { safe };
    let safe: String = safe.chars().take(120).collect();
    format!("{service_dir}/files/{}", if safe.is_empty() { "file" } else { &safe })
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

pub fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], Vec::as_slice)
}

/// Docker's words for the mounts of a service.
pub fn binds(slug: &str, volumes: &[Value], service_dir: &str) -> Vec<String> {
    let of = |v: &Value| {
        let source = match text(v, "kind") {
            "bind" => text(v, "source").to_owned(),
            "file" => file_path(service_dir, text(v, "source")),
            _ if v["external"] == true => text(v, "source").to_owned(),
            _ => name(slug, text(v, "source")),
        };
        format!("{source}:{}{}", text(v, "mountPath"), if v["readOnly"] == true { ":ro" } else { "" })
    };
    volumes.iter().map(of).collect()
}

/// Writes mounted files and makes folders that are not there yet, right before containers start.
pub async fn prepare(m: &Machine, service_id: &str, volumes: &[Value], log: &Log) -> anyhow::Result<()> {
    let dir = m.path(&format!("services/{service_id}"));
    for v in volumes {
        let source = text(v, "source");
        match text(v, "kind") {
            "file" => {
                if m.write(&file_path(&dir, source), text(v, "content"), None).await? {
                    log.line(format!("Wrote {}", text(v, "mountPath")));
                }
            }
            "bind" if v["create"] == true && v["hostType"] != "file" && !m.exists(source).await? => {
                m.make_dir(source).await?;
                log.line(format!("Created {source}"));
            }
            _ => {}
        }
    }
    Ok(())
}

/* Images that keep data in a VOLUME: without a mount every deploy would start with an empty one */

fn trim(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    if t.is_empty() { p } else { t }
}

/// The paths an image declares with VOLUME.
pub async fn declared(d: &Docker, image: &str) -> anyhow::Result<Vec<String>> {
    let config = docker::found(d.inspect_image(image).await)?.and_then(|i| i.config);
    Ok(config.and_then(|c| c.volumes).unwrap_or_default().iter().map(|v| trim(v).to_owned()).collect())
}

/// Whether one path is the other or holds it.
fn overlaps(a: &str, b: &str) -> bool {
    let (a, b) = (trim(a), trim(b));
    let holds = |x: &str, y: &str| y.strip_prefix(x).is_some_and(|rest| rest.starts_with('/'));
    a == b || a == "/" || b == "/" || holds(a, b) || holds(b, a)
}

/// Mounts where the app keeps its state: two copies must not use them at once.
pub fn stateful(declared: &[String], volumes: &[Value]) -> Vec<Value> {
    volumes.iter().filter(|v| v["kind"] != "file" && declared.iter().any(|p| overlaps(p, text(v, "mountPath")))).cloned().collect()
}

/// A volume for every declared path no mount covers, named after its last part.
pub fn missing(declared: &[String], volumes: &[Value]) -> Vec<Value> {
    let mut used: Vec<String> = volumes.iter().filter(|v| v["kind"] == "volume").map(|v| text(v, "source").to_owned()).collect();
    let mut paths: Vec<&str> = declared.iter().map(|p| trim(p)).filter(|p| !volumes.iter().any(|v| overlaps(p, text(v, "mountPath")))).collect();
    paths.sort_unstable();
    paths.dedup();
    let mut out = Vec::new();
    for path in paths {
        let last = path.rsplit('/').next().unwrap_or_default().to_lowercase();
        let safe: String = last.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '-' }).collect();
        let base = safe.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let base = if base.is_empty() { "data" } else { base };
        let source = std::iter::once(base.to_owned()).chain((2..).map(|i| format!("{base}-{i}"))).find(|n| !used.contains(n)).unwrap_or_default();
        used.push(source.clone());
        out.push(json!({ "kind": "volume", "source": source, "mountPath": path }));
    }
    out
}

/// Copies one volume (or folder) over another, in a container without a network.
pub async fn copy(d: &Docker, service_id: &str, from: &str, to: &str) -> anyhow::Result<()> {
    let labels = HashMap::from([(docker::label::SERVICE.to_owned(), service_id.to_owned()), (docker::label::KIND.to_owned(), "volume-copy".to_owned())]);
    let body = ContainerCreateBody {
        image: Some(HELPER.into()),
        cmd: Some(["sh", "-c", "find /to -mindepth 1 -delete && cp -a /from/. /to/"].map(str::to_owned).into()),
        labels: Some(labels),
        host_config: Some(HostConfig { binds: Some(vec![format!("{from}:/from:ro"), format!("{to}:/to")]), network_mode: Some("none".into()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let (code, said) = docker::run_once(d, body, |_| {}).await?;
    if code != 0 {
        bail!("Copying {from} into {to} failed (exit code {code}): {}", said.trim());
    }
    Ok(())
}

/// A container of the version before may have kept a path in a volume without a name, from before Serve
/// mounted it. Its data goes into the named one; the old volume stays. That version has to be stopped.
pub async fn keep_nameless(d: &Docker, slug: &str, service_id: &str, volumes: &[Value], before: &ContainerSummary, log: &Log) -> anyhow::Result<()> {
    let Some(info) = docker::found(d.inspect_container(before.id.as_deref().unwrap_or_default(), None).await)? else { return Ok(()) };
    let mounts = info.mounts.unwrap_or_default();
    for v in volumes.iter().filter(|v| v["kind"] == "volume") {
        let (path, target) = (text(v, "mountPath"), name(slug, text(v, "source")));
        let is_nameless = |n: &str| n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit()) && n != target;
        let old = mounts.iter().filter(|m| m.destination.as_deref().is_some_and(|d| trim(d) == trim(path))).filter_map(|m| m.name.as_deref()).find(|n| is_nameless(n));
        if let Some(old) = old {
            log.line(format!("Copying the data in {path} from the previous version's anonymous volume into volume {target}"));
            copy(d, service_id, old, &target).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts() {
        let volumes = [
            json!({ "kind": "volume", "source": "Data dir", "mountPath": "/data" }),
            json!({ "kind": "volume", "source": "old", "mountPath": "/old", "external": true }),
            json!({ "kind": "bind", "source": "/srv", "mountPath": "/srv", "readOnly": true }),
            json!({ "kind": "file", "source": "../a b.conf", "mountPath": "/etc/a.conf" }),
        ];
        assert_eq!(binds("web", &volumes, "/s"), ["serve-web-data-dir:/data", "old:/old", "/srv:/srv:ro", "/s/files/__a_b.conf:/etc/a.conf"]);
        let paths = ["/data/db/", "/var/lib/x", "/var/lib/y/x", "/var/lib/x/"].map(str::to_owned);
        assert_eq!(missing(&paths, &volumes).iter().map(|v| format!("{} {}", text(v, "source"), text(v, "mountPath"))).collect::<Vec<_>>(), ["x /var/lib/x", "x-2 /var/lib/y/x"]);
        assert_eq!(stateful(&paths, &volumes).len(), 1);
        assert!(overlaps("/a", "/a/b") && !overlaps("/a", "/ab"));
    }
}
