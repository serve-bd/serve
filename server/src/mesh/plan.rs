//! Which addresses the private network has and what each server's agent does. 10.240.0.0/16 holds one address per
//! service, kept for good; 10.241.N.0/24 belongs to server N:.1 is the server, the rest are the environments whose
//! containers reach other servers.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use crate::{common::crypto::sha256_hex, docker::networks::name_of};

const MTU: u32 = 1420;
/// WireGuard inside Tailscale.
const TAILNET_MTU: u32 = 1200;

#[derive(Debug, Clone, Default)]
pub struct Server {
    pub id: String,
    pub index: i32,
    /// Its public address; None: others cannot connect to it.
    pub endpoint: Option<String>,
    pub port: u16,
    pub public_key: String,
    pub networks: Vec<String>,
    /// Its address in a tailnet: two servers without a public address meet there.
    pub tailnet: Option<String>,
}

pub fn server_address(index: i32) -> String {
    format!("10.241.{index}.1")
}

/// "host:port", with brackets around IPv6.
pub fn endpoint(host: &str, port: u16) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// Two servers that share a network and can connect.
pub fn linked(a: &Server, b: &Server) -> bool {
    a.id != b.id && (a.endpoint.is_some() || b.endpoint.is_some() || (a.tailnet.is_some() && b.tailnet.is_some())) && a.networks.iter().any(|n| b.networks.contains(n))
}

/// Where one sends to another; None: the other connects in.
pub fn peer_endpoint<'a>(own: &Server, peer: &'a Server) -> Option<&'a str> {
    peer.endpoint.as_deref().or_else(|| peer.tailnet.as_deref().filter(|_| own.endpoint.is_none() && own.tailnet.is_some()))
}

fn through_tailnet(a: &Server, b: &Server) -> bool {
    a.endpoint.is_none() && b.endpoint.is_none() && a.tailnet.is_some() && b.tailnet.is_some()
}

/// A service, or the pooler or a replica of a database: each has an address of its own.
#[derive(Debug, Clone, Default)]
pub struct Service {
    pub id: String,
    pub environment_id: String,
    /// The only server that offers it to others.
    pub server_id: String,
    /// Where an app's other copies run.
    pub extra_server_ids: Vec<String>,
    pub kind: String,
    /// The names it answers to; for a stack, of each of its services.
    pub aliases: Vec<String>,
    /// Services of a stack that is not isolated, with their names.
    pub parts: Vec<(String, String)>,
    pub subnet: Option<String>,
    pub deployment_id: Option<String>,
    pub replicas: usize,
    /// Its own server spreads visitors over the replicas on the others.
    pub balance: bool,
    /// Extra servers that run the current deployment already.
    pub switched: Vec<String>,
    /// The containers that answer for it, when not all of the service's.
    pub container_kind: Option<String>,
    /// The service whose containers these are, when it is not one itself.
    pub of: Option<String>,
    /// Services it uses. None: maybe any.
    pub uses: Option<BTreeSet<String>>,
}

impl Service {
    fn placements(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.server_id).chain(&self.extra_server_ids)
    }

    pub fn service_id(&self) -> &str {
        self.of.as_deref().unwrap_or(&self.id)
    }

    /// The key of each of its addresses, with the names that lead there.
    pub fn keys(&self) -> Vec<(String, Option<&str>, Vec<String>)> {
        if self.kind == "compose" {
            return self.parts.iter().map(|(part, alias)| (format!("svc:{}:{part}", self.id), Some(part.as_str()), vec![alias.clone()])).collect();
        }
        vec![(format!("svc:{}", self.id), None, self.aliases.clone())]
    }

    fn copy_key(&self, server: &str, slot: usize) -> String {
        format!("lb:{}:{server}:{slot}", self.id)
    }
}

#[derive(Debug, Clone, PartialEq, FromRow)]
pub struct Address {
    pub id: String,
    pub server_id: String,
    pub key: String,
    pub ip: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Need {
    pub server_id: String,
    pub key: String,
    pub service_id: Option<String>,
    pub environment_id: Option<String>,
}

/// The addresses the network needs: an environment takes part on each of its servers that is linked to another
/// one of its servers.
pub fn needed(servers: &[Server], services: &[Service]) -> Vec<Need> {
    let server = |id: &str| servers.iter().find(|s| s.id == id);
    let mut environments: BTreeMap<&str, Vec<&Service>> = BTreeMap::new();
    for s in services {
        environments.entry(&s.environment_id).or_default().push(s);
    }
    let mut out = Vec::new();
    for (environment, list) in environments {
        let ids: BTreeSet<&String> = list.iter().flat_map(|s| s.placements()).collect();
        let at: Vec<&Server> = ids.iter().filter_map(|id| server(id)).collect();
        let taking: Vec<&str> = at.iter().filter(|a| at.iter().any(|b| linked(a, b))).map(|s| s.id.as_str()).collect();
        for id in &taking {
            out.push(Need { server_id: (*id).into(), key: format!("env:{environment}"), service_id: None, environment_id: Some(environment.into()) });
        }
        for s in list.iter().filter(|s| taking.contains(&s.server_id.as_str())) {
            let need = |server: &str, key| Need { server_id: server.into(), key, service_id: Some(s.service_id().into()), environment_id: None };
            out.extend(s.keys().into_iter().map(|(key, ..)| need(&s.server_id, key)));
            for x in s.extra_server_ids.iter().filter(|x| s.balance && taking.contains(&x.as_str())) {
                if server(&s.server_id).zip(server(x)).is_some_and(|(a, b)| linked(a, b)) {
                    // One per replica: a proxy keeps its connections, and a shared address would lead to one container.
                    out.extend((1..=s.replicas).map(|slot| need(x, s.copy_key(x, slot))));
                }
            }
        }
    }
    out
}

/// A copy's address: (service, server, replica).
pub fn parse_copy(key: &str) -> Option<(&str, &str, usize)> {
    let mut parts = key.strip_prefix("lb:")?.split(':');
    Some((parts.next()?, parts.next()?, parts.next()?.parse().ok().filter(|n| *n > 0)?))
}

/// Addresses to forget, and those that follow their service to another server. The rest stays for good.
pub fn changes<'a>(addresses: &'a [Address], services: &[Service]) -> (Vec<&'a Address>, Vec<(&'a Address, String)>) {
    let find = |id: &str| services.iter().find(|s| s.id == id);
    let (mut gone, mut moved) = (Vec::new(), Vec::new());
    for a in addresses {
        if a.key.starts_with("lb:") {
            let fits = parse_copy(&a.key).is_some_and(|(id, server, slot)| {
                server == a.server_id && find(id).is_some_and(|s| s.kind == "app" && s.balance && s.extra_server_ids.iter().any(|x| x == server) && slot <= s.replicas)
            });
            if !fits {
                gone.push(a);
            }
        } else if let Some(rest) = a.key.strip_prefix("svc:") {
            let (id, part) = rest.split_once(':').map_or((rest, None), |(id, part)| (id, Some(part)));
            // An isolated stack keeps its addresses: it may join again.
            match find(id).filter(|s| if s.kind == "compose" { part.is_some_and(|p| s.parts.iter().any(|(n, _)| n == p)) } else { part.is_none() }) {
                None => gone.push(a),
                Some(s) if s.server_id != a.server_id => moved.push((a, s.server_id.clone())),
                Some(_) => {}
            }
        }
    }
    (gone, moved)
}

/// The first free address: services from one pool, environments from their server's own.
pub fn allocate(index: i32, for_environment: bool, taken: &HashSet<String>) -> Option<String> {
    let free = |ip: &String| !taken.contains(ip);
    if for_environment {
        return (2..=254).map(|n| format!("10.241.{index}.{n}")).find(free);
    }
    (1..=255).flat_map(|a| (1..=254).map(move |b| format!("10.240.{a}.{b}"))).find(free)
}

#[derive(Debug, Clone, Serialize)]
pub struct Import {
    /// The link container that answers to these names.
    pub name: String,
    pub ip: String,
    pub network: String,
    pub aliases: Vec<String>,
}

pub struct Config {
    pub hash: String,
    /// What the agent reads.
    pub file: Value,
    pub imports: Vec<Import>,
}

/// Numbers in an address in their order: 10.240.1.9 before 10.240.1.10.
fn by_number(ip: &str) -> Vec<u32> {
    ip.split('.').filter_map(|p| p.parse().ok()).collect()
}

/// What one server's agent does.
pub fn config(own: &Server, private_key: &str, servers: &[Server], services: &[Service], addresses: &[Address], needs: &[Need]) -> Config {
    let wanted: HashSet<(&str, &str)> = needs.iter().map(|n| (n.server_id.as_str(), n.key.as_str())).collect();
    let mut live: Vec<&Address> = addresses.iter().filter(|a| wanted.contains(&(a.server_id.as_str(), a.key.as_str()))).collect();
    live.sort_by(|a, b| a.key.cmp(&b.key));
    let find: HashMap<&str, &Service> = services.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut peers: Vec<&Server> = servers.iter().filter(|s| linked(own, s)).collect();
    peers.sort_by_key(|s| s.index);
    let near = |id: &str| peers.iter().any(|p| p.id == id);
    let (mut exposures, mut sources) = (Vec::new(), Vec::new());
    let mut held: Vec<&str> = Vec::new();
    for a in live.iter().filter(|a| a.server_id == own.id) {
        if let Some(environment) = a.key.strip_prefix("env:") {
            let mut subnets: Vec<&str> = services
                .iter()
                .filter(|s| s.environment_id == environment && s.kind == "compose" && s.server_id == own.id && !s.parts.is_empty())
                .filter_map(|s| s.subnet.as_deref())
                .collect();
            subnets.sort_unstable();
            sources.push(json!({ "ip": a.ip, "networks": [name_of(environment)], "subnets": subnets }));
            held.push(&a.ip);
            continue;
        }
        let copy = parse_copy(&a.key);
        let (id, part) = match copy {
            Some((id, ..)) => (id, None),
            None => a.key.strip_prefix("svc:").map_or(("", None), |r| r.split_once(':').map_or((r, None), |(id, part)| (id, Some(part)))),
        };
        let Some(s) = find.get(id) else { continue };
        let key = format!("env:{}", s.environment_id);
        let mut allow: Vec<&str> = live.iter().filter(|x| near(&x.server_id) && x.key == key).map(|x| x.ip.as_str()).collect();
        allow.sort_unstable();
        let mut e = json!({
            "ip": a.ip, "service": s.service_id(), "kind": s.container_kind, "compose": part,
            "deployment": s.deployment_id.as_ref().filter(|_| s.kind == "app"), "network": name_of(&s.environment_id), "allow": allow,
        });
        if let Some((.., slot)) = copy {
            e["slot"] = json!(slot);
            // An extra server that has not switched keeps its old version behind the address.
            e[if s.switched.contains(&own.id) { "prefer" } else { "avoid" }] = json!(true);
        }
        exposures.push(e);
        held.push(&a.ip);
    }
    held.sort_unstable();
    let mine: HashSet<&str> = live.iter().filter(|a| a.server_id == own.id).filter_map(|a| a.key.strip_prefix("env:")).collect();
    let routed = |server: &str| {
        let environment = |key: &str| {
            let id = key.strip_prefix("svc:").or_else(|| key.strip_prefix("lb:"))?.split(':').next()?;
            find.get(id).map(|s| s.environment_id.as_str())
        };
        let mut out: Vec<&str> = live.iter().filter(|a| a.server_id == server && environment(&a.key).is_some_and(|e| mine.contains(e))).map(|a| a.ip.as_str()).collect();
        out.sort_by_key(|ip| by_number(ip));
        out.into_iter().map(|ip| format!("{ip}/32")).collect::<Vec<_>>()
    };
    let list: Vec<Value> = peers
        .iter()
        .map(|p| {
            let mut allowed = vec![format!("10.241.{}.0/24", p.index)];
            allowed.extend(routed(&p.id));
            json!({ "serverId": p.id, "publicKey": p.public_key, "endpoint": peer_endpoint(own, p).map(|h| endpoint(h, p.port)), "allowedIps": allowed })
        })
        .collect();
    let imports = imports(&own.id, &near, services, &live, &mine);
    let mut file = json!({
        "privateKey": private_key,
        "listenPort": own.port,
        "address": server_address(own.index),
        "mtu": if peers.iter().any(|p| through_tailnet(own, p)) { TAILNET_MTU } else { MTU },
        "routes": ["10.240.0.0/15"],
        "peers": list,
        "localAddresses": held,
        "exposures": exposures,
        "sources": sources,
        "imports": imports,
    });
    let hash = sha256_hex(&file.to_string())[..16].to_owned();
    file["hash"] = json!(hash);
    Config { hash, file, imports }
}

/// Services of this server's environments that run on other servers: a link container there answers to their
/// names. And, for an app this server spreads visitors for, one for each of its copies.
fn imports(own: &str, near: &impl Fn(&str) -> bool, services: &[Service], live: &[&Address], mine: &HashSet<&str>) -> Vec<Import> {
    let ip_of = |server: &str, key: &str| live.iter().find(|a| a.server_id == server && a.key == key).map(|a| a.ip.clone());
    let import = |ip: String, s: &Service, aliases| Import { name: format!("serve-link-{}", ip.replace('.', "-")), ip, network: name_of(&s.environment_id), aliases };
    let is_used = |p: &Service| {
        let used = |c: &Service| c.uses.as_ref().is_none_or(|u| u.contains(p.service_id()));
        services.iter().any(|c| c.environment_id == p.environment_id && c.placements().any(|x| x == own) && used(c))
    };
    let mut out = Vec::new();
    for s in services.iter().filter(|s| mine.contains(s.environment_id.as_str())) {
        if !s.placements().any(|x| x == own) && near(&s.server_id) && is_used(s) {
            out.extend(s.keys().into_iter().filter_map(|(key, _, aliases)| Some(import(ip_of(&s.server_id, &key)?, s, aliases))));
        }
        if s.kind == "app" && s.balance && s.server_id == own {
            for x in s.extra_server_ids.iter().filter(|x| near(x)) {
                out.extend((1..=s.replicas).filter_map(|slot| Some(import(ip_of(x, &s.copy_key(x, slot))?, s, Vec::new()))));
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// What the running containers may use. They keep the variables they started with, so a use leaves only when a
/// deployment that went live without it is the current one.
pub fn sticky(stored: Option<&Value>, pending: Option<&Value>, now: &BTreeSet<String>, current: Option<&str>) -> Value {
    let ids = |v: &Value| v["ids"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(str::to_owned)).collect::<BTreeSet<_>>();
    let of_current = |v: &&Value| v["deploymentId"].as_str() == current;
    let before = match stored {
        None => BTreeSet::new(),
        Some(s) if of_current(&s) => ids(s),
        Some(s) => ids(pending.filter(of_current).unwrap_or(s)),
    };
    json!({ "deploymentId": current, "ids": before.union(now).collect::<Vec<_>>() })
}

/// Whether a text names a host: not as a part of a longer name (db in db-2 or mydb).
pub fn names_host(text: &str, names: &[String]) -> bool {
    let text = text.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    names.iter().map(|n| n.to_lowercase()).any(|n| text.match_indices(&n).any(|(i, _)| !word(text[..i].chars().next_back()) && !word(text[i + n.len()..].chars().next())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(id: &str, index: i32, public: bool) -> Server {
        Server { id: id.into(), index, endpoint: public.then(|| format!("{id}.example.com")), port: 51820, public_key: format!("k{id}"), networks: vec!["n".into()], tailnet: None }
    }

    fn service(id: &str, server: &str, kind: &str) -> Service {
        Service { id: id.into(), environment_id: "e".into(), server_id: server.into(), kind: kind.into(), aliases: vec![id.into()], replicas: 1, ..Service::default() }
    }

    #[test]
    fn addresses_of_two_servers() {
        let servers = [server("a", 1, true), server("b", 2, false)];
        let mut web = service("web", "a", "app");
        (web.extra_server_ids, web.balance, web.replicas, web.switched) = (vec!["b".into()], true, 2, vec!["b".into()]);
        web.uses = Some(BTreeSet::new());
        let services = [web, service("db", "b", "database"), Service { environment_id: "other".into(), ..service("x", "a", "app") }];
        let needs = needed(&servers, &services);
        let keys: Vec<String> = needs.iter().map(|n| format!("{} {}", n.server_id, n.key)).collect();
        assert_eq!(keys, ["a env:e", "b env:e", "a svc:web", "b lb:web:b:1", "b lb:web:b:2", "b svc:db"]);
        let mut taken = HashSet::new();
        let addresses: Vec<Address> = needs
            .iter()
            .map(|n| {
                let ip = allocate(if n.server_id == "a" { 1 } else { 2 }, n.key.starts_with("env:"), &taken).unwrap();
                taken.insert(ip.clone());
                Address { id: n.key.clone(), server_id: n.server_id.clone(), key: n.key.clone(), ip }
            })
            .collect();
        let a = config(&servers[0], "p", &servers, &services, &addresses, &needs);
        // The app runs on b too, so a reaches its copies there. Nothing on a uses the database.
        assert_eq!(a.imports.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["serve-link-10-240-1-2", "serve-link-10-240-1-3"]);
        assert_eq!(
            a.file["peers"],
            json!([{ "serverId": "b", "publicKey": "kb", "endpoint": null, "allowedIps": ["10.241.2.0/24", "10.240.1.2/32", "10.240.1.3/32", "10.240.1.4/32"] }])
        );
        assert_eq!(a.file["exposures"][0]["allow"], json!(["10.241.2.2"]));
        let b = config(&servers[1], "p", &servers, &services, &addresses, &needs);
        assert_eq!((&b.file["exposures"][0]["slot"], &b.file["exposures"][0]["prefer"], &b.file["peers"][0]["endpoint"]), (&json!(1), &json!(true), &json!("a.example.com:51820")));
        // Two without a public address do not meet.
        assert!(!linked(&server("b", 2, false), &server("c", 3, false)));
        let moved = [Service { server_id: "a".into(), ..service("db", "a", "database") }];
        let (gone, went) = changes(&addresses, &moved);
        assert_eq!((gone.len(), went.len()), (3, 1));
    }

    #[test]
    fn uses_stay_while_containers_run() {
        let now = BTreeSet::from(["b".to_owned()]);
        let get = |stored: Value, pending: Value, current| sticky(Some(&stored), Some(&pending), &now, Some(current))["ids"].clone();
        assert_eq!(get(json!({ "deploymentId": "1", "ids": ["a"] }), json!({}), "1"), json!(["a", "b"]));
        assert_eq!(get(json!({ "deploymentId": "1", "ids": ["a"] }), json!({ "deploymentId": "2", "ids": ["c"] }), "2"), json!(["b", "c"]));
        assert_eq!(get(json!({ "deploymentId": "1", "ids": ["a"] }), json!({ "deploymentId": "2", "ids": [] }), "3"), json!(["a", "b"]));
        assert!(names_host("postgres://DB:5432", &["db".into()]) && !names_host("mydb db-2", &["db".into()]));
    }
}
