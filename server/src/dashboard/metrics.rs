//! Series of resource and request samples for charts.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use super::organization::number;
use crate::{api::iso, common::error::Result};

/// Above this many hours the averages per bucket are read instead of the raw samples.
const ROLLUP_ABOVE_HOURS: i64 = 24;

fn whole<S: serde::Serializer>(n: &f64, s: S) -> std::result::Result<S::Ok, S::Error> {
    number(*n).serialize(s)
}

fn whole_opt<S: serde::Serializer>(n: &Option<f64>, s: S) -> std::result::Result<S::Ok, S::Error> {
    n.map(number).serialize(s)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    pub t: i64,
    #[serde(serialize_with = "whole")]
    pub cpu: f64,
    #[serde(serialize_with = "whole")]
    pub memory: f64,
    #[serde(serialize_with = "whole")]
    pub memory_limit: f64,
    #[serde(serialize_with = "whole_opt")]
    pub net_rx: Option<f64>,
    #[serde(serialize_with = "whole_opt")]
    pub net_tx: Option<f64>,
    #[serde(serialize_with = "whole_opt")]
    pub disk: Option<f64>,
    #[serde(serialize_with = "whole_opt")]
    pub disk_total: Option<f64>,
}

#[derive(Debug, Clone, FromRow)]
struct Sample {
    scope: String,
    t: i64,
    cpu: f64,
    memory: f64,
    memory_limit: Option<f64>,
    net_rx: Option<f64>,
    net_tx: Option<f64>,
    disk: Option<f64>,
    disk_total: Option<f64>,
}

pub use crate::monitoring::metrics::server_scope;

/// Averages per bucket over the last `hours`, over all the servers a service runs on.
pub async fn series(db: &PgPool, scope: &str, hours: i64, buckets: i64) -> Result<Vec<Point>> {
    let seconds = (hours * 3600 / buckets).max(30);
    let query = if hours > ROLLUP_ABOVE_HOURS {
        const_format::concatcp!(SERIES, "(select scope, bucket as created_at, cpu, memory, memory_limit, net_rx, net_tx, disk, disk_total from metric_rollup) m", SERIES_WHERE)
    } else {
        const_format::concatcp!(SERIES, "metric m", SERIES_WHERE)
    };
    // A service's replicas on its extra servers are "<service>@<server>".
    let escaped: String = scope.chars().flat_map(|c| if matches!(c, '\\' | '%' | '_') { vec!['\\', c] } else { vec![c] }).collect();
    let samples: Vec<Sample> = sqlx::query_as(query).bind(seconds).bind(scope).bind(format!("{escaped}@%")).bind(Utc::now() - TimeDelta::hours(hours)).fetch_all(db).await?;
    Ok(combine(&samples, seconds * 1000))
}

const SERIES: &str = "select scope, (floor(extract(epoch from created_at) / $1) * $1 * 1000)::int8 as t, avg(cpu)::float8 / 100 as cpu, avg(memory)::float8 as memory,
    max(memory_limit)::float8 as memory_limit, max(net_rx)::float8 as net_rx, max(net_tx)::float8 as net_tx, avg(disk)::float8 as disk, max(disk_total)::float8 as disk_total from ";
const SERIES_WHERE: &str = " where (scope = $2 or scope like $3) and created_at >= $4 group by scope, 2 order by 2";

/// Buckets a server may miss before it stops counting (with its last value) until it reports again.
const FILL: i64 = 2;

/// Adds up each server's samples per bucket. Network use is a byte counter per server: the sum only
/// grows by each server's own increases, so a gap or a reset never shows as a spike.
fn combine(samples: &[Sample], step: i64) -> Vec<Point> {
    #[derive(Default)]
    struct State<'a> {
        at: HashMap<i64, &'a Sample>,
        last: Option<&'a Sample>,
        rx: f64,
        tx: f64,
    }
    let mut scopes: Vec<(&str, State<'_>)> = Vec::new();
    for s in samples {
        let i = scopes.iter().position(|(name, _)| *name == s.scope).unwrap_or_else(|| {
            scopes.push((&s.scope, State::default()));
            scopes.len() - 1
        });
        scopes[i].1.at.insert(s.t, s);
    }
    let add = |a: Option<f64>, b: Option<f64>| b.map_or(a, |b| Some(a.unwrap_or(0.0) + b));
    let grown = |now: Option<f64>, before: Option<f64>| now.zip(before).map_or(0.0, |(n, b)| (n - b).max(0.0));
    let times: BTreeSet<i64> = samples.iter().map(|s| s.t).collect();
    times
        .into_iter()
        .map(|t| {
            let mut out = Point { t, ..Point::default() };
            for (_, st) in &mut scopes {
                let now = st.at.get(&t).copied();
                if let Some(p) = now {
                    if let Some(last) = st.last.filter(|l| t - l.t <= (FILL + 1) * step) {
                        st.rx += grown(p.net_rx, last.net_rx);
                        st.tx += grown(p.net_tx, last.net_tx);
                    }
                    st.last = Some(p);
                }
                let Some(p) = now.or(st.last.filter(|l| t - l.t <= FILL * step)) else { continue };
                out.cpu += p.cpu;
                out.memory += p.memory;
                out.memory_limit += p.memory_limit.unwrap_or(0.0);
                out.disk = add(out.disk, p.disk);
                out.disk_total = add(out.disk_total, p.disk_total);
                out.net_rx = add(out.net_rx, p.net_rx.map(|_| st.rx));
                out.net_tx = add(out.net_tx, p.net_tx.map(|_| st.tx));
            }
            out
        })
        .collect()
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSample {
    pub service_id: String,
    #[serde(serialize_with = "whole")]
    cpu: f64,
    pub memory: i64,
    memory_limit: Option<i64>,
    #[serde(serialize_with = "iso")]
    at: DateTime<Utc>,
}

/// The newest sample of each service from the last three minutes.
pub async fn latest_service_samples(db: &PgPool) -> Result<Vec<ServiceSample>> {
    Ok(sqlx::query_as(
        "select distinct on (scope) scope as service_id, cpu::float8 / 100 as cpu, memory, memory_limit, created_at as at from metric
         where scope <> 'server' and scope not like 'server:%' and scope not like '%@%' and created_at >= now() - interval '180 seconds' order by scope, created_at desc",
    )
    .fetch_all(db)
    .await?)
}

#[derive(FromRow)]
pub struct RequestPoint {
    pub t: i64,
    pub requests: i64,
    pub errors: i64,
    /// Time spent on them, in milliseconds.
    pub ms: f64,
}

/// Requests through the proxy to these hosts, per bucket; empty buckets included.
pub async fn requests(db: &PgPool, hostnames: &[String], hours: i64, buckets: i64) -> Result<Vec<RequestPoint>> {
    if hostnames.is_empty() {
        return Ok(Vec::new());
    }
    let seconds = (hours * 3600 / buckets).max(60);
    let now = Utc::now();
    let rows: Vec<RequestPoint> = sqlx::query_as(
        "select (floor(extract(epoch from minute) / $1) * $1 * 1000)::int8 as t, sum(requests)::int8 as requests, sum(s5xx)::int8 as errors, sum(duration_ms)::float8 as ms
         from request_metric where hostname = any($2) and minute >= $3 group by 1",
    )
    .bind(seconds)
    .bind(hostnames)
    .bind(now - TimeDelta::hours(hours))
    .fetch_all(db)
    .await?;
    let mut found: HashMap<i64, RequestPoint> = rows.into_iter().map(|r| (r.t, r)).collect();
    let step = seconds * 1000;
    let end = now.timestamp_millis() / step * step;
    let count = (hours * 3_600_000 + step - 1) / step;
    Ok((0..count).rev().map(|i| end - i * step).map(|t| found.remove(&t).unwrap_or(RequestPoint { t, requests: 0, errors: 0, ms: 0.0 })).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(scope: &str, t: i64, cpu: f64, net: Option<f64>) -> Sample {
        Sample { scope: scope.into(), t, cpu, memory: 1.0, memory_limit: Some(2.0), net_rx: net, net_tx: None, disk: None, disk_total: None }
    }

    #[test]
    fn servers_add_up_and_a_gap_or_reset_is_no_spike() {
        let out = combine(
            &[
                sample("a", 0, 1.0, Some(100.0)),
                sample("a@x", 0, 2.0, Some(1000.0)),
                sample("a", 10, 1.0, Some(150.0)),
                sample("a", 20, 1.0, Some(5.0)),
                sample("a", 30, 1.0, Some(6.0)),
                sample("a@x", 80, 2.0, Some(9000.0)),
            ],
            10,
        );
        // The other server counts with its last value for two buckets, then not.
        assert_eq!(out.iter().map(|p| p.cpu).collect::<Vec<_>>(), [3.0, 3.0, 3.0, 1.0, 2.0]);
        assert_eq!(out.iter().map(|p| p.net_rx.unwrap()).collect::<Vec<_>>(), [0.0, 50.0, 50.0, 51.0, 0.0]);
        assert_eq!((out[0].memory_limit, out[0].disk), (4.0, None));
    }
}
