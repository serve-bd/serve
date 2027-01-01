//! MySQL, MariaDB and MongoDB upgrade their data in place, which cannot be taken back. So the old version stops,
//! its volume is copied file by file, and the new version upgrades the copy. A dump would lose more and take
//! longer.

use std::{collections::HashMap, time::Duration};

use anyhow::bail;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, HostConfig};
use regex::Regex;

use super::{
    Filling, Plan, Side, Switched, check_copyable, create_filling, data_volume, difference, give_up, id_of, image_of, keep_setting, kept_file, lines, many, mounted_files,
    remove_with_volumes, runs, step_name, switch_over,
};
use crate::{
    dashboard::Service,
    databases::{
        addons::instances,
        container::creds,
        engines::{engine, sh},
        plan::data_path,
        replicas::native_password_on,
    },
    deploy::{Run, container::aliases, size, volumes},
    docker::{self, label},
    machine::Machine,
    variables::vars::Vars,
};

const MY_INVENTORY: &str = include_str!("../../../data/databases/inventory-mysql.sql");
/// Statements that count each table's rows.
const MY_COUNTS: &str = include_str!("../../../data/databases/counts-mysql.sql");
const MONGO_INVENTORY: &str = include_str!("../../../data/databases/inventory-mongodb.js");
/// The servers' own accounts; a new version may add some.
const ACCOUNTS: &str = "User NOT IN ('mysql.sys', 'mysql.session', 'mysql.infoschema', 'mariadb.sys', 'PUBLIC')";
/// A set of one takes writes a moment after its start.
const WRITABLE: &str = r#"for (let i = 0; i < 60 && !db.hello().isWritablePrimary; i++) sleep(1000);
if (!db.hello().isWritablePrimary) throw new Error("the database did not become its replica set's primary");"#;
const OLD_DATA: &str = "/serve-old-data";

type Release = (u32, u32);

fn text(r: Release) -> String {
    format!("{}.{}", r.0, r.1)
}

/// The release a server names with --version. None: it is not this engine.
fn release_of(kind: &str, said: &str) -> Option<Release> {
    let is_maria = said.to_lowercase().contains("mariadb");
    if kind != "mongodb" && (kind == "mariadb") != is_maria {
        return None;
    }
    let pattern = if kind == "mongodb" { r"db version v(\d+)\.(\d+)" } else { r"\bVer (\d+)\.(\d+)" };
    let found = Regex::new(pattern).expect("the pattern is valid").captures(said)?;
    Some((found[1].parse().ok()?, found[2].parse().ok()?))
}

/// The release to upgrade to first. MySQL may reach its next long-term release, never pass it; MongoDB goes one
/// major release at a time; MariaDB always can.
fn between(kind: &str, from: Release, to: Release) -> Option<String> {
    const LONG_TERM: [Release; 4] = [(8, 0), (8, 4), (9, 7), (28, 4)];
    match kind {
        "mysql" => LONG_TERM.into_iter().find(|r| from < *r && *r < to).map(text),
        "mongodb" => (to.0 > from.0 + 1).then(|| (from.0 + 1).to_string()),
        _ => None,
    }
}

/// Runs the server's --version from an image, on nothing.
async fn release(m: &Machine, kind: &str, image: &str) -> anyhow::Result<Release> {
    let known = engine(kind).expect("the engine is known");
    let program = match kind {
        "mysql" => "mysqld",
        "mariadb" => "mariadbd",
        _ => "mongod",
    };
    let body = ContainerCreateBody {
        image: Some(image.into()),
        entrypoint: Some(vec![program.into()]),
        cmd: Some(vec!["--version".into()]),
        labels: Some(HashMap::from([(label::KIND.to_owned(), "helper".to_owned())])),
        host_config: Some(HostConfig { network_mode: Some("none".into()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let said = match docker::run_once(&m.docker, body, |_| {}).await {
        Ok((_, said)) => said,
        Err(e) => {
            let why = format!("{e:#}").to_lowercase();
            if !why.contains("executable file not found") && !why.contains("no such file") {
                return Err(e);
            }
            String::new()
        }
    };
    release_of(kind, &said).ok_or_else(|| anyhow::anyhow!("{image} does not run {}. Serve cannot change a database to another engine.", known.label))
}

fn tls_of(cmd: Option<&Vec<String>>) -> &'static str {
    if cmd.is_some_and(|c| c.iter().any(|a| a == "requireTLS")) { " --tls --tlsAllowInvalidCertificates" } else { "" }
}

/// One of the two versions, with how it is asked.
struct One<'a> {
    side: Side,
    kind: &'a str,
    tls: &'static str,
}

impl One<'_> {
    fn client(&self) -> &'static str {
        if self.kind == "mariadb" { "mariadb" } else { "mysql" }
    }

    fn ready(&self) -> String {
        match self.kind {
            "mongodb" => format!("mongosh --quiet --norc{} --eval 'db.adminCommand(\"ping\").ok' | grep -q 1", self.tls),
            "mariadb" => "mariadb-admin ping -h 127.0.0.1 -uroot --silent".into(),
            _ => "mysqladmin ping -h 127.0.0.1 -uroot --silent".into(),
        }
    }

    async fn sql(&self, statements: impl Into<bytes::Bytes>) -> anyhow::Result<String> {
        let said = self.side.feed(&format!("{} -uroot -N -B -r --default-character-set=utf8mb4", self.client()), statements).await?;
        Ok(said.trim().to_owned())
    }

    /// Runs a script as the admin, who signs in inside it: nothing secret is in the arguments.
    async fn mongo(&self, script: &str) -> anyhow::Result<String> {
        let whole = format!("const a = db.getSiblingDB(\"admin\"); a.auth(process.env.SERVE_USER, process.env.SERVE_PASSWORD);\n{script}\n;void 0;");
        Ok(self.side.run(&format!("mongosh --quiet --norc{} --eval {}", self.tls, sh(&whole))).await?.trim().to_owned())
    }

    async fn set_level(&self, r: Release) -> anyhow::Result<()> {
        let sure = if r.0 >= 7 { ", confirm: true" } else { "" };
        self.mongo(&format!("{WRITABLE}\na.adminCommand({{ setFeatureCompatibilityVersion: \"{}\"{sure} }});", text(r))).await.map(drop)
    }

    /// What it holds: the text, its tables and their rows.
    async fn inventory(&self) -> anyhow::Result<(String, u64, u64)> {
        let all = if self.kind == "mongodb" {
            self.mongo(MONGO_INVENTORY).await?
        } else {
            let counts = self.sql(MY_COUNTS).await?;
            format!("{}\n{}", self.sql(MY_INVENTORY).await?, self.sql(counts).await?)
        };
        let rows: Vec<u64> = lines(&all).filter(|l| l.starts_with("rows ")).map(|l| l.rsplit(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0)).collect();
        let sum = rows.iter().sum();
        Ok((all, rows.len() as u64, sum))
    }
}

pub(super) async fn upgrade(run: &Run, m: &Machine, s: &mut Service, plan: &Plan, old: ContainerInspectResponse, names: &[String]) -> anyhow::Result<Option<Switched>> {
    let d = &m.docker;
    let kind = s.database()["engine"].as_str().unwrap_or_default().to_owned();
    let label = engine(&kind).map_or("", |e| e.label.as_str());
    let old_image = old.image.clone().unwrap_or_default();
    if Some(&old_image) == d.inspect_image(&plan.image).await?.id.as_ref() {
        return Ok(None);
    }
    let releases = async { tokio::try_join!(release(m, &kind, &old_image), release(m, &kind, &plan.image)) };
    let (from, to) = match releases.await {
        Ok(both) => both,
        Err(e) => {
            keep_setting(&run.app, s, image_of(&old)).await?;
            return Err(e);
        }
    };
    if from == to {
        return Ok(None);
    }
    let c = creds(&run.app, s);
    let env = if kind == "mongodb" { vec![format!("SERVE_USER={}", c.username), format!("SERVE_PASSWORD={}", c.password)] } else { vec![format!("MYSQL_PWD={}", c.password)] };
    let one = |container: &str, tls| One {
        side: Side { docker: d.clone(), container: container.to_owned(), env: env.clone(), password: c.password.clone(), cancel: run.cancel.clone() },
        kind: &kind,
        tls,
    };
    let a = one(id_of(&old), tls_of(old.config.as_ref().and_then(|c| c.cmd.as_ref())));
    if to < from {
        // Going back is fine only when the version in between never ran: its data is still of the old release.
        let works = kind == "mariadb"
            || async {
                if !runs(&old) {
                    a.side.start().await?;
                }
                a.side.wait_ready(label, &a.ready(), 3).await
            }
            .await
            .is_ok();
        run.cancel.check()?;
        if !works {
            return Ok(None);
        }
        keep_setting(&run.app, s, image_of(&old)).await?;
        bail!("The data is from {label} {}, and {label} {} cannot open it. Nothing was changed: the database stays on {0}.", text(from), text(to));
    }
    if let Some(first) = between(&kind, from, to) {
        keep_setting(&run.app, s, image_of(&old)).await?;
        bail!("{label} {} cannot go straight to {}. Upgrade to {first} first.", text(from), text(to));
    }
    run.log.step(format!("Upgrading the data from {label} {} to {}", text(from), text(to)));
    let done = copy(run, m, s, plan, &old, names, (from, to), &a, &one).await;
    for f in mounted_files(plan) {
        m.remove(&format!("{}.upgrade", f.path)).await?;
    }
    match done {
        Ok(done) => Ok(Some(done)),
        Err(e) => {
            give_up(run, m, s, image_of(&old), names).await?;
            Err(e)
        }
    }
}

/// Everything that would break after the switch is refused before anything is touched.
async fn check_mysql(a: &One<'_>, plan: &Plan, to: Release) -> anyhow::Result<()> {
    if !a.sql("SHOW REPLICA STATUS;").await?.is_empty() {
        bail!("This database follows another one. Stop its replication first.");
    }
    if !a.sql("XA RECOVER;").await?.is_empty() {
        bail!("This database has unfinished XA transactions. Commit or roll them back first.");
    }
    let config: Vec<&str> = plan.cmd.iter().flatten().map(String::as_str).chain(plan.files.iter().map(|f| f.content.as_str())).collect();
    if a.kind != "mysql" || to < (8, 4) || (to.0 < 9 && native_password_on(&config.join("\n"))) {
        return Ok(());
    }
    let said = a.sql(format!("SELECT CONCAT(User, '@', Host) FROM mysql.user WHERE plugin = 'mysql_native_password' AND {ACCOUNTS};")).await?;
    let users: Vec<&str> = lines(&said).collect();
    if !users.is_empty() {
        let more = if users.len() > 5 { format!(" and {} more", users.len() - 5) } else { String::new() };
        bail!(
            "MySQL {} does not accept mysql_native_password, which {}{more} sign{} in with. Change to caching_sha2_password first.",
            text(to),
            users.iter().take(5).copied().collect::<Vec<_>>().join(", "),
            if users.len() == 1 { "s" } else { "" }
        );
    }
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "both versions and what is between them")]
async fn copy<'a>(
    run: &Run,
    m: &Machine,
    s: &mut Service,
    plan: &Plan,
    old: &ContainerInspectResponse,
    names: &[String],
    (from, to): (Release, Release),
    a: &One<'a>,
    one: &impl Fn(&str, &'static str) -> One<'a>,
) -> anyhow::Result<Switched> {
    let (d, log) = (&m.docker, &run.log);
    let kind = a.kind;
    let known = engine(kind).expect("the engine is known");
    let label = &known.label;
    let is_mongo = kind == "mongodb";
    let data = data_path(s.database()).trim_end_matches('/').to_owned();
    check_copyable(&run.app, s).await?;
    let old_volume = old.mounts.iter().flatten().find(|x| x.destination.as_deref() == Some(&data)).and_then(|x| x.name.clone());
    let Some(old_volume) = old_volume.filter(|v| *v == data_volume(s)) else { bail!("The data mount path changed too. Change it and the version in separate deploys.") };
    if is_mongo && !instances(s).is_empty() {
        bail!("Serve cannot upgrade MongoDB with read replicas. Turn them off, upgrade, then turn them on again.");
    }
    if !runs(old) {
        a.side.start().await?;
    }
    a.side.wait_ready(&format!("{label} {}", text(from)), &a.ready(), 3).await?;
    // Versions that open the copy before the new one.
    let mut steps: Vec<(String, Release)> = Vec::new();
    if is_mongo {
        let members = a.mongo(&format!("{WRITABLE}\nlet n = 1;\ntry {{ n = a.adminCommand({{ replSetGetConfig: 1 }}).config.members.length; }} catch {{}}\nprint(n);")).await?;
        if members != "1" {
            bail!("This database is in a replica set with other members. Remove them first.");
        }
        let level = a.mongo("print(a.adminCommand({ getParameter: 1, featureCompatibilityVersion: 1 }).featureCompatibilityVersion.version);").await?;
        if level != text(from) {
            steps.push((old.image.clone().unwrap_or_default(), from));
        }
        // MongoDB 8.3 opens data of 8.0, not of 7.0.
        if to.0 == from.0 + 1 && to.1 > 0 {
            steps.push((format!("{}:{}", known.image, text((to.0, 0))), (to.0, 0)));
        }
    } else {
        check_mysql(a, plan, to).await?;
    }
    let bytes = a.side.run(&format!("du -sk {} | cut -f1", sh(&data))).await?.trim().parse::<u64>().unwrap_or(0) * 1024;
    a.side.check_space(&data, bytes).await?;
    for (image, _) in &steps {
        if !docker::image_exists(d, image).await? {
            log.step(format!("Pulling {image}, which has to open the data in between"));
            run.cancel.or(log.lines(|lines| async move { docker::pull(d, image, None, None, Some(&lines)).await })).await?;
        }
    }

    let volume = volumes::name(&s.slug, &format!("data-v{}-{}", text(to), hex::encode(rand::random::<[u8; 3]>())));
    let files = mounted_files(plan);
    for f in &files {
        m.write(&format!("{}.upgrade", f.path), f.content.as_str(), Some(f.mode)).await?;
    }
    let moved = |b: &String| {
        let rest = files.iter().find_map(|f| Some(format!("{}.upgrade{}", f.path, b.strip_prefix(f.path.as_str()).filter(|r| r.starts_with(':'))?)));
        rest.unwrap_or_else(|| b.clone())
    };
    let mut hosts = aliases(&s.slug, s.hostname.as_deref());
    hosts.extend(names.iter().cloned());
    let mut cmd = plan.cmd.clone();
    if !is_mongo {
        // Its events would change the copy while it is checked.
        let mut own = cmd.unwrap_or_else(|| vec![if kind == "mariadb" { "mariadbd" } else { "mysqld" }.to_owned()]);
        own.push("--event-scheduler=OFF".into());
        cmd = Some(own);
    }
    let filling = || Filling { hosts: hosts.clone(), read_only_extras: true, old_names: names, ..Filling::default() };
    let binds: Vec<String> = plan.binds.iter().map(moved).collect();
    let fresh = create_filling(m, s, &plan.image, &plan.env, cmd, &binds, &volume, filling()).await?;
    let old_config = old.config.clone().unwrap_or_default();
    let old_env: Vars = old_config.env.unwrap_or_default().iter().filter_map(|e| e.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    let named = |first| Filling { name: Some(step_name(s)), first, ..filling() };

    log.step(format!("Copying {} (the database is offline until this is done)", size(bytes)));
    a.side.cut_off(old).await?;
    if is_mongo {
        // Documents that expire would make a difference.
        a.mongo("a.adminCommand({ setParameter: 1, ttlMonitorEnabled: false });").await?;
        let _ = a.mongo("try { a.adminCommand({ killAllSessions: [] }); } catch {}").await;
        run.cancel.check()?;
    } else {
        if a.sql("SELECT @@GLOBAL.event_scheduler;").await? == "ON" {
            a.sql("SET GLOBAL event_scheduler = OFF;").await?;
        }
        let others = a.sql("SELECT ID FROM information_schema.PROCESSLIST WHERE ID <> CONNECTION_ID() AND USER NOT IN ('system user', 'event_scheduler');").await?;
        for id in lines(&others).filter_map(|l| l.trim().parse::<u64>().ok()) {
            // It may have ended on its own.
            let _ = a.sql(format!("KILL {id};")).await;
            run.cancel.check()?;
        }
        a.sql("SET GLOBAL innodb_fast_shutdown = 1;").await?;
    }
    let before = a.inventory().await?;
    a.side.stop(&format!("{label} {}", text(from)), 600).await?;
    let old_image = old.image.clone().unwrap_or_default();
    let command = ["sh", "-c", &format!("cp -a {OLD_DATA}/. {} && sync", sh(&format!("{data}/")))].map(str::to_owned).into();
    let copier = create_filling(m, s, &old_image, &old_env, None, &[format!("{old_volume}:{OLD_DATA}:ro")], &volume, named(Some(command))).await?;
    d.start_container(&copier, None).await?;
    loop {
        let state = d.inspect_container(&copier, None).await?.state.unwrap_or_default();
        if state.running != Some(true) {
            match state.exit_code.unwrap_or(0) {
                0 => break,
                code => {
                    let said = docker::last_lines(d, &copier, 3).await?;
                    let said = said.trim();
                    bail!("The data could not be copied: {}", if said.is_empty() { format!("code {code}") } else { said.into() });
                }
            }
        }
        run.cancel.sleep(Duration::from_millis(500)).await?;
    }
    remove_with_volumes(d, &copier).await?;
    let own_dir = m.path(&format!("services/{}/", s.id));
    let old_binds: Vec<String> =
        old.host_config.as_ref().and_then(|h| h.binds.clone()).unwrap_or_default().into_iter().filter(|b| b.ends_with(":ro") && b.starts_with(&own_dir)).collect();
    for (image, release) in &steps {
        let what = format!("{label} {}", text(*release));
        log.line(format!("Preparing the copy with {what}"));
        let id = create_filling(m, s, image, &old_env, old_config.cmd.clone(), &old_binds, &volume, named(None)).await?;
        let c = one(&id, a.tls);
        c.side.start().await?;
        c.side.wait_ready(&what, &c.ready(), 60).await?;
        c.set_level(*release).await?;
        c.side.stop(&what, 600).await?;
        remove_with_volumes(d, &id).await?;
    }

    log.step(format!("Starting {label} {} on the copy", text(to)));
    let what = format!("{label} {}", text(to));
    let b = one(&fresh, tls_of(plan.cmd.as_ref()));
    b.side.start().await?;
    b.side.wait_ready(&what, &b.ready(), 60).await?;
    if is_mongo {
        b.mongo("a.adminCommand({ setParameter: 1, ttlMonitorEnabled: false });").await?;
        b.set_level(to).await?;
    }
    if kind == "mariadb" {
        b.side.run("mariadb-upgrade -uroot").await?;
    }
    log.step("Checking the copy");
    let after = b.inventory().await?;
    if let Some(what) = difference(&before.0, &after.0) {
        bail!("The copy is not the same as the original ({what}).");
    }
    let (table, row) = if is_mongo { ("collection", "document") } else { ("table", "row") };
    log.line(format!("Both versions hold the same: {}, {}", many(before.1, table), many(before.2, row)));
    log.step(format!("Switching to {what}"));
    b.side.stop(&what, 600).await?;
    run.cancel.check()?;
    let mut kept = Vec::new();
    for f in &files {
        // The old version needs its own again when the new one does not start.
        if m.exists(&f.path).await? {
            m.write(&kept_file(&f.path), m.read(&f.path).await?, Some(f.mode)).await?;
        } else {
            m.remove(&kept_file(&f.path)).await?;
        }
        kept.push(f.path.clone());
    }
    switch_over(&run.app, m, s, old, &fresh, &volume, kept).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases() {
        assert_eq!(release_of("mysql", "/usr/sbin/mysqld  Ver 8.4.2 for Linux on x86_64 (MySQL Community Server - GPL)"), Some((8, 4)));
        assert_eq!(release_of("mysql", "mariadbd  Ver 11.4.2-MariaDB"), None);
        assert_eq!(release_of("mariadb", "mariadbd  Ver 11.4.2-MariaDB-ubu2404 for debian-linux-gnu"), Some((11, 4)));
        assert_eq!(release_of("mongodb", "db version v8.0.4\nBuild Info"), Some((8, 0)));
        assert_eq!(between("mysql", (8, 0), (9, 7)).as_deref(), Some("8.4"));
        assert_eq!(between("mysql", (8, 4), (9, 7)), None);
        assert_eq!(between("mongodb", (7, 0), (9, 0)).as_deref(), Some("8"));
        assert_eq!(between("mariadb", (10, 11), (13, 0)), None);
    }
}
