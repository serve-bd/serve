//! What stops working when servers stop sharing a private network.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Mesh,
    sync::{ROWS, Row},
    uses::Written,
};
use crate::{App, access::session::Member, api::org::by_name, variables::refs::is_private};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum Change {
    /// A server leaves one network.
    Remove { network_id: String, server_id: String },
    /// A network goes.
    Delete { network_id: String },
    /// A server leaves all.
    Leave { server_id: String },
    /// A server has no public address any more.
    Nat { server_id: String },
}

impl Mesh {
    fn after(&self, change: &Change) -> Self {
        let mut all = self.clone();
        match change {
            Change::Leave { server_id } => drop(all.0.remove(server_id)),
            Change::Nat { server_id } => {
                if let Some(m) = all.0.get_mut(server_id) {
                    m.nat = true;
                }
            }
            Change::Remove { network_id, server_id } => {
                if let Some(m) = all.0.get_mut(server_id) {
                    m.networks.remove(network_id);
                }
            }
            Change::Delete { network_id } => all.0.values_mut().for_each(|m| {
                m.networks.remove(network_id);
            }),
        }
        all
    }
}

/// The services that reach another one by its private name now, and would not after the change.
pub async fn impact(app: &App, me: &Member, change: &Change) -> anyhow::Result<Value> {
    let before = Mesh::load(&app.db).await?;
    let after = before.after(change);
    let ids: Vec<&String> = before.0.keys().collect();
    let losing: HashSet<&String> = ids.iter().copied().filter(|a| ids.iter().any(|b| before.connected(a, b) && !after.connected(a, b))).collect();
    if losing.is_empty() {
        return Ok(json!([]));
    }
    let rows: Vec<Row> = sqlx::query_as(ROWS).fetch_all(&app.db).await?;
    let environments: HashSet<String> = rows.iter().filter(|r| r.servers().iter().any(|s| losing.contains(s))).map(|r| r.environment_id.clone()).collect();
    let rows: Vec<Row> = rows.into_iter().filter(|r| environments.contains(&r.environment_id)).collect();
    if rows.is_empty() {
        return Ok(json!([]));
    }
    let written = Written::load(app, &rows).await?;
    let names = async |table: &str| sqlx::query_as::<_, (String, String)>(sqlx::AssertSqlSafe(format!("select id, name from {table}"))).fetch_all(&app.db).await;
    let servers: HashMap<String, String> = names("server").await?.into_iter().collect();
    let projects: HashMap<String, String> = names("project").await?.into_iter().collect();
    let name = |all: &HashMap<String, String>, id: &str| all.get(id).cloned().unwrap_or_default();
    let mut out: Vec<(String, String, Value)> = Vec::new();
    for environment in &environments {
        let list: Vec<Row> = rows.iter().filter(|r| r.environment_id == *environment).cloned().collect();
        for c in &list {
            let mut lost: Vec<(&Row, Vec<&str>)> = Vec::new();
            for r in written.references(&list, c).iter().filter(|r| is_private(&r.key)) {
                let (from, to) = (c.servers(), r.to.servers());
                if !before.reaches(&from, &r.to.server_id, &to) || after.reaches(&from, &r.to.server_id, &to) {
                    continue;
                }
                match lost.iter_mut().find(|(p, _)| p.id == r.to.id) {
                    Some((_, vars)) if vars.contains(&r.variable) => {}
                    Some((_, vars)) => vars.push(r.variable),
                    None => lost.push((list.iter().find(|p| p.id == r.to.id).expect("it came from there"), vec![r.variable])),
                }
            }
            // Servers are shared: another organization's service is counted, not named.
            let is_ours = written.organization_of(&c.project_id) == Some(&me.org.id);
            let hidden = !me.is_instance_admin && !is_ours;
            for (p, mut vars) in lost {
                vars.sort_unstable();
                let (project, consumer) =
                    if hidden { ("Another organization".into(), "A service of another organization".into()) } else { (name(&projects, &c.project_id), c.name.clone()) };
                let v = json!({
                    "consumer": consumer, "consumerServer": if hidden { String::new() } else { name(&servers, &c.server_id) },
                    "provider": if hidden { "another service" } else { &p.name }, "providerServer": if hidden { String::new() } else { name(&servers, &p.server_id) }, "project": project,
                    "href": is_ours.then(|| format!("/projects/{}/services/{}/variables", c.project_id, c.id)), "variables": if hidden { Vec::new() } else { vars },
                });
                out.push((project, consumer, v));
            }
        }
    }
    out.sort_by(|a, b| by_name(&a.0, &b.0).then_with(|| by_name(&a.1, &b.1)));
    Ok(out.into_iter().map(|(.., v)| v).collect())
}
