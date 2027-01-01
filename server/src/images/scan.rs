//! Known security holes in the images a service runs, found by Grype. Servers ask for it, because the list of holes
//! takes 4 GB.
//!
//! The scanner reads files that strangers put in an image, and comes from outside itself. So it gets the image as a
//! file and never reaches Docker, and it has no network while it scans. Its image has a digest: a tag that someone
//! replaces later never runs here.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::Duration,
};

use anyhow::bail;
use bollard::models::ContainerSummary;
use chrono::{TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::{
    App, Shared,
    common::ids::new_id,
    dashboard::Service,
    docker::{self, label},
    machine::{Machine, Options, sh},
    notify::{Event, notify_later},
    worker::queue::{Job, enqueue},
};

const SCANNER: &str = "anchore/grype:v0.124.0@sha256:4a04a5aa499cf7b31034a7a64adc098d642ab35b76535db878503dfacf8e9a77";
/// Room for a new list beside the old one.
const LIST: u64 = 9_000_000_000;
const TEMPLATE: &str = r#"{{- range .Matches }}{{ dict "id" .Vulnerability.ID "sev" .Vulnerability.Severity "pkg" .Artifact.Name "ver" .Artifact.Version "type" .Artifact.Type "state" .Vulnerability.Fix.State "fix" .Vulnerability.Fix.Versions "url" .Vulnerability.DataSource | toJson }}
{{ end }}"#;
const SEVERITIES: [&str; 5] = ["critical", "high", "medium", "low", "unknown"];

/* What it finds */

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    id: String,
    severity: String,
    package: String,
    version: String,
    /// Where the package is from: apk, deb, npm.
    r#type: String,
    /// Versions without the hole.
    fixed_in: Vec<String>,
    url: Option<String>,
}

impl Finding {
    /// Worth a message: bad, and there is a version that mends it.
    fn is_serious(&self) -> bool {
        !self.fixed_in.is_empty() && matches!(self.severity.as_str(), "critical" | "high")
    }
}

/// The scanner's lines: the worst first, those with a fix before others, each hole of a package once.
fn parse(output: &str) -> anyhow::Result<Vec<Finding>> {
    let mut found: BTreeMap<(String, String, String), Finding> = BTreeMap::new();
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        let m: Value = serde_json::from_str(line)?;
        let text = |key: &str| m[key].as_str().map_or_else(|| m[key].to_string(), str::to_owned);
        let severity = text("sev").to_lowercase();
        let severity = match severity.as_str() {
            // What distributions call a hole that is not worth mending.
            "negligible" => "low",
            s if SEVERITIES.contains(&s) => s,
            _ => "unknown",
        };
        let url = text("url");
        let f = Finding {
            id: text("id"),
            severity: severity.into(),
            package: text("pkg"),
            version: text("ver"),
            r#type: text("type"),
            fixed_in: m["fix"].as_array().filter(|_| m["state"] == "fixed").into_iter().flatten().filter_map(|v| v.as_str()).filter(|v| !v.is_empty()).map(str::to_owned).collect(),
            // The list was downloaded: only web addresses become links.
            url: Some(url).filter(|u| u.starts_with("https://") || u.starts_with("http://")),
        };
        found.insert((f.package.clone(), f.id.clone(), f.version.clone()), f);
    }
    let rank = |f: &Finding| (SEVERITIES.iter().position(|s| *s == f.severity), f.fixed_in.is_empty());
    let mut all: Vec<Finding> = found.into_values().collect();
    all.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.package.to_lowercase().cmp(&b.package.to_lowercase())).then_with(|| a.id.cmp(&b.id)));
    Ok(all)
}

fn counts(all: &[Finding]) -> Value {
    let mut out = json!({ "critical": 0, "high": 0, "medium": 0, "low": 0, "unknown": 0, "fixable": 0, "urgent": 0 });
    let mut add = |key: &str| out[key] = json!(out[key].as_i64().unwrap_or_default() + 1);
    for f in all {
        add(&f.severity);
        if !f.fixed_in.is_empty() {
            add("fixable");
            if f.severity == "critical" {
                add("urgent");
            }
        }
    }
    out
}

/// Serious ones that were not there at the look before.
fn fresh<'a>(before: &[Finding], now: &'a [Finding]) -> Vec<&'a Finding> {
    let known: HashSet<(&str, &str)> = before.iter().filter(|f| f.is_serious()).map(|f| (f.id.as_str(), f.package.as_str())).collect();
    now.iter().filter(|f| f.is_serious() && !known.contains(&(f.id.as_str(), f.package.as_str()))).collect()
}

/* The scan */

fn dir(m: &Machine) -> String {
    m.path("image-scan")
}

async fn need_room(m: &Machine, bytes: u64, what: &str) -> anyhow::Result<()> {
    let out = m.run(&format!("df -Pk {} | tail -1 | awk '{{print $4}}'", sh(&dir(m)))).await?;
    let gb = |n: u64| n as f64 / 1e9;
    match out.stdout.trim().parse::<u64>().map(|kb| kb * 1024) {
        Ok(free) if out.code == 0 && free > 0 && free < bytes => bail!("{} has {:.1} GB free. {what} needs {:.1} GB.", m.row.name, gb(free), gb(bytes)),
        _ => Ok(()),
    }
}

fn last_line(text: &str) -> String {
    let line = text.trim().lines().last().unwrap_or_default();
    // Colors.
    let plain = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("the pattern is valid").replace_all(line, "").into_owned();
    if plain.is_empty() { "no message".into() } else { plain.chars().take(300).collect() }
}

/// Runs the scanner with nothing but its list and what `flags` give it.
async fn scanner(m: &Machine, flags: &str, args: &str, minutes: u64) -> anyhow::Result<crate::machine::Output> {
    let name = format!("serve-image-scan-{}", &new_id()[..8]);
    let env = ["HOME=/scan", "TMPDIR=/scan", "GRYPE_DB_CACHE_DIR=/db", "GRYPE_DB_AUTO_UPDATE=false", "GRYPE_DB_VALIDATE_AGE=false", "GRYPE_CHECK_FOR_APP_UPDATE=false"]
        .map(|e| format!("-e {e}"))
        .join(" ");
    let command = format!(
        "docker run --rm --name {name} --label {}=true --label {}=image-scan --user \"$(id -u):$(id -g)\" --read-only --cap-drop ALL --security-opt no-new-privileges --memory 2g --cpus 1 --pids-limit 256 {env} -v {}:/db {flags} {SCANNER} {args}",
        label::MANAGED,
        label::KIND,
        sh(&format!("{}/db", dir(m)))
    );
    let done = m.run_with(&command, Options { limit: Some(Duration::from_secs(minutes * 60)), keep: 256 * 1024 * 1024, ..Options::default() }).await;
    let _ = docker::remove_now(&m.docker, &name).await;
    done
}

/// The scanner and today's list. When a new list cannot be had, the one from before stays in use.
async fn prepare(m: &Machine) -> anyhow::Result<()> {
    let dir = dir(m);
    docker::need_image(&m.docker, SCANNER).await?;
    m.make_dir(&format!("{dir}/db")).await?;
    m.make_dir(&format!("{dir}/jobs")).await?;
    // What a scan that was cut off left.
    for left in m.list(&format!("{dir}/jobs")).await.unwrap_or_default() {
        let _ = m.remove(&format!("{dir}/jobs/{left}")).await;
    }
    let stamp = m.stat(&format!("{dir}/updated")).await?;
    if stamp.as_ref().is_some_and(|s| Utc::now() - s.modified < TimeDelta::days(1)) {
        return Ok(());
    }
    let update = async {
        need_room(m, LIST, "Updating the list of known holes").await?;
        let work = format!("{dir}/jobs/update");
        m.make_dir(&work).await?;
        let out = scanner(m, &format!("-v {}:/scan", sh(&work)), "db update", 30).await;
        let _ = m.remove(&work).await;
        let out = out?;
        if out.code != 0 {
            bail!("The list of known holes could not be downloaded: {}", last_line(&out.stderr));
        }
        m.write(&format!("{dir}/updated"), crate::instance::now_iso(), None).await.map(drop)
    };
    match update.await {
        Err(e) if stamp.is_none() => Err(e),
        _ => Ok(()),
    }
}

async fn scan_image(m: &Machine, image: &str) -> anyhow::Result<Vec<Finding>> {
    let work = format!("{}/jobs/{}", dir(m), new_id());
    let size = m.docker.inspect_image(image).await?.size.and_then(|s| u64::try_from(s).ok()).unwrap_or_default();
    need_room(m, size * 3 + 500_000_000, "Scanning this image").await?;
    m.make_dir(&work).await?;
    let scan = async {
        m.write(&format!("{work}/out.tmpl"), TEMPLATE, None).await?;
        let save = format!("docker save -o {} {}", sh(&format!("{work}/image.tar")), sh(image));
        let saved = m.run_with(&save, Options { limit: Some(Duration::from_secs(20 * 60)), ..Options::default() }).await?;
        if saved.code != 0 {
            bail!("The image could not be read: {}", last_line(&saved.stderr));
        }
        let out = scanner(m, &format!("--network none -v {}:/scan", sh(&work)), "docker-archive:/scan/image.tar -o template -t /scan/out.tmpl", 30).await?;
        match out.code {
            0 => parse(&out.stdout),
            code => {
                // A list that is broken stays broken: the next scan gets a new one.
                let _ = m.remove(&format!("{}/updated", dir(m))).await;
                bail!(if code == 137 { "The scanner ran out of memory or time.".into() } else { format!("The scanner failed: {}", last_line(&out.stderr)) })
            }
        }
    };
    let done = scan.await;
    let _ = m.remove(&work).await;
    done
}

struct Running {
    part: String,
    reference: String,
    image: String,
}

/// One image for an app or a database, one for each part of a stack.
async fn running(m: &Machine, s: &Service) -> anyhow::Result<Vec<Running>> {
    let of = |c: &ContainerSummary, key: &str| c.labels.as_ref().and_then(|l| l.get(key)).cloned();
    let mut out: BTreeMap<String, Running> = BTreeMap::new();
    for c in docker::of_service(&m.docker, &s.id, false).await? {
        let counts = match s.r#type.as_str() {
            "app" => of(&c, label::DEPLOYMENT) == s.current_deployment_id,
            "database" => of(&c, label::KIND).as_deref() == Some("database"),
            _ => true,
        };
        if counts {
            let part = of(&c, "com.docker.compose.service").filter(|_| s.r#type == "compose").unwrap_or_default();
            out.insert(part.clone(), Running { part, reference: c.image.unwrap_or_default(), image: c.image_id.unwrap_or_default() });
        }
    }
    Ok(out.into_values().collect())
}

/// Scans what a service runs now: the job "image.scan". One that fails keeps the last result, with the reason.
pub async fn scan(app: &Shared, id: &str) -> anyhow::Result<()> {
    let Some(s) = Service::load(&app.db, id).await? else { return Ok(()) };
    let on: bool = sqlx::query_scalar("select image_scan from server where id = $1").bind(&s.server_id).fetch_one(&app.db).await?;
    let m = app.machine(&s.server_id).await?;
    let images = if on { running(&m, &s).await? } else { Vec::new() };
    if images.is_empty() {
        return Ok(());
    }
    let parts: Vec<&str> = images.iter().map(|i| i.part.as_str()).collect();
    sqlx::query("delete from image_scan where service_id = $1 and compose_service <> all($2)").bind(id).bind(parts).execute(&app.db).await?;
    let blocked = prepare(&m).await.err().map(|e| format!("{e:#}"));
    let before: HashMap<String, Value> =
        sqlx::query_as::<_, (String, Value)>("select compose_service, findings from image_scan where service_id = $1").bind(id).fetch_all(&app.db).await?.into_iter().collect();
    let mut seen: HashMap<&str, Vec<Finding>> = HashMap::new();
    let (mut total, mut lines) = (0, Vec::new());
    for i in &images {
        let found = match (&blocked, seen.get(i.image.as_str())) {
            (Some(why), _) => Err(anyhow::anyhow!(why.clone())),
            (None, Some(known)) => Ok(known.clone()),
            (None, None) => scan_image(&m, &i.image).await,
        };
        match found {
            Err(e) => {
                sqlx::query(
                    "insert into image_scan (id, service_id, compose_service, ref, image_id, tried_at, error) values ($1, $2, $3, $4, $5, now(), $6)
                     on conflict (service_id, compose_service) do update set tried_at = now(), error = excluded.error",
                )
                .bind(new_id())
                .bind(id)
                .bind(&i.part)
                .bind(&i.reference)
                .bind(&i.image)
                .bind(format!("{e:#}"))
                .execute(&app.db)
                .await?;
            }
            Ok(all) => {
                sqlx::query(
                    "insert into image_scan (id, service_id, compose_service, ref, image_id, tried_at, scanned_at, findings, counts, error) values ($1, $2, $3, $4, $5, now(), now(), $6, $7, null)
                     on conflict (service_id, compose_service) do update set ref = excluded.ref, image_id = excluded.image_id, tried_at = now(), scanned_at = now(), findings = excluded.findings,
                       counts = excluded.counts, error = null",
                )
                .bind(new_id())
                .bind(id)
                .bind(&i.part)
                .bind(&i.reference)
                .bind(&i.image)
                .bind(serde_json::to_value(&all)?)
                .bind(counts(&all))
                .execute(&app.db)
                .await?;
                let old: Vec<Finding> = before.get(&i.part).cloned().and_then(|f| serde_json::from_value(f).ok()).unwrap_or_default();
                let new = fresh(&old, &all);
                if !new.is_empty() {
                    total += new.len();
                    if !i.part.is_empty() {
                        lines.push(format!("{}:", i.part));
                    }
                    lines.extend(new.iter().take(5).map(|f| format!("{} ({}) in {} {}, fixed in {}", f.id, f.severity, f.package, f.version, f.fixed_in[0])));
                    if new.len() > 5 {
                        lines.push(format!("and {} more", new.len() - 5));
                    }
                }
                seen.insert(&i.image, all);
            }
        }
    }
    if total > 0 {
        let e = Event {
            title: format!("{total} serious security {} with a fix in {}", if total == 1 { "hole" } else { "holes" }, s.name),
            body: lines.join("\n"),
            url: Some(format!("{}/security", s.href())),
            service_id: Some(s.id.clone()),
            ..Event::default()
        };
        notify_later(app, s.organization_id.clone(), "service.vulnerable", e);
    }
    Ok(())
}

/// Queues a scan, one at a time for each server. One that waits already is enough. False: the server has them off.
pub async fn queue(app: &App, id: &str) -> sqlx::Result<bool> {
    let server: Option<String> =
        sqlx::query_scalar("select v.id from service s join server v on v.id = s.server_id where s.id = $1 and v.image_scan").bind(id).fetch_optional(&app.db).await?;
    let Some(server) = server else { return Ok(false) };
    let waits: bool =
        sqlx::query_scalar("select exists (select 1 from job where type = 'image.scan' and status = 'pending' and payload->>'serviceId' = $1)").bind(id).fetch_one(&app.db).await?;
    if !waits {
        enqueue(&app.db, Job { kind: "image.scan", payload: json!({ "serviceId": id }), key: Some(&format!("image-scan:{server}")), ..Job::default() }).await?;
    }
    Ok(true)
}

/// Services that run and were never scanned, or a week ago.
pub async fn queue_due(app: &App) -> sqlx::Result<()> {
    let due: Vec<String> = sqlx::query_scalar(
        "select distinct s.id from service s join server v on v.id = s.server_id left join image_scan i on i.service_id = s.id
         where v.image_scan and v.status = 'ready' and s.status = 'running' and s.parent_service_id is null and (i.id is null or i.tried_at < now() - interval '7 days')",
    )
    .fetch_all(&app.db)
    .await?;
    for id in due {
        queue(app, &id).await?;
    }
    Ok(())
}

/// Scans are off: the list and the results go. The scanner's image goes with the next cleanup.
pub async fn turn_off(db: &PgPool, m: &Machine) -> anyhow::Result<()> {
    sqlx::query("delete from image_scan where service_id in (select id from service where server_id = $1)").bind(&m.row.id).execute(db).await?;
    m.remove(&dir(m)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findings() {
        let out = r#"{"id":"CVE-1","sev":"High","pkg":"b","ver":"1","type":"apk","state":"fixed","fix":["2"],"url":"https://x"}
{"id":"CVE-2","sev":"Negligible","pkg":"a","ver":"1","type":"apk","state":"unknown","fix":[],"url":"javascript:x"}
{"id":"CVE-3","sev":"Critical","pkg":"c","ver":"1","type":"apk","state":"not-fixed","fix":["3"],"url":""}
{"id":"CVE-1","sev":"High","pkg":"b","ver":"1","type":"apk","state":"fixed","fix":["2"],"url":"https://x"}

"#;
        let all = parse(out).unwrap();
        assert_eq!(all.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["CVE-3", "CVE-1", "CVE-2"]);
        assert_eq!((all[2].severity.as_str(), &all[2].url, all[0].fixed_in.len()), ("low", &None, 0));
        assert_eq!(counts(&all), json!({ "critical": 1, "high": 1, "medium": 0, "low": 1, "unknown": 0, "fixable": 1, "urgent": 0 }));
        assert_eq!((fresh(&[], &all).len(), fresh(&all, &all).len()), (1, 0));
    }
}
