//! What runs beside a database: PgBouncer at <host>-pooler, and read replicas at <host>-replica. Each has a container
//! of its own with the service's label.

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, bail};
use bollard::query_parameters::{RemoveVolumeOptions, RestartContainerOptionsBuilder};
use serde_json::{Value, json};

use super::{
    commands::pg_ident,
    container::{self, creds, pg_sql},
    own_tls, plan, replicas,
    tls::{self, Mounted},
};
use crate::{
    App,
    actions::services::rules::default_runtime,
    dashboard::Service,
    databases::engines::{engine, sh},
    deploy::{
        Run, args,
        container::{Spec, Timing, start},
        volumes,
    },
    docker::{self, label, networks, removed},
    machine::Machine,
    mesh,
    variables::vars::Vars,
};

const POOLER_IMAGE: &str = "edoburu/pgbouncer:v1.25.2-p0";
const POOLER: &str = include_str!("../../data/databases/pooler.sh");
const REPLICA: &str = include_str!("../../data/databases/replica-postgres.sh");
pub const POOLER_ROLE: &str = "serve_pooler";
pub const REPLICA_ROLE: &str = "serve_replicator";
/// What the database keeps for a replica that is behind, so that it cannot fill the disk.
const KEPT_WAL: &str = "4GB";
const HELPER: &str = "alpine:3.22.6";

#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    pub id: String,
    pub server_id: String,
}

/// The read replicas of a database; none while they are off.
pub fn instances(s: &Service) -> Vec<Instance> {
    let all = s.database()["replica"]["instances"].as_array().map_or(&[][..], Vec::as_slice);
    let at = |id: &str| all.iter().find(|r| r["id"] == id).and_then(|r| r["serverId"].as_str()).filter(|v| !v.is_empty()).unwrap_or(&s.server_id).to_owned();
    s.values().replicas().into_iter().map(|id| Instance { id: id.into(), server_id: at(id) }).collect()
}

pub fn pooler_name(s: &Service) -> String {
    format!("{}-pooler", s.slug)
}

pub fn pooler_host(s: &Service) -> String {
    format!("{}-pooler", s.private_host())
}

pub fn replica_name(s: &Service, id: &str) -> String {
    format!("{}-replica-{id}", s.slug)
}

/// One replica's own name, or the one all of them share.
pub fn replica_host(s: &Service, id: Option<&str>) -> String {
    format!("{}-replica{}", s.private_host(), id.map(|i| format!("-{i}")).unwrap_or_default())
}

fn replica_volume(s: &Service, id: &str) -> String {
    volumes::name(&s.slug, &format!("replica-{id}-data"))
}

fn slot(id: &str) -> String {
    format!("serve_replica_{}", id.chars().filter(char::is_ascii_alphanumeric).collect::<String>())
}

/// Changes parts of a database's settings.
pub async fn save(app: &App, id: &str, patch: Value) -> sqlx::Result<()> {
    sqlx::query("update service set database = database || $2 where id = $1").bind(id).bind(patch).execute(&app.db).await.map(drop)
}

/// The saved password of a login Serve makes, or a new one.
async fn login(app: &App, s: &mut Service, part: &str) -> anyhow::Result<String> {
    if let Some(password) = s.database()[part]["password"].as_str().and_then(|p| app.cipher.decrypt(p)).filter(|p| !p.is_empty()) {
        return Ok(password);
    }
    let password = hex::encode(rand::random::<[u8; 24]>());
    let mut own = s.database()[part].clone();
    own["password"] = json!(app.cipher.encrypt(&password));
    save(app, &s.id, json!({ part: own.clone() })).await?;
    if let Some(cfg) = &mut s.database {
        cfg[part] = own;
    }
    Ok(password)
}

async fn need(run: &Run, m: &Machine, image: &str) -> anyhow::Result<()> {
    if docker::image_exists(&m.docker, image).await? {
        return Ok(());
    }
    run.log.line(format!("Pulling {image}"));
    run.log.lines(|lines| async move { docker::pull(&m.docker, image, None, None, Some(&lines)).await }).await
}

/// TLS files for a public pooler or replica: the database's own certificate, and its domain's when there is one.
async fn public_tls(run: &Run, m: &Machine, home: &Machine, s: &Service, domain: Option<&str>, names: &[&str]) -> anyhow::Result<(Vec<String>, Option<Mounted>)> {
    let public_ip = home.row.public_ip.as_deref().unwrap_or_default();
    let mut all = vec![s.slug.as_str(), s.private_host()];
    all.extend(names);
    all.extend([domain.unwrap_or_default(), public_ip]);
    own_tls::ensure(home, &s.id, &all, &run.log).await?;
    own_tls::copy(home, m, &s.id).await?;
    let cert = domain_cert(run, m, s, domain).await?;
    let mut binds = vec![format!("{}:/etc/serve-tls:ro", own_tls::dir(m, &s.id))];
    binds.extend(cert.iter().flat_map(|c| c.binds.iter().cloned()));
    Ok((binds, cert))
}

async fn domain_cert(run: &Run, m: &Machine, s: &Service, domain: Option<&str>) -> anyhow::Result<Option<Mounted>> {
    let Some(name) = domain.filter(|d| !d.is_empty()) else { return Ok(None) };
    let cert = tls::active(&run.app, m, &s.organization_id, name).await?;
    if cert.is_none() {
        run.log.line(format!("No certificate for {name} on {} yet: Serve's own certificate is used until it is issued.", m.row.name));
    }
    Ok(cert)
}

fn tls_env(env: &mut Vars, cert: Option<&Mounted>) {
    env.insert("PUBLIC".into(), "1".into());
    if let Some(c) = cert {
        env.insert("DOMAIN_CERT".into(), c.cert.clone());
        env.insert("DOMAIN_KEY".into(), c.key.clone());
    }
}

/// What a public address publishes on the server.
fn public_port(public: &Value, container: i64) -> Value {
    json!([{ "host": public["port"], "container": container, "protocol": "tcp", "bindAddress": public["bind"] }])
}

fn is_public(v: &Value) -> bool {
    v["port"].as_i64().is_some_and(|p| p > 0)
}

/* The pooler */

/// Starts the pooler of a running PostgreSQL, or starts it again with new settings.
pub async fn ensure_pooler(run: &Run, s: &mut Service) -> anyhow::Result<()> {
    if s.database()["engine"] != "postgres" || s.database()["pooler"]["enabled"] != true {
        return Ok(());
    }
    let app = &run.app;
    let m = app.machine(&s.server_id).await?;
    let password = login(app, s, "pooler").await?;
    let cfg = s.database().clone();
    // It looks up the password hash of each login, and may do nothing else.
    let owner = pg_ident(cfg["username"].as_str().unwrap_or_default());
    let sql = format!(
        "DO $serve$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{POOLER_ROLE}') THEN CREATE ROLE {POOLER_ROLE} LOGIN; END IF;
END $serve$;
ALTER ROLE {POOLER_ROLE} WITH LOGIN PASSWORD '{password}';
CREATE SCHEMA IF NOT EXISTS {POOLER_ROLE} AUTHORIZATION {owner};
CREATE OR REPLACE FUNCTION {POOLER_ROLE}.lookup(p_user text) RETURNS TABLE (usename name, passwd text)
  LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog
  AS $fn$ SELECT usename, passwd FROM pg_catalog.pg_shadow WHERE usename = p_user $fn$;
REVOKE ALL ON FUNCTION {POOLER_ROLE}.lookup(text) FROM PUBLIC;
GRANT USAGE ON SCHEMA {POOLER_ROLE} TO {POOLER_ROLE};
GRANT EXECUTE ON FUNCTION {POOLER_ROLE}.lookup(text) TO {POOLER_ROLE};"
    );
    pg_sql(app, &m.docker, s, &sql, "Could not set up the pooler's login").await?;
    need(run, &m, POOLER_IMAGE).await?;
    let network = networks::ensure(&m, &s.environment_id).await?;
    let own = &cfg["pooler"];
    let number = |key: &str| own[key].as_i64().unwrap_or(0).to_string();
    let mode = own["mode"].as_str().unwrap_or("transaction");
    let mut env = Vars::from_iter(
        [("DB_HOST", s.slug.clone()), ("POOL_MODE", mode.into()), ("POOL_SIZE", number("poolSize")), ("MAX_CLIENTS", number("maxClients")), ("AUTH_PASSWORD", password)]
            .map(|(k, v)| (k.to_owned(), v)),
    );
    // Behind a tunnel nobody connects from outside.
    let public = Some(&own["public"]).filter(|p| is_public(p) && p["tunnelId"].as_str().is_none_or(str::is_empty));
    let mut runtime = default_runtime(Some(5432));
    runtime["user"] = json!("0");
    let mut binds = Vec::new();
    if let Some(p) = public {
        let (files, cert) = public_tls(run, &m, &m, s, p["domain"].as_str(), &[&pooler_host(s)]).await?;
        tls_env(&mut env, cert.as_ref());
        binds = files;
        runtime["ports"] = public_port(p, 5432);
    }
    let name = pooler_name(s);
    removed::remove(&app.db, &m.docker, &name, 10).await?;
    let spec = Spec {
        name: &name,
        image: POOLER_IMAGE,
        slug: &s.slug,
        service_id: &s.id,
        deployment_id: None,
        kind: "pooler",
        env: &env,
        runtime: &runtime,
        aliases: vec![name.clone(), pooler_host(s)],
        network: &network,
        cmd: Some(args(["sh", "-c", POOLER])),
        healthcheck: None,
        timing: Timing::default(),
        more_binds: binds,
    };
    start(&m, &spec).await?;
    run.log.line(format!("Connection pooler running at {}:5432 ({mode} pooling, {} connections per database and login)", pooler_host(s), number("poolSize")));
    if let Some(p) = public {
        let of = p["domain"].as_str().filter(|d| !d.is_empty()).map(|d| format!(" for {d}")).unwrap_or_default();
        run.log.line(format!("Public port {} (TLS){of}", p["port"]));
    }
    Ok(())
}

pub async fn remove_pooler(app: &App, s: &Service) -> anyhow::Result<()> {
    let m = app.machine(&s.server_id).await?;
    removed::remove(&app.db, &m.docker, &pooler_name(s), 10).await
}

/* Read replicas */

/// Waits until a restarted database takes connections again.
async fn wait_back(app: &App, m: &Machine, s: &Service) -> anyhow::Result<()> {
    for _ in 0..60 {
        if pg_sql(app, &m.docker, s, "SELECT 1;", "not ready").await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    bail!("The database did not come back after raising the replication limits.")
}

pub async fn restart(m: &Machine, container: &str) -> anyhow::Result<()> {
    let options = RestartContainerOptionsBuilder::default().t(30).build();
    m.docker.restart_container(container, Some(options)).await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))
}

/// PostgreSQL allows 10 connections and 10 slots for replicas. More need a restart, once. There is room for the
/// copy a new one starts with, and for slots of others.
async fn ensure_room(run: &Run, m: &Machine, s: &Service, count: i64) -> anyhow::Result<()> {
    let (app, d) = (&run.app, &m.docker);
    let sql = "SELECT current_setting('max_wal_senders') || ' ' || current_setting('max_replication_slots') || ' ' || (SELECT count(*) FROM pg_replication_slots WHERE slot_name NOT LIKE 'serve_replica_%');";
    let said = pg_sql(app, d, s, sql, "Could not read the replication limits").await?;
    let have: Vec<i64> = said.split_whitespace().filter_map(|n| n.parse().ok()).collect();
    let [senders, slots, others] = have[..] else { bail!("Could not read the replication limits: {said}") };
    let (need_senders, need_slots) = ((count + 5).max(10), (count + others + 5).max(10));
    if senders >= need_senders && slots >= need_slots {
        return Ok(());
    }
    run.log.line(format!("Raising the replication limits for {count} replicas: the database restarts once"));
    let sql = format!("ALTER SYSTEM SET max_wal_senders = {};\nALTER SYSTEM SET max_replication_slots = {};", senders.max(need_senders), slots.max(need_slots));
    pg_sql(app, d, s, &sql, "Could not raise the replication limits").await?;
    restart(m, &container::of(d, s).await?).await?;
    wait_back(app, m, s).await
}

/// The database's side: a login, a slot per replica and an access rule, added while it runs.
async fn prepare_postgres(run: &Run, m: &Machine, s: &Service, all: &[Instance], password: &str) -> anyhow::Result<()> {
    let (app, d) = (&run.app, &m.docker);
    ensure_room(run, m, s, all.len() as i64).await?;
    let slots: String = all
        .iter()
        .map(|r| slot(&r.id))
        .map(|n| format!("SELECT pg_create_physical_replication_slot('{n}') WHERE NOT EXISTS (SELECT 1 FROM pg_replication_slots WHERE slot_name = '{n}');\n"))
        .collect();
    let sql = format!(
        "DO $serve$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{REPLICA_ROLE}') THEN CREATE ROLE {REPLICA_ROLE} WITH REPLICATION LOGIN; END IF;
END $serve$;
ALTER ROLE {REPLICA_ROLE} WITH REPLICATION LOGIN PASSWORD '{password}';
{slots}ALTER SYSTEM SET max_slot_wal_keep_size = '{KEPT_WAL}';
SELECT pg_reload_conf();"
    );
    pg_sql(app, d, s, &sql, "Could not prepare the database for replicas").await?;
    let c = creds(app, s);
    let (secret, user, rule) = (sh(&c.password), sh(&c.username), sh(&format!("host replication {REPLICA_ROLE} all scram-sha-256")));
    let command = format!(
        r#"set -e; export PGPASSWORD={secret}; HBA=$(psql -X -At -U {user} -d postgres -c 'SHOW hba_file'); grep -qF {rule} "$HBA" || printf '\n%s\n' {rule} >> "$HBA"; psql -X -q -At -U {user} -d postgres -c 'SELECT pg_reload_conf()' >/dev/null"#
    );
    container::run(d, &container::of(d, s).await?, &command, "Could not allow replication", &c.password, 30).await?;
    // The one replica of an earlier version of Serve, with its copy.
    removed::remove(&app.db, d, &format!("{}-replica", s.slug), 30).await?;
    drop_volume(m, &volumes::name(&s.slug, "replica-data")).await
}

async fn drop_volume(m: &Machine, name: &str) -> anyhow::Result<()> {
    Ok(docker::done(m.docker.remove_volume(name, None::<RemoveVolumeOptions>).await, &[404])?)
}

/// The exact image the database runs: a tag can mean another version on a server that fetched it later.
async fn pinned(home: &Machine, image: &str) -> anyhow::Result<String> {
    let short = |r: &str| r.trim_start_matches("docker.io/").trim_start_matches("library/").to_owned();
    let name = short(docker::with_tag(image).0);
    let all = docker::found(home.docker.inspect_image(image).await)?.and_then(|i| i.repo_digests).unwrap_or_default();
    Ok(all.into_iter().find(|d| short(d).starts_with(&format!("{name}@"))).unwrap_or_else(|| image.to_owned()))
}

/// How a replica's container runs.
pub struct Replica {
    pub image: String,
    pub env: Vars,
    pub cmd: Vec<String>,
    pub healthcheck: Vec<String>,
    pub binds: Vec<String>,
    pub files: Vec<plan::File>,
    pub data_path: String,
    pub public_port: i64,
}

/// Starts the replicas of a running database, each on its server. One whose volume is empty copies the database
/// first. Also with none left, to tidy the database's side.
pub async fn ensure_replicas(run: &Run, s: &mut Service) -> anyhow::Result<()> {
    let kind = s.database()["engine"].as_str().unwrap_or_default().to_owned();
    let all = instances(s);
    if s.database()["replica"].is_null() || (kind == "postgres" && all.is_empty()) {
        return Ok(());
    }
    let app = &run.app;
    let home = app.machine(&s.server_id).await?;
    let password = if all.is_empty() { String::new() } else { login(app, s, "replica").await? };
    if kind == "postgres" {
        prepare_postgres(run, &home, s, &all, &password).await?;
    } else {
        replicas::prepare(run, &home, s, &all, &password).await?;
    }
    let mut failed = Vec::new();
    for r in &all {
        if let Err(e) = Box::pin(start_one(run, s, &home, r, &password)).await {
            failed.push(format!("replica {}: {e:#}", r.id));
            run.log.line(format!("Read replica {} did not start: {e:#}", r.id));
        }
    }
    if !failed.is_empty() {
        bail!("Not every read replica started ({}).", failed.join("; "));
    }
    Ok(())
}

async fn start_one(run: &Run, s: &Service, home: &Arc<Machine>, r: &Instance, password: &str) -> anyhow::Result<()> {
    let app = &run.app;
    let m = if r.server_id == home.row.id { home.clone() } else { app.machine(&r.server_id).await? };
    let d = &m.docker;
    let cfg = s.database();
    let kind = cfg["engine"].as_str().unwrap_or_default();
    let port = engine(kind).map_or(0, |e| e.port);
    let public = Some(&cfg["replica"]["public"]).filter(|p| is_public(p));
    let domain = public.and_then(|p| p["domain"].as_str());
    let (name, own_host, host) = (replica_name(s, &r.id), replica_host(s, Some(&r.id)), replica_host(s, None));
    let mut spec = if kind == "postgres" {
        let p = plan::plan(cfg, &creds(app, s), &m.path(&format!("services/{}", s.id)), None)?;
        let mut env = Vars::from_iter(p.env.get("PGDATA").map(|v| ("PGDATA".to_owned(), v.clone())));
        for (key, value) in [("PRIMARY_HOST", s.slug.clone()), ("REPLICA_PASSWORD", password.to_owned()), ("REPLICA_SLOT", slot(&r.id))] {
            env.insert(key.into(), value);
        }
        let mut binds = Vec::new();
        if public.is_some() {
            let (files, cert) = public_tls(run, &m, home, s, domain, &[&host, &own_host]).await?;
            tls_env(&mut env, cert.as_ref());
            binds = files;
        }
        let user = cfg["username"].as_str().unwrap_or_default().replace('\'', "");
        let check = format!("pg_isready -q -h 127.0.0.1 -p 5432 -U '{user}' -d postgres");
        Replica {
            image: p.image,
            env,
            cmd: args(["sh", "-c", REPLICA]),
            healthcheck: args(["CMD-SHELL", &check]),
            binds,
            files: Vec::new(),
            data_path: p.data_path,
            public_port: 5432,
        }
    } else {
        let with_tls = cfg["tls"]["enabled"] == true;
        let cert = if with_tls { domain_cert(run, &m, s, domain).await? } else { None };
        if with_tls {
            own_tls::copy(home, &m, &s.id).await?;
        }
        replicas::spec(app, s, &r.id, &m, password, cert.as_ref())?
    };
    let tag = std::mem::take(&mut spec.image);
    spec.image = pinned(home, &tag).await?;
    spec.env.insert("SERVE_IMAGE".into(), tag.clone());
    // A copy of another version cannot be used.
    let volume = replica_volume(s, &r.id);
    let now = docker::found(d.inspect_container(&name, None).await)?.and_then(|c| c.config);
    let copied_for = now.and_then(|c| {
        let noted = c.env.unwrap_or_default().iter().find_map(|e| e.strip_prefix("SERVE_IMAGE=").map(str::to_owned));
        noted.or_else(|| c.image.filter(|i| !i.contains('@')))
    });
    let mut fresh = docker::found(d.inspect_volume(&volume).await)?.is_none();
    if copied_for.is_some_and(|c| c != tag) {
        run.log.line(format!("Replica {}: the database's version changed, copying it again", r.id));
        removed::remove(&app.db, d, &name, 30).await?;
        drop_volume(&m, &volume).await?;
        fresh = true;
    }
    for f in &spec.files {
        m.write(&f.path, f.content.as_str(), Some(f.mode)).await?;
    }
    need(run, &m, &spec.image).await?;
    let network = networks::ensure(&m, &s.environment_id).await?;
    let elsewhere = m.row.id != home.row.id;
    if elsewhere {
        mesh::before_start(run, s, &m.row.id, None).await;
    }
    removed::remove(&app.db, d, &name, 30).await?;
    let mut runtime = default_runtime(Some(port));
    runtime["volumes"] = json!([{ "kind": "volume", "source": format!("replica-{}-data", r.id), "mountPath": spec.data_path }]);
    if let Some(p) = public {
        runtime["ports"] = public_port(p, spec.public_port);
    }
    let kind_label = format!("replica-{}", r.id);
    let container = Spec {
        name: &name,
        image: &spec.image,
        slug: &s.slug,
        service_id: &s.id,
        deployment_id: None,
        kind: &kind_label,
        env: &spec.env,
        runtime: &runtime,
        aliases: vec![name.clone(), own_host.clone(), host],
        network: &network,
        cmd: Some(spec.cmd),
        healthcheck: Some(spec.healthcheck),
        // The first start copies everything.
        timing: Timing { interval: 10, timeout: 5, retries: 6, start_period: 600 },
        more_binds: spec.binds,
    };
    start(&m, &container).await?;
    mesh::after_start(run, &m.row.id).await;
    let first = if fresh { " Its first start copies the database." } else { "" };
    run.log.line(format!("Read replica {} starting on {} at {own_host}:{port}.{first}", r.id, m.row.name));
    Ok(())
}

/// Removes a replica with its copy, and what the database keeps for it.
pub async fn remove_replica(app: &App, s: &Service, r: &Instance) -> anyhow::Result<()> {
    if let Ok(m) = app.machine(&r.server_id).await {
        removed::remove(&app.db, &m.docker, &replica_name(s, &r.id), 30).await?;
        drop_volume(&m, &replica_volume(s, &r.id)).await?;
    }
    let home = app.machine(&s.server_id).await?;
    // The database may be off or gone.
    let gone = if s.database()["engine"] == "postgres" {
        let n = slot(&r.id);
        let sql = format!("SELECT pg_drop_replication_slot('{n}') WHERE EXISTS (SELECT 1 FROM pg_replication_slots WHERE slot_name = '{n}' AND NOT active);");
        pg_sql(app, &home.docker, s, &sql, "Could not remove the replication slot").await.map(drop)
    } else {
        replicas::forget(app, &home, s, &r.id).await
    };
    if let Err(e) = gone {
        tracing::warn!("The database {} still knows replica {}: {e:#}", s.id, r.id);
    }
    Ok(())
}

/// How a replica is doing.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub id: String,
    pub server_id: String,
    /// copying, following, stopped or failed.
    pub state: &'static str,
    pub lag: Option<i64>,
    pub error: Option<String>,
}

impl State {
    pub fn json(&self) -> Value {
        json!({ "id": self.id, "serverId": self.server_id, "state": self.state, "lagSeconds": self.lag, "error": self.error })
    }
}

/// Starts a replica that someone stopped; one that is gone is made again with the others.
pub async fn start_replica(run: &Run, s: &mut Service, id: &str) -> anyhow::Result<()> {
    let r = instances(s).into_iter().find(|r| r.id == id).context("That replica is gone.")?;
    let m = run.app.machine(&r.server_id).await?;
    let name = replica_name(s, id);
    if !is_ours(&m, s, &name).await? {
        return ensure_replicas(run, s).await;
    }
    Ok(docker::done(m.docker.start_container(&name, None).await, &[304])?)
}

async fn is_ours(m: &Machine, s: &Service, name: &str) -> anyhow::Result<bool> {
    let info = docker::found(m.docker.inspect_container(name, None).await)?;
    Ok(info.and_then(|i| i.config?.labels?.remove(label::SERVICE)).as_ref() == Some(&s.id))
}

/// Starts every replica; what did not start.
pub async fn start_replicas(run: &Run, s: &mut Service) -> Vec<String> {
    let mut failed = Vec::new();
    for r in instances(s) {
        if let Err(e) = start_replica(run, s, &r.id).await {
            failed.push(format!("replica {}: {e:#}", r.id));
        }
    }
    failed
}

/// The last thing a container said; a log line in JSON has a message.
async fn last_line(m: &Machine, container: &str) -> Option<String> {
    let text = docker::last_lines(&m.docker, container, 20).await.ok()?;
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    let message = serde_json::from_str::<Value>(line).ok().and_then(|v| v["msg"].as_str().map(str::to_owned));
    Some(message.unwrap_or_else(|| line.to_owned()).chars().take(300).collect())
}

pub async fn statuses(app: &App, s: &Service) -> anyhow::Result<Vec<State>> {
    let all = instances(s);
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let home = app.machine(&s.server_id).await;
    let postgres = s.database()["engine"] == "postgres";
    let mut lags: HashMap<String, i64> = HashMap::new();
    if let (true, Ok(home)) = (postgres, &home) {
        let sql = "SELECT application_name || '|' || CASE WHEN replay_lsn >= pg_current_wal_lsn() THEN 0 ELSE COALESCE(EXTRACT(EPOCH FROM replay_lag)::int, 0) END FROM pg_stat_replication WHERE application_name LIKE 'serve_replica_%';";
        let said = pg_sql(app, &home.docker, s, sql, "Could not read the replicas' lag").await.unwrap_or_default();
        lags = said.lines().filter_map(|l| l.split_once('|')).map(|(n, lag)| (n.to_owned(), lag.parse().unwrap_or(0))).collect();
    }
    let mut out = Vec::new();
    for r in all {
        let state = |state, lag, error| State { id: r.id.clone(), server_id: r.server_id.clone(), state, lag, error };
        let name = replica_name(s, &r.id);
        let Ok(m) = app.machine(&r.server_id).await else {
            out.push(state("stopped", None, None));
            continue;
        };
        let info = match m.docker.inspect_container(&name, None).await {
            Ok(i) if i.config.as_ref().and_then(|c| c.labels.as_ref()?.get(label::SERVICE)) == Some(&s.id) => i.state.unwrap_or_default(),
            _ => {
                out.push(state("stopped", None, None));
                continue;
            }
        };
        let runs = info.running == Some(true);
        out.push(if info.restarting == Some(true) || (!runs && info.exit_code.unwrap_or(0) != 0) {
            state("failed", None, last_line(&m, &name).await)
        } else if !runs {
            state("stopped", None, None)
        } else if postgres {
            // Not in the list yet: the first copy still runs, or it cannot connect.
            lags.get(&slot(&r.id)).map_or_else(|| state("copying", None, None), |lag| state("following", Some(*lag), None))
        } else {
            let (is, lag, error) = replicas::follows(app, s, &m, &name, &r.id, home.as_deref().ok()).await;
            state(is, lag, error)
        });
    }
    Ok(out)
}

/// Makes a replica the database, for when the database's server is lost. Its copy becomes the data, on its
/// server; the database deploys there after this. The old data stays in its volume, and the other replicas copy
/// the new database.
pub async fn promote(run: &Run, s: &Service, id: &str) -> anyhow::Result<()> {
    let (app, log) = (&run.app, &run.log);
    let all = instances(s);
    let r = all.iter().find(|r| r.id == id).context("That replica is gone.")?;
    let home = match app.machine(&s.server_id).await {
        Ok(m) if m.docker.ping().await.is_ok() => Some(m),
        _ => None,
    };
    if let Some(home) = &home {
        removed::remove(&app.db, &home.docker, &s.slug, 30).await?;
        removed::remove(&app.db, &home.docker, &pooler_name(s), 10).await?;
        let there = docker::found(home.docker.inspect_container(&s.slug, None).await)
            .map_err(|e| anyhow::anyhow!("Could not check that {} stopped on {} ({}). Nothing was changed; try again.", s.name, home.row.name, docker::reason(&e)))?;
        if there.is_some() {
            bail!(
                "{} could not be removed on {}, so the replica was not promoted: two writable copies must never run. Nothing was changed; stop it there and try again.",
                s.name,
                home.row.name
            );
        }
        log.line(format!("Stopped {} on {}", s.name, home.row.name));
    } else {
        log.line("The database's server does not answer: promoting without stopping it. Do not start it again.");
    }
    let m = app.machine(&r.server_id).await?;
    let (name, data) = (replica_name(s, id), replica_volume(s, id));
    let cfg = s.database();
    if cfg["engine"] == "mysql"
        && docker::found(m.docker.inspect_container(&name, None).await)?.and_then(|i| i.state?.running) == Some(true)
        && let Err(e) = replicas::release(app, &m, s, &name).await
    {
        log.line(format!("Warning: {e:#}"));
    }
    removed::remove(&app.db, &m.docker, &name, 30).await?;
    if cfg["engine"] == "postgres" {
        let p = plan::plan(cfg, &creds(app, s), "", None)?;
        let rest = p.env.get("PGDATA").and_then(|d| d.strip_prefix(&p.data_path)).unwrap_or_default().trim_matches('/').to_owned();
        let file = format!("/data/{}standby.signal", if rest.is_empty() { rest } else { rest + "/" });
        let body = bollard::models::ContainerCreateBody {
            image: Some(HELPER.into()),
            cmd: Some(args(["rm", "-f", &file])),
            host_config: Some(bollard::models::HostConfig { binds: Some(vec![format!("{data}:/data")]), ..Default::default() }),
            ..Default::default()
        };
        let (code, _) = docker::run_once(&m.docker, body, |_| {}).await?;
        if code != 0 {
            bail!("Could not take replica {id} out of standby (exit {code}). Its data is untouched in {data}.");
        }
    }
    let others: Vec<&Instance> = all.iter().filter(|o| o.id != id).collect();
    for o in &others {
        if let Err(e) = remove_replica(app, s, o).await {
            log.line(format!("Warning: replica {} on its server was not removed ({e:#}); remove its container by hand", o.id));
        }
    }
    let mut replica = cfg["replica"].clone();
    if replica.is_object() {
        replica["enabled"] = json!(!others.is_empty());
        replica["instances"] = others.iter().map(|o| json!({ "id": o.id, "serverId": o.server_id })).collect();
    }
    sqlx::query("update service set server_id = $2, database = database || $3 where id = $1")
        .bind(&s.id)
        .bind(&r.server_id)
        .bind(json!({ "dataVolume": data, "dataVolumeOwned": true, "replica": replica }))
        .execute(&app.db)
        .await?;
    log.line(format!("Replica {id} is the database now, on {}", m.row.name));
    Ok(())
}

/// Whether the add-ons of a database run beside it.
pub fn has_any(cfg: &Value) -> bool {
    (cfg["engine"] == "postgres" && cfg["pooler"]["enabled"] == true) || !cfg["replica"].is_null()
}
