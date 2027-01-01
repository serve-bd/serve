//! The volumes a service keeps its data in, with their last measured size.

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::{api::org::by_name, common::error::Result, databases::engines::engine};

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Volume {
    /// Docker's name, or the folder's path.
    pub name: String,
    /// The short name a card shows.
    pub label: String,
    mount_path: Option<String>,
    pub bytes: Option<i64>,
    /// A folder of the server, never measured.
    bind: bool,
}

#[derive(FromRow)]
pub struct Size {
    server_id: String,
    name: String,
    compose_project: Option<String>,
    bytes: i64,
}

pub async fn sizes(db: &PgPool, server_ids: &[&str]) -> Result<Vec<Size>> {
    Ok(sqlx::query_as("select server_id, name, compose_project, bytes from volume_size where server_id = any($1)").bind(server_ids).fetch_all(db).await?)
}

pub struct Service<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub slug: &'a str,
    pub server_id: &'a str,
    pub runtime: &'a Value,
    pub database: Option<&'a Value>,
}

/// Docker's name of a volume Serve made.
pub fn volume_name(slug: &str, source: &str) -> String {
    let name = format!("serve-{slug}-{source}").to_lowercase();
    name.chars().map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-') { c } else { '-' }).collect()
}

struct Mount {
    source: String,
    path: String,
    bind: bool,
    /// Made outside Serve.
    external: bool,
}

pub fn of_service(s: &Service<'_>, sizes: &[Size]) -> Vec<Volume> {
    let on_server = || sizes.iter().filter(|x| x.server_id == s.server_id);
    if s.kind == "compose" {
        let prefix = format!("{}_", s.slug);
        // Compose names them <project>_<volume>.
        let mut out: Vec<Volume> = on_server()
            .filter(|x| x.compose_project.as_deref() == Some(s.slug))
            .map(|x| Volume {
                label: format!("{}-{}", s.name, x.name.strip_prefix(&prefix).unwrap_or(&x.name)),
                name: x.name.clone(),
                mount_path: None,
                bytes: Some(x.bytes),
                bind: false,
            })
            .collect();
        out.sort_by(|a, b| by_name(&a.name, &b.name));
        return out;
    }
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let is_volume = |kind: &str| kind == "volume";
    let mut mounts: Vec<Mount> = s.runtime["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let kind = v["kind"].as_str()?;
            (is_volume(kind) || kind == "bind").then(|| Mount {
                source: text(&v["source"]),
                path: text(&v["mountPath"]),
                bind: kind == "bind",
                external: v["external"] == Value::Bool(true),
            })
        })
        .collect();
    if let Some(cfg) = s.database.filter(|_| s.kind == "database") {
        // As the deploy mounts it: the data volume first.
        let own = cfg["dataMountPath"].as_str().map(str::trim).filter(|p| !p.is_empty());
        let path = own.unwrap_or_else(|| cfg["engine"].as_str().and_then(engine).map_or("/data", |e| &e.data_path)).to_owned();
        let data = match cfg["dataVolume"].as_str().filter(|v| !v.is_empty()) {
            None => Mount { source: "data".into(), path, bind: false, external: false },
            Some(v) => Mount { source: v.into(), path, bind: v.starts_with('/'), external: !v.starts_with('/') },
        };
        mounts.retain(|m| m.bind || m.external || m.source != "data");
        mounts.insert(0, data);
    }
    let ours = volume_name(s.slug, "");
    mounts
        .into_iter()
        .map(|m| {
            if m.bind {
                return Volume { name: m.source.clone(), label: m.source, mount_path: Some(m.path), bytes: None, bind: true };
            }
            let name = if m.external { m.source.clone() } else { volume_name(s.slug, &m.source) };
            // Made outside Serve: its own name is the one people know. One Serve made reads like the others.
            let label = match (m.external, m.source.strip_prefix(&ours)) {
                (false, _) => format!("{}-{}", s.name, m.source),
                (true, Some(rest)) => format!("{}-{rest}", s.name),
                (true, None) => m.source,
            };
            let bytes = on_server().find(|x| x.name == name).map(|x| x.bytes);
            Volume { name, label, mount_path: Some(m.path), bytes, bind: false }
        })
        .collect()
}
