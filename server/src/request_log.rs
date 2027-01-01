//! Single requests through the proxy, for services that keep them. The worker reads them from the proxies' access
//! logs.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, QueryBuilder};

use crate::{App, dashboard::request_log_config, machine::Machine, mesh::plan::parse_copy};

/// A pattern, made once.
macro_rules! regex {
    ($text:literal) => {{
        static R: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new($text).expect("the pattern is valid"));
        &*R
    }};
}

/// What a request may take at most of a line: a log must not make a row without an end.
const MOST_PATH: usize = 2048;
const MOST_TEXT: usize = 512;
const AT_ONCE: i64 = 10_000;

/// A service that keeps requests of a host.
#[derive(Clone)]
pub struct Keeper {
    pub service_id: String,
    pub project_id: String,
    pub organization_id: String,
    statuses: Vec<i64>,
    ips: bool,
}

impl Keeper {
    /// None: the log is off.
    pub fn of(service_id: &str, project_id: &str, organization_id: &str, config: Option<&Value>) -> Option<Self> {
        let c = request_log_config(config.unwrap_or(&Value::Null));
        let statuses: Vec<i64> = c["statuses"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
        (c["enabled"] == true && !statuses.is_empty()).then(|| Self {
            service_id: service_id.into(),
            project_id: project_id.into(),
            organization_id: organization_id.into(),
            statuses,
            ips: c["ips"] == true,
        })
    }
}

/// Every domain, with who keeps its requests. One whose service keeps none is here too: another service's wildcard must
/// not take it.
#[derive(Default)]
pub struct Keepers(pub HashMap<String, Option<Keeper>>);

impl Keepers {
    pub async fn load(app: &App) -> sqlx::Result<Self> {
        // A preview has the settings of the app that it is of.
        let rows: Vec<(String, String, String, String, Option<Value>)> = sqlx::query_as(
            "select lower(d.hostname), s.id, s.project_id, p.organization_id, coalesce(o.request_log, case when s.parent_service_id is null then s.request_log end)
             from domain d join service s on s.id = d.service_id join project p on p.id = s.project_id left join service o on o.id = s.parent_service_id",
        )
        .fetch_all(&app.db)
        .await?;
        Ok(Self(rows.into_iter().map(|(host, id, project, organization, config)| (host, Keeper::of(&id, &project, &organization, config.as_ref()))).collect()))
    }

    pub fn of(&self, host: &str) -> Option<&Keeper> {
        let host = host.to_lowercase();
        if let Some(own) = self.0.get(&host) {
            return own.as_ref();
        }
        let (_, rest) = host.split_once('.')?;
        self.0.get(&format!("*.{rest}"))?.as_ref()
    }
}

/// One line of an access log, whatever proxy wrote it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Access {
    pub time: DateTime<Utc>,
    pub host: String,
    pub method: String,
    pub uri: String,
    pub status: i64,
    /// Seconds.
    pub took: f64,
    pub bytes: i64,
    pub ip: String,
    pub agent: String,
    pub referer: String,
    pub upstream: String,
}

/// A host without its port.
fn host_only(host: &str) -> String {
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name.to_owned(),
        _ => host.to_owned(),
    }
}

impl Access {
    /// A line of Serve's own format (nginx), of Caddy or of Traefik.
    pub fn read(line: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(line).ok()?;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let time = |v: &Value| v.as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|t| t.to_utc());
        // Numbers come as such or as text.
        let number = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok()).unwrap_or(0.0);
        if v["h"].is_string() {
            return Some(Self {
                time: time(&v["t"])?,
                host: text(&v["h"]),
                method: text(&v["m"]),
                uri: text(&v["u"]),
                status: number(&v["s"]) as i64,
                took: number(&v["rt"]),
                bytes: number(&v["b"]) as i64,
                ip: text(&v["ip"]),
                agent: text(&v["ua"]),
                referer: text(&v["ref"]),
                upstream: text(&v["up"]),
            });
        }
        let r = &v["request"];
        if r.is_object() {
            let header = |name: &str| text(if r["headers"][name].is_array() { &r["headers"][name][0] } else { &r["headers"][name] });
            return Some(Self {
                time: DateTime::from_timestamp_millis((number(&v["ts"]) * 1000.0) as i64)?,
                host: host_only(&text(&r["host"])),
                method: text(&r["method"]),
                uri: text(&r["uri"]),
                status: number(&v["status"]) as i64,
                took: number(&v["duration"]),
                bytes: number(&v["size"]) as i64,
                ip: text(if r["client_ip"].is_string() { &r["client_ip"] } else { &r["remote_ip"] }),
                agent: header("User-Agent"),
                referer: header("Referer"),
                upstream: text(&v["upstream"]),
            });
        }
        v["RequestHost"].as_str().map(|host| Self {
            time: time(&v["StartUTC"]).or_else(|| time(&v["time"])).unwrap_or_else(Utc::now),
            host: host_only(host),
            method: text(&v["RequestMethod"]),
            uri: text(&v["RequestPath"]),
            status: number(&v["DownstreamStatus"]) as i64,
            took: number(&v["Duration"]) / 1e9,
            bytes: number(&v["DownstreamContentSize"]) as i64,
            ip: text(&v["ClientHost"]),
            agent: text(&v["request_User-Agent"]),
            referer: text(&v["request_Referer"]),
            upstream: text(&v["ServiceAddr"]),
        })
    }
}

/// nginx writes the address of who answered: this makes the container's name of it, which tells the replica.
pub async fn name_upstreams(m: &Machine, rows: &mut [Kept]) -> anyhow::Result<()> {
    type Names = HashMap<String, String>;
    /// By server, for a minute.
    static KNOWN: LazyLock<Mutex<HashMap<String, (Instant, Arc<Names>)>>> = LazyLock::new(Mutex::default);
    let is_ip = |u: &str| u.rsplit_once(':').is_some_and(|(ip, _)| ip.parse::<std::net::Ipv4Addr>().is_ok());
    if !rows.iter().any(|r| r.upstream.as_deref().is_some_and(is_ip)) {
        return Ok(());
    }
    let known = KNOWN.lock().expect("nothing panics while it is held").get(&m.row.id).filter(|(at, _)| at.elapsed() < Duration::from_secs(60)).map(|(_, n)| n.clone());
    let names = match known {
        Some(n) => n,
        None => {
            let mut all = Names::new();
            for c in m.docker.list_containers(None).await? {
                let Some(name) = c.names.and_then(|n| n.first().map(|n| n.trim_start_matches('/').to_owned())) else { continue };
                let networks = c.network_settings.and_then(|n| n.networks).unwrap_or_default();
                all.extend(networks.into_values().filter_map(|n| n.ip_address.filter(|i| !i.is_empty())).map(|ip| (ip, name.clone())));
            }
            let all = Arc::new(all);
            KNOWN.lock().expect("nothing panics while it is held").insert(m.row.id.clone(), (Instant::now(), all.clone()));
            all
        }
    };
    for r in rows {
        if let Some(named) = r.upstream.as_deref().and_then(|u| u.rsplit_once(':')).and_then(|(ip, port)| Some(format!("{}:{port}", names.get(ip)?))) {
            r.upstream = Some(named);
        }
    }
    Ok(())
}

/// A request to keep.
#[derive(Debug, Clone, FromRow, PartialEq)]
pub struct Kept {
    #[sqlx(default)]
    pub id: i64,
    pub service_id: String,
    pub time: DateTime<Utc>,
    pub hostname: String,
    pub method: Option<String>,
    pub path: String,
    pub query: bool,
    pub status: i32,
    pub duration_ms: i32,
    pub bytes: i64,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub upstream: Option<String>,
    pub server_id: Option<String>,
}

fn cut(text: &str, most: usize) -> Option<String> {
    Some(text).filter(|t| !t.is_empty() && *t != "-").map(|t| t.chars().take(most).collect())
}

/// None: the service does not keep this status.
pub fn kept(a: &Access, k: &Keeper, server_id: &str) -> Option<Kept> {
    if !k.statuses.contains(&(a.status / 100)) {
        return None;
    }
    let uri = if a.uri.is_empty() { "/" } else { &a.uri };
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    // nginx names every one that it tried, and the last answered. Serve's own pages for an error are not where it went.
    let upstream = a.upstream.split(',').map(str::trim).rfind(|u| !u.is_empty() && !u.starts_with("serve-proxy-pages:")).unwrap_or_default();
    Some(Kept {
        id: 0,
        service_id: k.service_id.clone(),
        time: a.time,
        hostname: a.host.to_lowercase().chars().take(255).collect(),
        method: cut(&a.method, 16),
        path: cut(path, MOST_PATH).unwrap_or_else(|| "/".into()),
        query: !query.is_empty(),
        status: i32::try_from(a.status).unwrap_or_default(),
        duration_ms: (a.took * 1000.0).round().clamp(0.0, f64::from(i32::MAX)) as i32,
        bytes: a.bytes.max(0),
        ip: if k.ips { cut(&a.ip, 64) } else { None },
        user_agent: cut(&a.agent, MOST_TEXT),
        // Without its query, where the secret of a link may be.
        referer: cut(a.referer.split(['?', '#']).next().unwrap_or_default(), MOST_TEXT),
        upstream: cut(upstream, 255),
        server_id: Some(server_id.into()),
    })
}

/// Saves some, and tells the pages that show them.
pub async fn save(app: &App, rows: &[Kept], keepers: &Keepers) -> sqlx::Result<()> {
    for some in rows.chunks(500) {
        let mut q = QueryBuilder::new(
            "insert into request_log (service_id, time, hostname, method, path, query, status, duration_ms, bytes, ip, user_agent, referer, upstream, server_id) ",
        );
        q.push_values(some, |mut b, r| {
            b.push_bind(&r.service_id)
                .push_bind(r.time)
                .push_bind(&r.hostname)
                .push_bind(&r.method)
                .push_bind(&r.path)
                .push_bind(r.query)
                .push_bind(r.status)
                .push_bind(r.duration_ms);
            b.push_bind(r.bytes).push_bind(&r.ip).push_bind(&r.user_agent).push_bind(&r.referer).push_bind(&r.upstream).push_bind(&r.server_id);
        });
        q.build().execute(&app.db).await?;
    }
    let of: HashSet<&str> = rows.iter().map(|r| r.service_id.as_str()).collect();
    let mut told = HashSet::new();
    for k in keepers.0.values().flatten().filter(|k| of.contains(k.service_id.as_str())) {
        if told.insert(&k.service_id) {
            let e = json!({ "t": "request", "op": "INSERT", "org": k.organization_id, "project": k.project_id, "service": k.service_id });
            sqlx::query("select pg_notify('serve_events', $1)").bind(e.to_string()).execute(&app.db).await?;
        }
    }
    Ok(())
}

/// Deletes those older than each service keeps them, also when its log is off now.
pub async fn prune(app: &App) -> sqlx::Result<()> {
    let services: Vec<(String, Option<Value>)> = sqlx::query_as(
        "select s.id, coalesce(o.request_log, s.request_log) from service s left join service o on o.id = s.parent_service_id where exists (select 1 from request_log r where r.service_id = s.id)",
    )
    .fetch_all(&app.db)
    .await?;
    for (id, config) in services {
        let days = request_log_config(config.as_ref().unwrap_or(&Value::Null))["days"].as_i64().unwrap_or(3);
        remove(&app.db, &id, Some(Utc::now() - TimeDelta::days(days))).await?;
    }
    Ok(())
}

/// In small steps: no long lock.
pub async fn remove(db: &PgPool, service_id: &str, before: Option<DateTime<Utc>>) -> sqlx::Result<()> {
    loop {
        let done = sqlx::query("delete from request_log where id in (select id from request_log where service_id = $1 and ($2::timestamptz is null or time < $2) limit $3)")
            .bind(service_id)
            .bind(before)
            .bind(AT_ONCE)
            .execute(db)
            .await?;
        if (done.rows_affected() as i64) < AT_ONCE {
            return Ok(());
        }
    }
}

/* Reading it */

#[derive(Default)]
pub struct Filter {
    statuses: Vec<i32>,
    path: Option<String>,
    method: Option<String>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    /// Older than this one.
    before: Option<(DateTime<Utc>, i64)>,
    limit: Option<i64>,
}

fn time(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(n) = text.parse::<i64>() {
        return DateTime::from_timestamp_millis(if text.len() > 11 { n } else { n * 1000 });
    }
    DateTime::parse_from_rfc3339(text).map(|t| t.to_utc()).ok().or_else(|| Some(text.parse::<chrono::NaiveDate>().ok()?.and_hms_opt(0, 0, 0)?.and_utc()))
}

impl Filter {
    /// From a query, of the dashboard or the API.
    pub fn read<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Self {
        let filled = |k: &str| get(k).map(str::trim).filter(|v| !v.is_empty());
        let statuses =
            filled("status").unwrap_or_default().split(',').filter_map(|s| s.trim().to_lowercase().trim_end_matches("xx").parse().ok()).filter(|n| (2..=5).contains(n)).collect();
        Self {
            statuses,
            path: filled("path").map(str::to_owned),
            method: filled("method").map(str::to_uppercase),
            from: filled("from").and_then(time),
            to: filled("to").and_then(time),
            before: filled("before").and_then(|b| b.rsplit_once('_')).and_then(|(t, id)| Some((time(t)?, id.parse().ok()?))),
            limit: filled("limit").and_then(|l| l.parse().ok()).filter(|l| *l != 0),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Shown {
    pub id: i64,
    time: String,
    hostname: String,
    method: Option<String>,
    path: String,
    query: bool,
    status: i32,
    duration_ms: i32,
    bytes: i64,
    ip: Option<String>,
    user_agent: Option<String>,
    referer: Option<String>,
    answered_by: Option<String>,
}

/// With who answered each.
pub async fn shown(app: &App, rows: Vec<Kept>) -> sqlx::Result<Vec<Shown>> {
    let by = answered_by(app, &rows).await?;
    Ok(rows
        .into_iter()
        .zip(by)
        .map(|(r, answered_by)| Shown {
            id: r.id,
            time: r.time.to_rfc3339_opts(SecondsFormat::Millis, true),
            hostname: r.hostname,
            method: r.method,
            path: r.path,
            query: r.query,
            status: r.status,
            duration_ms: r.duration_ms,
            bytes: r.bytes,
            ip: r.ip,
            user_agent: r.user_agent,
            referer: r.referer,
            answered_by,
        })
        .collect())
}

/// Requests of a service, the newest first. `next` leads to older ones.
pub async fn page(app: &App, service_id: &str, f: &Filter) -> sqlx::Result<Value> {
    let limit = f.limit.unwrap_or(100).clamp(1, 500);
    let like = f.path.as_ref().map(|p| format!("%{}%", p.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    let mut rows: Vec<Kept> = sqlx::query_as(
        "select id, service_id, time, hostname, method, path, query, status, duration_ms, bytes, ip, user_agent, referer, upstream, server_id from request_log
         where service_id = $1 and ($2::int[] is null or status / 100 = any($2)) and ($3::text is null or path ilike $3) and ($4::text is null or method = $4)
           and ($5::timestamptz is null or time >= $5) and ($6::timestamptz is null or time < $6) and ($7::timestamptz is null or (time, id) < ($7, $8)) order by time desc, id desc limit $9",
    )
    .bind(service_id)
    .bind(Some(&f.statuses).filter(|s| !s.is_empty()))
    .bind(like)
    .bind(&f.method)
    .bind(f.from)
    .bind(f.to)
    .bind(f.before.map(|b| b.0))
    .bind(f.before.map(|b| b.1))
    .bind(limit + 1)
    .fetch_all(&app.db)
    .await?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    // To the microsecond, as the database has it: a page must not start in the middle of a millisecond.
    let next = rows.last().filter(|_| more).map(|r| format!("{}_{}", r.time.to_rfc3339_opts(SecondsFormat::Micros, true), r.id));
    Ok(json!({ "requests": shown(app, rows).await?, "next": next }))
}

/// Which server answered, and which replica. A copy on another server is reached at its private address; all else ran
/// where the proxy is.
async fn answered_by(app: &App, rows: &[Kept]) -> sqlx::Result<Vec<Option<String>>> {
    let address = |r: &Kept| -> Option<String> {
        let up = r.upstream.as_deref()?;
        if let Some(c) = regex!(r"serve-link-(\d+)-(\d+)-(\d+)-(\d+)").captures(up) {
            return Some(format!("{}.{}.{}.{}", &c[1], &c[2], &c[3], &c[4]));
        }
        regex!(r"^(10\.24[01]\.\d+\.\d+)(?::\d+)?$").captures(up).map(|c| c[1].to_owned())
    };
    let ips: HashSet<String> = rows.iter().filter_map(address).collect();
    let copies: HashMap<String, (String, usize)> = if ips.is_empty() {
        HashMap::new()
    } else {
        let all: Vec<(String, String)> = sqlx::query_as("select ip, key from mesh_address where ip = any($1)").bind(ips.into_iter().collect::<Vec<_>>()).fetch_all(&app.db).await?;
        all.into_iter().filter_map(|(ip, key)| parse_copy(&key).map(|(_, server, slot)| (ip, (server.to_owned(), slot)))).collect()
    };
    let ids: HashSet<&String> = rows.iter().filter_map(|r| r.server_id.as_ref()).chain(copies.values().map(|c| &c.0)).collect();
    let names: HashMap<String, String> = sqlx::query_as::<_, (String, String)>("select id, name from server where id = any($1)")
        .bind(ids.into_iter().collect::<Vec<_>>())
        .fetch_all(&app.db)
        .await?
        .into_iter()
        .collect();
    Ok(rows
        .iter()
        .map(|r| {
            if let Some((server, slot)) = address(r).and_then(|ip| copies.get(&ip)) {
                return Some(format!("{}, replica {slot}", names.get(server).map_or("Another server", String::as_str)));
            }
            let server = names.get(r.server_id.as_ref()?)?;
            // A replica here has the name <slug>-<deployment>-<number>.
            let replica = r.upstream.as_deref().and_then(|u| regex!(r"-[a-z0-9]{6}-(\d+):\d+$").captures(u)).map(|c| c[1].to_owned());
            Some(replica.map_or_else(|| server.clone(), |n| format!("{server}, replica {n}")))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        let a = Access::read(
            r#"{"t":"2027-01-01T10:00:00+00:00","h":"a.test","m":"GET","u":"/x?y","s":200,"rt":0.012,"b":5,"ip":"1.2.3.4","ua":"curl","ref":"","up":"172.18.0.5:80"}"#,
        )
        .unwrap();
        assert_eq!((a.host.as_str(), a.status, a.took, a.upstream.as_str(), a.time.timestamp()), ("a.test", 200, 0.012, "172.18.0.5:80", 1_798_797_600));
        let c = Access::read(r#"{"ts":1798797600.5,"request":{"host":"a.test:8443","uri":"/","method":"POST","client_ip":"9.9.9.9","headers":{"User-Agent":["x"]}},"status":502,"size":1,"duration":1.5}"#).unwrap();
        assert_eq!((c.host.as_str(), c.status, c.agent.as_str(), c.ip.as_str(), c.time.timestamp_subsec_millis()), ("a.test", 502, "x", "9.9.9.9", 500));
        let t = Access::read(r#"{"RequestHost":"a.test:80","RequestPath":"/p","DownstreamStatus":301,"Duration":2000000,"StartUTC":"2027-01-01T10:00:00.5Z","request_User-Agent":"y","ServiceAddr":"web-abc123-1:80"}"#).unwrap();
        assert_eq!((t.host.as_str(), t.status, t.took, t.upstream.as_str()), ("a.test", 301, 0.002, "web-abc123-1:80"));
        assert!(Access::read("not json").is_none() && Access::read("{}").is_none());
    }

    #[test]
    fn keeping() {
        let config = json!({ "enabled": true, "statuses": [4, 5], "days": 3, "ips": false });
        let own = Keeper::of("s", "p", "o", Some(&config));
        let all = Keepers(HashMap::from([("*.a.test".to_owned(), own.clone()), ("b.a.test".to_owned(), None)]));
        assert!(all.of("x.A.test").is_some() && all.of("b.a.test").is_none() && all.of("a.test").is_none() && all.of("x.y.a.test").is_none());
        let a = Access {
            status: 404,
            uri: "/reset?token=x".into(),
            host: "X.a.test".into(),
            took: 0.0125,
            ip: "1.2.3.4".into(),
            referer: "https://a.test/in?secret#x".into(),
            upstream: "a:80, serve-proxy-pages:80".into(),
            ..Access::default()
        };
        let k = kept(&a, own.as_ref().unwrap(), "local").unwrap();
        assert_eq!(
            (k.path.as_str(), k.query, k.ip, k.referer.as_deref(), k.upstream.as_deref(), k.duration_ms),
            ("/reset", true, None, Some("https://a.test/in"), Some("a:80"), 13)
        );
        assert!(kept(&Access { status: 200, ..a }, own.as_ref().unwrap(), "local").is_none());
        let f = Filter::read(|k| {
            Some(match k {
                "status" => "4xx, 5,9",
                "from" => "1700000000",
                "before" => "2027-01-01T00:00:00.123456Z_7",
                _ => "",
            })
        });
        assert_eq!((f.statuses, f.from.unwrap().timestamp(), f.before.unwrap().1, f.path), (vec![4, 5], 1_700_000_000, 7, None));
    }
}
