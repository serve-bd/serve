//! Ports of the machine in files an admin added. In the proxy's container 127.0.0.1 is the container itself, so
//! `proxy_pass http://127.0.0.1:3000` would reach nothing. It is made to reach the machine without a change to the
//! file:
//!
//! proxy → its own 127.0.0.1:3000 (a companion in the proxy's network) → relay (on the machine's network,
//! listening on Docker's bridge only, for the proxy only) → the machine's 127.0.0.1:3000

use std::{
    collections::{BTreeSet, HashSet},
    net::Ipv4Addr,
    sync::LazyLock,
};

use regex::Regex;
use serde_json::Value;

use super::{Kind, State, apply::small_nginx, nginx::PROXY_PROTOCOL_PORTS, render};
use crate::{docker, machine::Machine};

const FIRST: u16 = 61_000;
pub const MOST: usize = 200;

/// The files' lines without their comments.
fn lines(files: &Value) -> impl Iterator<Item = &str> {
    files.as_array().into_iter().flatten().filter_map(|f| f["content"].as_str()).flat_map(str::lines).map(|l| l.split('#').next().unwrap_or_default())
}

/// The ports of the machine these files name, without those the proxy listens on itself: there 127.0.0.1 goes
/// on meaning the proxy.
pub fn ports(kind: Kind, files: &Value, proxy_protocol: bool) -> Vec<u16> {
    static LOOPBACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^\w.-])(?:127\.0\.0\.1|localhost):(\d{1,5})\b").expect("the pattern is valid"));
    static LISTEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[{;\s])listen\s+(?:\[[^\]]*\]:|[\w.-]+:)?(\d{1,5})\b").expect("the pattern is valid"));
    let mut own: HashSet<u16> = [80, 443].into();
    let found = |pattern: &Regex, line: &str| pattern.captures_iter(line).filter_map(|c| c[1].parse::<u16>().ok()).collect::<Vec<_>>();
    match kind {
        Kind::Nginx => {
            if proxy_protocol {
                own.extend([PROXY_PROTOCOL_PORTS.0, PROXY_PROTOCOL_PORTS.1]);
            }
            own.extend(lines(files).flat_map(|l| found(&LISTEN, l)));
        }
        Kind::Caddy => {
            own.insert(2019);
        }
        _ => {
            own.insert(8080);
        }
    }
    let named: BTreeSet<u16> = lines(files).flat_map(|l| found(&LOOPBACK, l)).filter(|p| *p > 0 && !own.contains(p)).collect();
    named.into_iter().collect()
}

fn streams(servers: &[String]) -> String {
    format!(
        "# Managed by Serve. Changes will be overwritten.
worker_processes 1;
worker_rlimit_nofile 65536;
error_log /dev/stderr warn;
pid /tmp/serve-host-ports.pid;
events {{
    worker_connections 8192;
}}
stream {{
{}
}}
",
        servers.join("\n")
    )
}

fn pair(ports: &[u16]) -> impl Iterator<Item = (u16, u16)> {
    ports.iter().copied().zip(FIRST..)
}

fn companion_settings(bridge: Ipv4Addr, ports: &[u16]) -> String {
    streams(&pair(ports).map(|(port, relay)| format!("    server {{\n        listen 127.0.0.1:{port};\n        proxy_pass {bridge}:{relay};\n    }}")).collect::<Vec<_>>())
}

fn relay_settings(bridge: Ipv4Addr, ports: &[u16], allowed: &[String]) -> String {
    let allow: String = allowed.iter().map(|a| format!("        allow {a};\n")).collect();
    let server = |(port, relay): (u16, u16)| format!("    server {{\n        listen {bridge}:{relay};\n{allow}        deny all;\n        proxy_pass 127.0.0.1:{port};\n    }}");
    streams(&pair(ports).map(server).collect::<Vec<_>>())
}

fn names(m: &Machine) -> (String, String) {
    (format!("{}-host-relay", m.proxy_container()), format!("{}-host-ports", m.proxy_container()))
}

pub async fn remove(m: &Machine) -> anyhow::Result<()> {
    let (relay, companion) = names(m);
    for name in [companion, relay] {
        docker::remove_now(&m.docker, &name).await?;
    }
    Ok(())
}

async fn start(m: &Machine, name: &str, file: &str, network: &str, kind: &str) -> anyhow::Result<()> {
    docker::remove_now(&m.docker, name).await?;
    let command = ["nginx", "-c", &format!("/etc/serve-relay/{file}"), "-g", "daemon off;"].map(str::to_owned).into();
    small_nginx(m, name, kind, network, vec![format!("{}:/etc/serve-relay:ro", m.path("proxy/host-relay"))], Some(command)).await
}

/// Both containers as they should be, once the proxy runs: the relay lets in only its addresses, and the
/// companion lives in its network, which is another one after each start.
pub async fn sync(m: &Machine, s: &State) -> anyhow::Result<()> {
    let mut ports = ports(s.kind, &s.config[s.kind.id()]["files"], s.visitor.uses_proxy_protocol());
    ports.truncate(MOST);
    let Some(proxy) = render::container(m).await?.filter(|p| !ports.is_empty() && p.state.as_ref().and_then(|s| s.running) == Some(true)) else {
        return remove(m).await;
    };
    let config = |info: Option<bollard::models::NetworkInspect>| info.and_then(|i| i.ipam?.config).unwrap_or_default();
    // Where host.docker.internal leads to.
    let bridge = config(docker::found(m.docker.inspect_network("bridge", None).await)?).into_iter().find_map(|c| c.gateway?.parse::<Ipv4Addr>().ok());
    let bridge = bridge.unwrap_or(Ipv4Addr::new(172, 17, 0, 1));
    let subnet = config(docker::found(m.docker.inspect_network(&m.network(), None).await)?).into_iter().find_map(|c| c.subnet.filter(|s| s.parse::<ipnet::Ipv4Net>().is_ok()));
    let addresses = proxy.network_settings.and_then(|n| n.networks).unwrap_or_default().into_values().filter_map(|n| n.ip_address.filter(|ip| ip.parse::<Ipv4Addr>().is_ok()));
    let allowed: Vec<String> = addresses.chain(subnet).collect::<BTreeSet<_>>().into_iter().collect();

    let dir = m.path("proxy/host-relay");
    let relay_changed = m.write(&format!("{dir}/relay.conf"), relay_settings(bridge, &ports, &allowed), None).await?;
    let companion_changed = m.write(&format!("{dir}/ports.conf"), companion_settings(bridge, &ports), None).await?;
    let (relay, companion) = names(m);
    let runs = |i: &bollard::models::ContainerInspectResponse| i.state.as_ref().and_then(|s| s.running) == Some(true);
    let reload = async |name: &str, file: &str| docker::exec(&m.docker, name, &["nginx", "-c", &format!("/etc/serve-relay/{file}"), "-s", "reload"], &[]).await.map(drop);
    if docker::found(m.docker.inspect_container(&relay, None).await)?.is_some_and(|i| runs(&i)) {
        if relay_changed {
            reload(&relay, "relay.conf").await?;
        }
    } else {
        start(m, &relay, "relay.conf", "host", "proxy-relay").await?;
    }
    let network = format!("container:{}", proxy.id.unwrap_or_default());
    let began = |s: Option<bollard::models::ContainerState>| s.and_then(|s| s.started_at);
    let proxy_began = began(proxy.state);
    let current = docker::found(m.docker.inspect_container(&companion, None).await)?
        .is_some_and(|i| runs(&i) && i.host_config.as_ref().and_then(|h| h.network_mode.as_ref()) == Some(&network) && began(i.state) >= proxy_began);
    if !current {
        start(m, &companion, "ports.conf", &network, "proxy-host-ports").await?;
    } else if companion_changed {
        reload(&companion, "ports.conf").await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn ports_in_files() {
        let files =
            json!([{ "content": "proxy_pass http://127.0.0.1:3000; # 127.0.0.1:9\nlisten 8443 ssl;\nx localhost:8443 a.localhost:7 127.0.0.1:81 http://localhost:5000/\n" }]);
        assert_eq!(ports(Kind::Nginx, &files, true), [3000, 5000]);
        assert_eq!(ports(Kind::Nginx, &files, false), [81, 3000, 5000]);
        assert_eq!(ports(Kind::Caddy, &files, false), [81, 3000, 5000, 8443]);
        let s = relay_settings(Ipv4Addr::new(172, 17, 0, 1), &[3000, 5000], &["1.2.3.4".into()]);
        assert!(s.contains("listen 172.17.0.1:61001;\n        allow 1.2.3.4;\n        deny all;\n        proxy_pass 127.0.0.1:5000;"));
        assert!(relay_settings(Ipv4Addr::LOCALHOST, &[1], &[]).contains("61000;\n        deny all;"));
    }
}
