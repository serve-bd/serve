//! Proof that a backup works: it is restored into a database of the same image that nobody uses and that has no
//! network, and what came back is counted.

use std::time::Duration;

use anyhow::{Context, bail};
use bollard::{
    models::{ContainerCreateBody, HostConfig},
    query_parameters::{CreateContainerOptionsBuilder, RemoveContainerOptionsBuilder},
};
use chrono::Utc;
use serde_json::json;

use super::{
    Backup, Journal,
    database::{Database, Options, Touched},
    restore::opened,
    take::engine_label,
    tell,
};
use crate::{
    App, Shared,
    common::ids,
    dashboard::Service,
    databases::{
        commands::Creds,
        container,
        engines::{engine, health_command},
        plan,
    },
    deploy::Cancel,
    docker::{
        self,
        exec::{self, How},
        label,
    },
    notify::Event,
};

const KIND: &str = "backup-test";
const READY: Duration = Duration::from_secs(180);

/// Prints what the restored copy holds, in a few words. The password has no quotes in it.
fn count(c: &Creds) -> String {
    let (pw, u) = (&c.password, &c.username);
    let my = |cli: &str| {
        format!(
            "MYSQL_PWD='{pw}' {cli} -uroot -N -e \"select count(*) from information_schema.tables where table_schema not in ('mysql','sys','information_schema','performance_schema')\" | sed 's/$/ tables/'"
        )
    };
    match c.engine.as_str() {
        "postgres" => format!(
            r#"export PGPASSWORD='{pw}'; for db in $(psql -X -Atq -U '{u}' -d postgres -c "select datname from pg_database where not datistemplate"); do psql -X -Atq -U '{u}' -d "$db" -c "select count(*) from information_schema.tables where table_schema not in ('pg_catalog','information_schema')" || exit 1; done | awk '{{ n += $1 }} END {{ print n " tables" }}'"#
        ),
        "mysql" => my("mysql"),
        "mariadb" => my("mariadb"),
        "mongodb" => format!(
            r#"mongosh --quiet -u '{u}' -p '{pw}' --authenticationDatabase admin --eval 'let n=0; db.adminCommand({{listDatabases:1}}).databases.forEach(d=>{{ if(!["admin","local","config"].includes(d.name)) n+=db.getSiblingDB(d.name).getCollectionNames().length }}); print(n + " collections")'"#
        ),
        cli @ ("redis" | "valkey") => format!("REDISCLI_AUTH='{pw}' {cli}-cli DBSIZE | sed 's/$/ keys/'"),
        "influxdb" => {
            format!(r#"INFLUX_TOKEN='{}' influx bucket list --hide-headers | awk -F'\t+' '$1 != "" && $2 !~ /^_/ {{ n++ }} END {{ print n + 0 " buckets" }}'"#, c.token)
        }
        _ => format!(
            "clickhouse-client --user '{u}' --password '{pw}' -q \"select count() from system.tables where database not in ('system','INFORMATION_SCHEMA','information_schema')\" | sed 's/$/ tables/'"
        ),
    }
}

async fn remove(d: &bollard::Docker, name: &str) {
    let _ = d.remove_container(name, Some(RemoveContainerOptionsBuilder::default().force(true).v(true).build())).await;
}

/// Goes with its data when it is dropped.
struct Copy {
    docker: bollard::Docker,
    name: String,
}

impl Drop for Copy {
    fn drop(&mut self) {
        let (d, name) = (self.docker.clone(), std::mem::take(&mut self.name));
        tokio::spawn(async move { remove(&d, &name).await });
    }
}

async fn tested(app: &App, cancel: &Cancel, b: &Backup, s: &Service, log: &Journal) -> anyhow::Result<String> {
    let cfg = s.database();
    let kind = engine(cfg["engine"].as_str().unwrap_or_default()).context("Only database backups can be tested.")?;
    let m = app.machine(&s.server_id).await?;
    let d = &m.docker;
    // Ones that an end of Serve left.
    for c in docker::of_kind(d, KIND).await.unwrap_or_default() {
        if c.created.is_some_and(|t| Utc::now().timestamp() - t > 3600) {
            remove(d, c.id.as_deref().unwrap_or_default()).await;
        }
    }
    let live = match container::of(d, s).await {
        Ok(id) => d.inspect_container(&id, None).await?.config.and_then(|c| c.image),
        Err(_) => None,
    };
    let image = live.unwrap_or_else(|| plan::image(cfg));
    let password = ids::random_of(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", 24);
    // InfluxDB's token comes from the settings; everything else that is secret is only for this.
    let creds = Creds { password: password.clone(), tls: false, ..container::creds(app, s) };
    log.line(&format!("Test: starting a throwaway {} ({image})", engine_label(&kind.engine))).await;
    let name = format!("serve-backup-test-{}", ids::new_id());
    let labels = [(label::MANAGED, "true"), (label::KIND, KIND), (label::SERVICE, &s.id)].map(|(k, v)| (k.to_owned(), v.to_owned()));
    let body = ContainerCreateBody {
        image: Some(image),
        env: Some(plan::env(&creds, cfg).into_iter().map(|(k, v)| format!("{k}={v}")).collect()),
        cmd: Some(plan::server(&kind.engine, &password).0).filter(|c| !c.is_empty()),
        labels: Some(labels.into()),
        host_config: Some(HostConfig { network_mode: Some("none".into()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let copy = Copy { docker: d.clone(), name };
    d.create_container(Some(CreateContainerOptionsBuilder::default().name(&copy.name).build()), body).await?;
    d.start_container(&copy.name, None).await?;
    let mut plain = cfg.clone();
    plain["tls"] = json!(null);
    let health = format!("{} >/dev/null 2>&1", health_command(&plain, &password));
    let ready = async {
        // Images that set themselves up start twice: it has to answer two times in a row.
        let mut good = 0;
        while good < 2 {
            let how = How { limit: Some(Duration::from_secs(10)), ..How::default() };
            good = if exec::run_with(d, &copy.name, &health, how).await.is_ok_and(|o| o.code == 0) { good + 1 } else { 0 };
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Ok(())
    };
    match tokio::time::timeout(READY, cancel.or(ready)).await {
        Ok(done) => done?,
        Err(_) => bail!("The throwaway database did not start within 3 minutes."),
    }
    let file = opened(app, b, s, None).await?;
    let backup = creds.backup();
    let to = Database::with(d.clone(), copy.name.clone(), creds, backup);
    log.line("Test: restoring").await;
    let o = Options { keep_names: true, ..Options::default() };
    to.restore(cancel, &file.file, &Journal::nowhere(app), &o, &Touched::new()).await?;
    if matches!(kind.engine.as_str(), "redis" | "valkey") {
        // It restarted to load the file.
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let out = exec::run_with(d, &copy.name, &count(&to.creds), How { limit: Some(Duration::from_secs(120)), ..How::default() }).await?;
    let said = out.text.trim().lines().last().unwrap_or_default().to_owned();
    if out.code != 0 || said.is_empty() {
        bail!("The restore ran, but the throwaway database did not answer afterwards.");
    }
    Ok(said)
}

/// Tests a backup and marks it.
pub async fn verify(app: &Shared, cancel: &Cancel, id: &str) -> anyhow::Result<()> {
    let b = Backup::load(&app.db, id).await?.filter(|b| b.filename.is_some() && b.status == "success").context("Backup not found")?;
    let s = Service::load(&app.db, &b.service_id).await?.context("Backup not found")?;
    if b.target.is_some() || s.database.is_none() {
        bail!("Only database backups can be tested.");
    }
    let log = Journal::of(app, id);
    sqlx::query("update backup set verify_status = 'running', verify_error = null where id = $1").bind(id).execute(&app.db).await?;
    let done = Box::pin(tested(app, cancel, &b, &s, &log)).await;
    let why = done.as_ref().err().map(|e| format!("{e:#}").chars().take(1000).collect::<String>());
    sqlx::query("update backup set verify_status = $2, verified_at = now(), verify_error = $3, verify_detail = coalesce($4, verify_detail) where id = $1")
        .bind(id)
        .bind(if done.is_ok() { "passed" } else { "failed" })
        .bind(&why)
        .bind(done.as_ref().ok())
        .execute(&app.db)
        .await?;
    let common = Event { url: Some(b.page(&s)), dedup_key: Some(format!("backup-test:{}", s.id)), data: json!({ "backupId": id }), ..Event::default() };
    match &why {
        None => {
            let said = done.as_deref().unwrap_or_default();
            log.line(&format!("Test: passed: {said}")).await;
            let e = Event { ok: true, title: format!("A backup of {} restores", s.name), body: format!("{}: {said}", b.filename.unwrap_or_default()), ..common };
            tell(app, &s, "backup.test.passed", e);
        }
        Some(why) => {
            log.line(&format!("Test: failed: {why}")).await;
            let e = Event { title: format!("A backup of {} could not be restored", s.name), body: why.chars().take(400).collect(), error: Some(why.clone()), ..common };
            tell(app, &s, "backup.test.failed", e);
        }
    }
    done.map(drop)
}

/// The newest good backup of each database that wants proof, when it was not tested in the last day.
pub async fn due(app: &App) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "select id from (
           select distinct on (b.service_id) b.id, b.verify_status, b.verified_at from backup b join service s on s.id = b.service_id
           where b.status = 'success' and b.target is null and s.status = 'running' and s.database->>'backupVerify' = 'true'
           order by b.service_id, b.created_at desc) newest
         where verify_status is distinct from 'running' and (verified_at is null or verified_at < now() - interval '1 day')",
    )
    .fetch_all(&app.db)
    .await
}
