//! Which servers reach each other over a private network.

pub mod impact;
pub mod plan;
pub mod sync;
mod uses;
pub mod view;

pub use self::sync::{after_start, before_start, sync};

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use sqlx::PgPool;

use crate::common::error::Result;

/// A server that joined.
#[derive(Clone)]
struct Joined {
    networks: HashSet<String>,
    /// It has no public address: others cannot connect to it.
    nat: bool,
    tailnet: bool,
}

#[derive(Clone)]
pub struct Mesh(HashMap<String, Joined>);

impl Mesh {
    pub async fn load(db: &PgPool) -> Result<Self> {
        let (servers, links) = tokio::try_join!(
            sqlx::query_as::<_, (String, Value, Option<Value>)>(
                "select id, mesh, tailscale from server where mesh_index is not null and coalesce((mesh->>'enabled')::boolean, false)"
            )
            .fetch_all(db),
            sqlx::query_as::<_, (String, String)>("select server_id, network_id from private_network_member").fetch_all(db),
        )?;
        let filled = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
        Ok(Self(
            servers
                .into_iter()
                .map(|(id, mesh, tailscale)| {
                    let joined = Joined {
                        networks: links.iter().filter(|(server, _)| *server == id).map(|(_, network)| network.clone()).collect(),
                        nat: !filled(&mesh["endpoint"]),
                        tailnet: tailscale.is_some_and(|t| filled(&t["tailnetId"]) && filled(&t["address"])),
                    };
                    (id, joined)
                })
                .collect(),
        ))
    }

    pub fn is_member(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    /// The same server, or both in one network and able to connect: two without a public address need a tailnet.
    pub fn connected(&self, a: &str, b: &str) -> bool {
        if a == b {
            return true;
        }
        let (Some(a), Some(b)) = (self.0.get(a), self.0.get(b)) else { return false };
        (!(a.nat && b.nat) || (a.tailnet && b.tailnet)) && !a.networks.is_disjoint(&b.networks)
    }

    /// Whether a service on the servers `from` can use the private names of one whose own server is
    /// `own` and that runs on `servers`.
    pub fn reaches(&self, from: &[String], own: &str, servers: &[String]) -> bool {
        from.iter().all(|x| servers.contains(x) || self.connected(x, own))
    }
}
