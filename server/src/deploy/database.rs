//! Deploys of databases.

use anyhow::bail;
use serde_json::{Value, json};

use super::{
    Run,
    app::check_data,
    container::{Spec, aliases, start, wait_healthy},
    handoff::Handoff,
    volumes::{self, list},
};
use crate::{
    backups,
    common::settings,
    dashboard::Service,
    databases::{addons, allowlist, container::creds, old_names, own_tls, plan, tls, upgrade},
    docker,
    docker::{networks, removed},
    mesh,
};

pub use crate::databases::upgrade::undo as undo_upgrade;

pub async fn deploy(run: &Run, s: &mut Service, handoff: Option<&Handoff>, pull: bool) -> anyhow::Result<()> {
    let (app, log) = (&run.app, &run.log);
    let copied = handoff.filter(|h| h.is_copy());
    let adopt = handoff.filter(|h| !h.is_copy());
    let m = app.machine(&s.server_id).await?;
    let d = &m.docker;
    // One that Serve's restart cut off.
    if undo_upgrade(app, &s.id, &m, log, None).await?
        && let Some(now) = Service::load(&app.db, &s.id).await?
    {
        *s = now;
    }
    let c = creds(app, s);
    log.hide([&c.password, &c.token]);
    let dir = m.path(&format!("services/{}", s.id));
    let cert = tls::of_database(app, &m, &s.organization_id, s.database()).await?;
    let p = plan::plan(s.database(), &c, &dir, cert.as_ref())?;
    if pull || !docker::image_exists(d, &p.image).await? {
        log.step(format!("Pulling {}", p.image));
        let image = &p.image;
        run.cancel.or(log.lines(|lines| async move { docker::pull(d, image, None, None, Some(&lines)).await })).await?;
    }
    run.cancel.check()?;
    let text = |cfg: &Value, key: &str| cfg[key].as_str().unwrap_or_default().to_owned();
    let cfg = s.database().clone();
    if p.tls {
        let public_ip = m.row.public_ip.clone().unwrap_or_default();
        let host = if m.is_local() { "" } else { m.row.host.as_str() };
        own_tls::ensure(&m, &s.id, &[&s.slug, "localhost", "127.0.0.1", &public_ip, host], log).await?;
        let how = if cfg["tls"]["mode"] == "require" { "required" } else { "optional" };
        let of = if p.verified { format!(", with the certificate of {}", text(&cfg, "domain")) } else { String::new() };
        log.line(format!("TLS on ({how} for clients){of}"));
    }
    let extra = list(&s.runtime, "volumes").to_vec();
    volumes::prepare(&m, &s.id, &extra, log).await?;
    open_port(run, s, &m.row.id).await?;
    let old = old_names::of(app, &m, s).await?;
    for (name, users) in &old {
        let them = if users.len() == 1 { "it" } else { "them" };
        log.line(format!("Warning: the old private hostname {name} still works, because {} may use it. Redeploy {them} to use the new one.", users.join(", ")));
    }
    let names: Vec<String> = old.into_iter().map(|(n, _)| n).collect();
    let upgraded = if handoff.is_none() { upgrade::upgrade(run, &m, s, &p, &names).await? } else { None };
    let data = plan::data_mount(s.database());
    let foreign = data["external"] == true && s.database()["dataVolumeOwned"] != true || data["kind"] == "bind";
    if (foreign || !list(&s.runtime, "networks").is_empty()) && settings::root_organization(&app.db).await.ok().flatten().as_ref() != Some(&s.organization_id) {
        bail!("Only services of the Root organization may keep data or names in volumes and networks made outside Serve.");
    }
    log.step("Starting database");
    docker::ensure_network(d, &m.network()).await?;
    let network = networks::ensure(&m, &s.environment_id).await?;
    // Data that another container may use too.
    let mut outside: Vec<&str> = extra.iter().filter(|v| v["external"] == true).filter_map(|v| v["source"].as_str()).collect();
    outside.extend(s.database()["dataVolume"].as_str().filter(|v| !v.is_empty()));
    check_data(&m, &outside, &s.id, adopt.map(|a| a.container_id.as_str())).await?;
    let policy = match adopt {
        Some(a) => a.policy(d).await?,
        None => None,
    };
    if let Some(a) = adopt {
        a.retire(d, log, 60).await?;
    }
    let work = async {
        for folder in &p.reset {
            m.remove(folder).await?;
        }
        for f in &p.files {
            m.write(&f.path, f.content.as_str(), Some(f.mode)).await?;
        }
        if !p.files.is_empty() {
            log.line(format!("Wrote {} configuration file{}", p.files.len(), if p.files.len() == 1 { "" } else { "s" }));
        }
        removed::remove(&app.db, d, &s.slug, 30).await?;
        let mut runtime = s.runtime.clone();
        // The data volume is Serve's; others someone added stay.
        let own = |v: &&Value| !(v["kind"] == "volume" && v["source"] == "data" && v["external"] != true);
        runtime["volumes"] = std::iter::once(&data).chain(extra.iter().filter(own)).cloned().collect();
        runtime["port"] = json!(crate::databases::engines::engine(&c.engine).map(|e| e.port));
        runtime["command"] = Value::Null;
        runtime["ports"] = match cfg["publicPort"].as_i64().filter(|p| *p > 0) {
            Some(port) => json!([{ "host": port, "container": p.public_port, "protocol": "tcp", "bindAddress": cfg["publicBind"] }]),
            None => json!([]),
        };
        let mut all = aliases(&s.slug, s.hostname.as_deref());
        all.extend(names.iter().cloned());
        let spec = Spec {
            name: &s.slug,
            image: &p.image,
            slug: &s.slug,
            service_id: &s.id,
            deployment_id: None,
            kind: "database",
            env: &p.env,
            runtime: &runtime,
            aliases: all,
            network: &network,
            cmd: p.cmd.clone(),
            healthcheck: Some(p.healthcheck.clone()),
            timing: p.timing,
            more_binds: p.binds.clone(),
        };
        let id = start(&m, &spec).await?;
        let source = data["source"].as_str().unwrap_or_default();
        let (what, name) = match (data["kind"] == "bind", data["external"] == true) {
            (true, _) => ("Folder", source.to_owned()),
            (_, true) => ("Volume", source.to_owned()),
            _ => ("Volume", volumes::name(&s.slug, "data")),
        };
        log.line(format!("{what} {name} mounted at {}", p.data_path));
        log.step("Waiting for the database to accept connections");
        // Docker asks the database itself; a port alone says little.
        let wait = json!({ "healthcheckTimeout": (p.timing.start_period + p.timing.interval * p.timing.retries + 30).max(180) });
        wait_healthy(run, &m, &id, &wait, &network).await?;
        log.line(format!("{} is ready", crate::databases::engines::engine(&c.engine).map_or("The database", |e| e.label.as_str())));
        if let Some(from) = copied {
            log.step(format!("Copying the data of {}", from.name));
            backups::copy_outside(run, &m, s, from).await?;
        }
        Ok(())
    };
    if let Err(e) = Box::pin(work).await {
        if upgraded.is_some()
            && let Err(e) = undo_upgrade(app, &s.id, &m, log, Some(&names)).await
        {
            log.line(format!("Warning: the old version was not put back: {e:#}. Its data is untouched."));
        }
        if let Some(a) = adopt {
            removed::remove(&app.db, d, &s.slug, 0).await?;
            log.line(format!("Putting {} back", a.name));
            a.restore(d, policy, log).await?;
        }
        return Err(e);
    }
    super::run::set_status(app, &s.id, "running").await?;
    if addons::has_any(s.database()) {
        // The deploy does not wait for them, and does not fail over them.
        if let Err(e) = Box::pin(addons::ensure_pooler(run, s)).await {
            log.line(format!("Warning: the connection pooler did not start: {e:#}"));
        }
        if let Err(e) = Box::pin(addons::ensure_replicas(run, s)).await {
            log.line(format!("Warning: the read replicas did not start: {e:#}"));
        }
    }
    mesh::after_start(run, &m.row.id).await;
    if let Some(u) = upgraded {
        u.finish(run, &m, s).await?;
    }
    Ok(())
}

/// The rules for a public port are there before it opens: a moment without them would let everyone in.
async fn open_port(run: &Run, s: &Service, server_id: &str) -> anyhow::Result<()> {
    let cfg = s.database();
    let (port, ranges) = (cfg["publicPort"].as_i64().unwrap_or(0), list(cfg, "publicAllow"));
    if (port == 0 && ranges.is_empty()) || !allowlist::is_pending(&run.app, server_id, Some(&s.id)).await? {
        return Ok(());
    }
    let limited = port != 0 && !ranges.is_empty() && cfg["publicBind"] != "127.0.0.1";
    match allowlist::apply(&run.app, server_id, Some(&s.id)).await {
        Ok(()) if limited => run.log.line(format!("Port {port} accepts only {}", ranges.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))),
        Ok(()) => {}
        Err(e) if limited => bail!("The allowlist for port {port} could not be applied, so the port was not opened: {e:#}"),
        Err(e) => run.log.line(format!("Warning: the firewall rules were not refreshed: {e:#}")),
    }
    Ok(())
}
