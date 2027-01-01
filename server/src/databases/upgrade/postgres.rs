//! A new major version of PostgreSQL gets a full dump of the old one: databases, users and rights.

use std::collections::BTreeSet;

use anyhow::{Context, bail};
use bollard::models::ContainerInspectResponse;
use futures_util::StreamExt;

use super::{
    Filling, Plan, Side, Switched, check_copyable, create_filling, data_volume, difference, env_of, give_up, id_of, image_of, keep_setting, lines, many, pipe, runs, switch_over,
};
use crate::{
    dashboard::Service,
    databases::{commands::pg_name, container::creds},
    deploy::{Run, size, volumes},
    docker,
    engines::sh,
    machine::Machine,
};

/// What a database holds, one line each: the same on both versions when the copy is complete.
const INVENTORY: &str = include_str!("../../../data/databases/inventory-postgres.sql");
const READY: &str = "pg_isready -q -h 127.0.0.1";

impl Side {
    async fn query(&self, database: &str, sql: &str) -> anyhow::Result<String> {
        let said = self.run(&format!("printf '%s' {} | psql -X -A -t -q -v ON_ERROR_STOP=1 -d {}", sh(sql), sh(&pg_name(database)))).await?;
        Ok(said.trim().to_owned())
    }

    async fn databases(&self) -> anyhow::Result<Vec<String>> {
        let said = self.query("postgres", "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY datname COLLATE \"C\"").await?;
        Ok(lines(&said).map(str::to_owned).collect())
    }
}

struct Held {
    text: String,
    databases: usize,
    tables: u64,
    rows: u64,
}

/// Everything both versions must agree on.
async fn inventory(s: &Side) -> anyhow::Result<Held> {
    let databases = s.databases().await?;
    let mut text = s.query("postgres", "SELECT 'role ' || rolname FROM pg_roles WHERE rolname !~ '^pg_' ORDER BY 1").await? + "\n";
    text += &s
        .query(
            "postgres",
            "SELECT 'database ' || datname || ' ' || pg_encoding_to_char(encoding) || ' ' || datcollate FROM pg_database WHERE NOT datistemplate AND datname <> 'postgres' ORDER BY 1",
        )
        .await?;
    let (mut tables, mut rows) = (0, 0);
    for name in &databases {
        for l in lines(&s.query(name, INVENTORY).await?) {
            if l.starts_with("rows ") {
                tables += 1;
                rows += l.rsplit(' ').next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
            }
            text += &format!("\n{name}: {l}");
        }
    }
    Ok(Held { text, databases: databases.len(), tables, rows })
}

/// The major version whose data a container holds, running or not. None: it has none yet.
async fn data_major(m: &Machine, container: &str, dir: &str) -> anyhow::Result<Option<u32>> {
    let options = bollard::query_parameters::DownloadFromContainerOptionsBuilder::default().path(&format!("{dir}/PG_VERSION")).build();
    let mut parts = m.docker.download_from_container(container, Some(options)).boxed();
    let mut tar = Vec::new();
    while let Some(part) = parts.next().await {
        match part {
            Ok(part) => tar.extend_from_slice(&part),
            Err(e) if docker::status(&e) == Some(404) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
    let mut archive = tar::Archive::new(tar.as_slice());
    let Some(entry) = archive.entries()?.next() else { return Ok(None) };
    let mut text = String::new();
    std::io::Read::read_to_string(&mut entry?, &mut text)?;
    Ok(text.trim().split('.').next().and_then(|v| v.parse().ok()))
}

pub(super) async fn upgrade(run: &Run, m: &Machine, s: &mut Service, plan: &Plan, old: ContainerInspectResponse, names: &[String]) -> anyhow::Result<Option<Switched>> {
    let d = &m.docker;
    let new_dir = plan.env.get("PGDATA").cloned().unwrap_or_default();
    let old_dir = env_of(&old, "PGDATA").map_or_else(|| new_dir.clone(), str::to_owned);
    let env = d.inspect_image(&plan.image).await?.config.and_then(|c| c.env).unwrap_or_default();
    let to = env.iter().find_map(|e| e.strip_prefix("PG_MAJOR=")).and_then(|v| v.split('.').next()?.parse::<u32>().ok());
    let (Some(to), Some(from)) = (to, data_major(m, id_of(&old), &old_dir).await?) else { return Ok(None) };
    if to == from {
        return Ok(None);
    }
    if to < from {
        keep_setting(&run.app, s, image_of(&old)).await?;
        bail!("The data is from PostgreSQL {from}, and PostgreSQL {to} cannot open it. Nothing was changed: the database stays on {from}.");
    }
    run.log.step(format!("Upgrading the data from PostgreSQL {from} to {to}"));
    match copy(run, m, s, plan, &old, names, (from, to), (&old_dir, &new_dir)).await {
        Ok(done) => Ok(Some(done)),
        Err(e) => {
            give_up(run, m, s, image_of(&old), names).await?;
            Err(e)
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "both versions and what is between them")]
async fn copy(
    run: &Run,
    m: &Machine,
    s: &mut Service,
    plan: &Plan,
    old: &ContainerInspectResponse,
    names: &[String],
    (from, to): (u32, u32),
    (old_dir, new_dir): (&str, &str),
) -> anyhow::Result<Switched> {
    let log = &run.log;
    let c = creds(&run.app, s);
    let side = |container: &str| Side {
        docker: m.docker.clone(),
        container: container.to_owned(),
        // Nothing is lost when a copy is cut off: it is made anew.
        env: vec![format!("PGPASSWORD={}", c.password), format!("PGUSER={}", c.username), "PGOPTIONS=-c synchronous_commit=off".into()],
        password: c.password.clone(),
        cancel: run.cancel.clone(),
    };
    let a = side(id_of(old));
    check_copyable(&run.app, s).await?;
    if !runs(old) {
        a.start().await?;
    }
    a.wait_ready(&format!("PostgreSQL {from}"), READY, 3).await?;
    let mut extensions: BTreeSet<String> = BTreeSet::new();
    for name in a.databases().await? {
        extensions.extend(lines(&a.query(&name, "SELECT extname FROM pg_extension").await?).map(str::to_owned));
    }
    if extensions.contains("timescaledb") {
        bail!("This database uses TimescaleDB, which has its own upgrade steps. Serve cannot upgrade it.");
    }
    let logical = "SELECT (SELECT count(*) FROM pg_replication_slots WHERE slot_type = 'logical') + (SELECT count(*) FROM pg_subscription)";
    if a.query("postgres", logical).await? != "0" {
        bail!("This database uses logical replication, which a copy would break. Remove its slots and subscriptions first.");
    }
    let bytes: u64 = a.query("postgres", "SELECT sum(pg_database_size(oid)) FROM pg_database").await?.parse().context("The size of the data is not known")?;
    a.check_space(old_dir, bytes).await?;

    let volume = volumes::name(&s.slug, &format!("data-v{to}-{}", hex::encode(rand::random::<[u8; 3]>())));
    let mut env = plan.env.clone();
    // The dump makes the databases itself.
    env.insert("POSTGRES_DB".into(), "postgres".into());
    let fresh = create_filling(m, s, &plan.image, &env, plan.cmd.clone(), &plan.binds, &volume, Filling { old_names: names, ..Filling::default() }).await?;
    let b = side(&fresh);
    b.start().await?;
    b.wait_ready(&format!("PostgreSQL {to}"), READY, 3).await?;
    let available: BTreeSet<String> = lines(&b.query("postgres", "SELECT name FROM pg_available_extensions").await?).map(str::to_owned).collect();
    let missing: Vec<&str> = extensions.difference(&available).map(String::as_str).collect();
    if !missing.is_empty() {
        let (end, it) = if missing.len() > 1 { ("s", "them") } else { ("", "it") };
        bail!("{} does not have the extension{end} {}. Choose an image that has {it}.", plan.image, missing.join(", "));
    }

    log.step(format!("Copying {} (the database is offline until this is done)", size(bytes)));
    a.cut_off(old).await?;
    a.query("postgres", "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND backend_type = 'client backend'").await?;
    // The new version has the admin already: only its CREATE line goes, among the roles at the start.
    let role: String =
        format!("CREATE ROLE \"{}\";", c.username.replace('"', "\"\"")).chars().flat_map(|c| r"\/.*[]^$".contains(c).then_some('\\').into_iter().chain([c])).collect();
    let load = format!(r"LC_ALL=C sed -e '1,/^\\connect /{{' -e {} -e '}}' | psql -X -q -v ON_ERROR_STOP=1 -d postgres -o /dev/null", sh(&format!("/^{role}$/d")));
    pipe(&a, "pg_dumpall --quote-all-identifiers", &b, &load, "The data could not be read", &format!("PostgreSQL {to} did not take the data")).await?;
    // Settings a dump does not hold: ALTER SYSTEM, and who may connect how.
    let auto = a.run(&format!("cat {}", sh(&format!("{old_dir}/postgresql.auto.conf")))).await?;
    let skipped = |l: &str| ["#", "primary_", "recovery_", "restore_command"].iter().any(|p| l.trim_start().starts_with(p));
    let auto: String = lines(&auto).filter(|l| !skipped(l)).map(|l| format!("{l}\n")).collect();
    if !auto.is_empty() {
        b.feed(&format!("cat >> {}", sh(&format!("{new_dir}/postgresql.auto.conf"))), auto).await?;
    }
    let hba = a.run(&format!("cat {}", sh(&format!("{old_dir}/pg_hba.conf")))).await?;
    b.feed(&format!("cat > {}", sh(&format!("{new_dir}/pg_hba.conf"))), hba).await?;
    let keys = async |s: &Side, dir: &str| {
        let said = s.run(&format!(r"sed -n 's/^\([a-z_.]*\) *=.*/\1/p' {}", sh(&format!("{dir}/postgresql.conf")))).await?;
        anyhow::Ok(lines(&said).map(str::to_owned).collect::<BTreeSet<_>>())
    };
    let (known, had) = (keys(&b, new_dir).await?, keys(&a, old_dir).await?);
    let edited: Vec<&str> = had.difference(&known).map(String::as_str).collect();
    if !edited.is_empty() {
        log.line(format!("Note: postgresql.conf in the old data also sets {}. Add them under Configuration if you need them.", edited.join(", ")));
    }

    log.step("Checking the copy");
    // With the settings it will have.
    m.docker.restart_container(&fresh, Some(bollard::query_parameters::RestartContainerOptionsBuilder::default().t(120).build())).await?;
    b.wait_ready(&format!("PostgreSQL {to}"), READY, 3).await?;
    let (before, after) = tokio::try_join!(inventory(&a), inventory(&b))?;
    if let Some(what) = difference(&before.text, &after.text) {
        bail!("The copy is not the same as the original ({what}).");
    }
    log.line(format!("Both versions hold the same: {}, {}, {}", many(before.databases as u64, "database"), many(before.tables, "table"), many(before.rows, "row")));
    b.run("vacuumdb --all --analyze-only -q").await?;
    log.step(format!("Switching to PostgreSQL {to}"));
    b.stop(&format!("PostgreSQL {to}"), 120).await?;
    a.stop(&format!("PostgreSQL {from}"), 120).await?;
    debug_assert_ne!(data_volume(s), volume);
    switch_over(&run.app, m, s, old, &fresh, &volume, Vec::new()).await
}
