//! Running apps keep the variables they were deployed with, so after a change of the private hostname they still call
//! the database by its old name. A new container keeps the names that are still in use.

use std::collections::HashMap;

use bollard::query_parameters::ListContainersOptionsBuilder;

use crate::{
    App,
    dashboard::Service,
    deploy::container::aliases,
    docker::{self, label},
    machine::Machine,
    mesh::plan::names_host,
    networks,
};

/// The old names that are used, each with the services that use it. Read before the old container leaves its
/// network, which forgets them.
pub async fn of(app: &App, m: &Machine, s: &Service) -> anyhow::Result<Vec<(String, Vec<String>)>> {
    let d = &m.docker;
    let network = networks::name_of(&s.environment_id);
    let Some(info) = docker::found(d.inspect_container(&s.slug, None).await)? else { return Ok(Vec::new()) };
    let config = info.config.unwrap_or_default();
    if config.labels.as_ref().and_then(|l| l.get(label::SERVICE)) != Some(&s.id) {
        return Ok(Vec::new());
    }
    let own: Vec<String> = [info.id.unwrap_or_default().chars().take(12).collect(), config.hostname.unwrap_or_default()].into();
    let now = aliases(&s.slug, s.hostname.as_deref());
    let had = info.network_settings.and_then(|n| n.networks?.remove(&network)?.aliases).unwrap_or_default();
    let mut old: Vec<String> = had.into_iter().filter(|n| !own.contains(n) && !now.contains(n)).collect();
    old.sort();
    old.dedup();
    if old.is_empty() {
        return Ok(Vec::new());
    }
    let filters = HashMap::from([("network", vec![network])]);
    let mut neighbours: Vec<(String, Vec<String>)> = Vec::new();
    for c in d.list_containers(Some(ListContainersOptionsBuilder::default().filters(&filters).build())).await? {
        let labels = c.labels.unwrap_or_default();
        if labels.get(label::SERVICE) == Some(&s.id) {
            continue;
        }
        let Some(info) = docker::found(d.inspect_container(c.id.as_deref().unwrap_or_default(), None).await)? else { continue };
        let name = labels.get(label::SLUG).cloned().unwrap_or_else(|| info.name.unwrap_or_default().trim_start_matches('/').to_owned());
        neighbours.push((name, info.config.and_then(|c| c.env).unwrap_or_default()));
    }
    let mut out = Vec::new();
    for name in old {
        let uses = |env: &[String]| env.iter().any(|e| names_host(e.split_once('=').map_or("", |(_, v)| v), std::slice::from_ref(&name)));
        let mut users: Vec<String> = neighbours.iter().filter(|(_, env)| uses(env)).map(|(n, _)| n.clone()).collect();
        users.sort();
        users.dedup();
        // Another service may have the name by now.
        let taken = "select exists (select 1 from service where slug = $1 or (environment_id = $2 and hostname = $1))";
        if !users.is_empty() && !sqlx::query_scalar::<_, bool>(taken).bind(&name).bind(&s.environment_id).fetch_one(&app.db).await? {
            out.push((name, users));
        }
    }
    Ok(out)
}
