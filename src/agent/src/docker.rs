//! The containers Serve manages on this machine, and what they use.

use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

use anyhow::ensure;
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// How many containers are asked about at once.
const AT_ONCE: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Service {
    id: String,
    cpu: f64,
    memory: u64,
    #[serde(rename = "memoryLimit")]
    memory_limit: u64,
    rx: u64,
    tx: u64,
}

/// A container of a service, running or not, for its status and for counting crashes.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Container {
    pub id: String,
    pub name: String,
    pub service: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub deployment: String,
    pub state: String,
    pub restart_count: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub started_at: String,
    pub created: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub oom_killed: bool,
    pub exit_code: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    id: String,
    #[serde(default)]
    names: Option<Vec<String>>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    created: i64,
    #[serde(default)]
    labels: Option<HashMap<String, String>>,
}

impl Listed {
    fn label(&self, name: &str) -> String {
        self.labels.as_ref().and_then(|l| l.get(name)).cloned().unwrap_or_default()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Inspected {
    #[serde(default)]
    restart_count: i64,
    state: State,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct State {
    #[serde(default)]
    started_at: String,
    #[serde(default, rename = "OOMKilled")]
    oom_killed: bool,
    #[serde(default)]
    exit_code: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Stats {
    cpu_stats: CpuStats,
    memory_stats: MemoryStats,
    networks: Option<HashMap<String, Network>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CpuStats {
    cpu_usage: CpuUsage,
    system_cpu_usage: u64,
    online_cpus: u32,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CpuUsage {
    total_usage: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MemoryStats {
    usage: u64,
    limit: u64,
    stats: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Network {
    rx_bytes: u64,
    tx_bytes: u64,
}

/// Processor time of each container at the last sample: of itself, and of the whole machine.
#[derive(Default)]
pub struct Counters(HashMap<String, (u64, u64)>);

/// What the services use, from what their containers use now and used at the last sample.
fn add_up(all: &[(String, String, Stats)], last: &mut Counters) -> Vec<Service> {
    let mut seen = HashMap::new();
    let mut services: BTreeMap<&str, Service> = BTreeMap::new();
    for (id, service, s) in all {
        let (own, machine) = (s.cpu_stats.cpu_usage.total_usage, s.cpu_stats.system_cpu_usage);
        seen.insert(id.clone(), (own, machine));
        let used = last.0.get(id).filter(|(o, m)| machine > *m && own >= *o).map_or(0.0, |(o, m)| (own - o) as f64 / (machine - m) as f64);
        // The cache of files is given back when something needs the room.
        let of = |name: &str| s.memory_stats.stats.get(name).and_then(serde_json::Value::as_u64).filter(|n| *n > 0);
        let cache = of("inactive_file").or_else(|| of("cache")).unwrap_or(0);
        let sum = services.entry(service).or_insert_with(|| Service { id: service.clone(), ..Service::default() });
        sum.cpu += used * f64::from(s.cpu_stats.online_cpus.max(1)) * 100.0;
        sum.memory += s.memory_stats.usage.saturating_sub(cache);
        sum.memory_limit = sum.memory_limit.max(s.memory_stats.limit);
        for n in s.networks.iter().flat_map(HashMap::values) {
            sum.rx += n.rx_bytes;
            sum.tx += n.tx_bytes;
        }
    }
    last.0 = seen;
    services.into_values().collect()
}

pub struct Docker(reqwest::Client);

impl Docker {
    pub fn new(socket: &str) -> anyhow::Result<Self> {
        Ok(Self(reqwest::Client::builder().unix_socket(socket).timeout(Duration::from_secs(10)).build()?))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> anyhow::Result<T> {
        let res = self.0.get(format!("http://docker{path}")).query(query).send().await?;
        ensure!(res.status().is_success(), "Docker answered {} for {path}", res.status());
        Ok(res.json().await?)
    }

    /// Every container of a service. Those that run are asked how often they started again.
    pub async fn containers(&self) -> anyhow::Result<Vec<Container>> {
        let listed: Vec<Listed> = self.get("/containers/json", &[("all", "true"), ("filters", r#"{"label":["serve.service"]}"#)]).await?;
        let mut all: Vec<Container> = stream::iter(listed)
            .map(|c| async move {
                let mut out = Container {
                    name: c.names.iter().flatten().next().map(|n| n.trim_start_matches('/').to_owned()).unwrap_or_default(),
                    service: c.label("serve.service"),
                    deployment: c.label("serve.deployment"),
                    state: c.state,
                    created: c.created,
                    id: c.id,
                    ..Container::default()
                };
                if matches!(out.state.as_str(), "running" | "restarting")
                    && let Ok(i) = self.get::<Inspected>(&format!("/containers/{}/json", out.id), &[]).await
                {
                    (out.restart_count, out.started_at, out.oom_killed, out.exit_code) = (i.restart_count, i.state.started_at, i.state.oom_killed, i.state.exit_code);
                }
                out
            })
            .buffer_unordered(AT_ONCE)
            .collect()
            .await;
        all.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(all)
    }

    /// What each service uses, over its running containers.
    pub async fn usage(&self, last: &mut Counters) -> anyhow::Result<Vec<Service>> {
        let listed: Vec<Listed> = self.get("/containers/json", &[("filters", r#"{"label":["serve.managed=true"]}"#)]).await?;
        let all: Vec<_> = stream::iter(listed)
            .map(|c| (c.label("serve.service"), c.id))
            // The dashboard takes ids up to this long.
            .filter(|(service, _)| std::future::ready((1..=64).contains(&service.len())))
            .map(|(service, id)| async move {
                // One look: with two, Docker itself waits a second. The change since our last sample is the load.
                let stats = self.get::<Stats>(&format!("/containers/{id}/stats"), &[("stream", "false"), ("one-shot", "true")]).await.ok()?;
                Some((id, service, stats))
            })
            .buffer_unordered(AT_ONCE)
            .filter_map(std::future::ready)
            .collect()
            .await;
        Ok(add_up(&all, last))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn stats(own: u64, machine: u64) -> Stats {
        serde_json::from_value(json!({
            "cpu_stats": { "cpu_usage": { "total_usage": own }, "system_cpu_usage": machine, "online_cpus": 4 },
            "memory_stats": { "usage": 1000, "limit": 5000, "stats": { "inactive_file": 300, "cache": 400, "other": "x" } },
            "networks": { "eth0": { "rx_bytes": 5, "tx_bytes": 7 }, "eth1": { "rx_bytes": 1, "tx_bytes": 1 } },
        }))
        .unwrap()
    }

    #[test]
    fn adds_up_the_containers_of_a_service() {
        let mut last = Counters::default();
        let one = |id: &str, own, machine| (id.to_owned(), "web".to_owned(), stats(own, machine));
        let first = add_up(&[one("a", 100, 1000), one("b", 100, 1000)], &mut last);
        assert_eq!(first, [Service { id: "web".into(), cpu: 0.0, memory: 1400, memory_limit: 5000, rx: 12, tx: 16 }]);
        // a used 100 of 1000 on 4 cores; b started again, so it is not known.
        let next = add_up(&[one("a", 200, 2000), one("b", 10, 2000)], &mut last);
        assert!((next[0].cpu - 40.0).abs() < 1e-9);
    }

    #[test]
    fn reads_a_container_that_has_little_to_say() {
        let s: Stats = serde_json::from_value(json!({ "networks": null, "memory_stats": {}, "cpu_stats": { "cpu_usage": {} } })).unwrap();
        assert_eq!(add_up(&[("a".into(), "web".into(), s)], &mut Counters::default())[0].memory, 0);
        let c: Listed = serde_json::from_value(json!({ "Id": "a", "Names": null, "Labels": null })).unwrap();
        assert_eq!(c.label("serve.service"), "");
    }
}
