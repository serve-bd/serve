//! Counts requests from the logs of the proxies, by name and minute, and keeps single ones for the request log.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

use chrono::{DateTime, DurationRound, TimeDelta, Utc};

use crate::{
    Shared,
    machine::{Machine, sh},
    monitoring,
    monitoring::request_log::{self, Access, Keepers, kept, name_upstreams},
};

const MOST_LOG: u64 = 64 << 20;
const PART: u64 = 16 << 20;

/// How far the log of each server was read. One that is not in here starts at its end.
static READ: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Mutex::default);

fn set_read(id: &str, at: u64) {
    READ.lock().expect("nothing panics while it is held").insert(id.to_owned(), at);
}

#[derive(Default, Debug, PartialEq)]
struct Count {
    all: i32,
    /// Answers of 2xx, 3xx, 4xx and 5xx.
    by: [i32; 4],
    bytes: i64,
    took: i64,
    longest: i32,
}

pub async fn read(app: &Shared) -> anyhow::Result<()> {
    let keepers = Keepers::load(app).await?;
    for id in monitoring::reachable(app).await? {
        let done = async { of_server(app, &*app.machine(&id).await?, &keepers).await };
        // It is read from the same place at the next round.
        if let Err(e) = done.await {
            tracing::debug!("The access log of {id}: {e:#}");
        }
    }
    Ok(())
}

async fn of_server(app: &Shared, m: &Machine, keepers: &Keepers) -> anyhow::Result<()> {
    let (id, file) = (&m.row.id, m.path("proxy/logs/access.log"));
    let Some(stat) = m.stat(&file).await? else { return Ok(()) };
    let known = READ.lock().expect("nothing panics while it is held").get(id).copied();
    // A log that is shorter now was emptied.
    let from = known.map_or(stat.size, |at| if at > stat.size { 0 } else { at });
    set_read(id, from);
    if stat.size == from {
        return Ok(());
    }
    let bytes = m.read_from(&file, from, PART.min(stat.size - from)).await?;
    let Some(end) = bytes.iter().rposition(|b| *b == b'\n') else { return Ok(()) };
    let end = end + 1;
    let (counts, mut rows) = count(&String::from_utf8_lossy(&bytes[..end]), keepers, id);
    let read = from + end as u64;
    set_read(id, read);
    for ((host, minute), c) in counts {
        sqlx::query(
            "insert into request_metric as r (hostname, minute, requests, s2xx, s3xx, s4xx, s5xx, bytes, duration_ms, max_ms) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             on conflict (hostname, minute) do update set requests = r.requests + excluded.requests, s2xx = r.s2xx + excluded.s2xx, s3xx = r.s3xx + excluded.s3xx, s4xx = r.s4xx + excluded.s4xx,
               s5xx = r.s5xx + excluded.s5xx, bytes = r.bytes + excluded.bytes, duration_ms = r.duration_ms + excluded.duration_ms, max_ms = greatest(r.max_ms, excluded.max_ms)",
        )
        .bind(host)
        .bind(minute)
        .bind(c.all)
        .bind(c.by[0])
        .bind(c.by[1])
        .bind(c.by[2])
        .bind(c.by[3])
        .bind(c.bytes)
        .bind(c.took)
        .bind(c.longest)
        .execute(&app.db)
        .await?;
    }
    // The counts are saved: a failure from here on loses these single requests, and not the counts.
    if !rows.is_empty() {
        let _ = name_upstreams(m, &mut rows).await;
        if let Err(e) = request_log::save(app, &rows, keepers).await {
            tracing::warn!("The request log: {e}");
        }
    }
    // The proxy adds to the end, so the log can be emptied in its place.
    if stat.size > MOST_LOG && read >= stat.size {
        let file = sh(&file);
        if m.run(&format!("truncate -s 0 {file} || : > {file}")).await.is_ok_and(|o| o.code == 0) {
            set_read(id, 0);
        }
    }
    Ok(())
}

type Counts = HashMap<(String, DateTime<Utc>), Count>;

fn count(text: &str, keepers: &Keepers, server_id: &str) -> (Counts, Vec<request_log::Kept>) {
    let (mut counts, mut rows) = (Counts::new(), Vec::new());
    for a in text.lines().filter_map(Access::read) {
        let is_own = a.uri == "/__serve/health" || a.uri.starts_with("/.well-known/acme-challenge/");
        if a.host.is_empty() || a.host == "_" || is_own {
            continue;
        }
        let Ok(minute) = a.time.duration_trunc(TimeDelta::minutes(1)) else { continue };
        let c = counts.entry((a.host.to_lowercase(), minute)).or_default();
        c.all += 1;
        if let Some(n) = usize::try_from(a.status / 100 - 2).ok().and_then(|i| c.by.get_mut(i)) {
            *n += 1;
        }
        c.bytes += a.bytes;
        #[expect(clippy::cast_possible_truncation, reason = "no request takes that long")]
        let ms = (a.took * 1000.0).round() as i64;
        c.took += ms;
        c.longest = c.longest.max(i32::try_from(ms).unwrap_or(i32::MAX));
        rows.extend(keepers.of(&a.host).and_then(|k| kept(&a, k, server_id)));
    }
    (counts, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_lines() {
        let text = r#"{"t":"2027-01-01T10:00:05+00:00","h":"A.test","s":200,"b":10,"rt":0.25,"u":"/"}
{"t":"2027-01-01T10:00:59+00:00","h":"a.test","s":503,"b":5,"rt":1.5,"u":"/x"}
{"t":"2027-01-01T10:00:59+00:00","h":"a.test","s":200,"b":5,"rt":0,"u":"/__serve/health"}
{"t":"2027-01-01T10:01:00+00:00","h":"_","s":404,"b":5,"rt":0,"u":"/"}
half a li"#;
        let (counts, rows) = count(text, &Keepers::default(), "local");
        let at = "2027-01-01T10:00:00Z".parse().unwrap();
        assert_eq!(counts, Counts::from([(("a.test".to_owned(), at), Count { all: 2, by: [1, 0, 0, 1], bytes: 15, took: 1750, longest: 1500 })]));
        assert!(rows.is_empty());
    }
}
