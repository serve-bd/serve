//! Databases, and what gives them a public side.

use std::{collections::BTreeSet, net::IpAddr, time::Duration};

use bollard::query_parameters::RemoveVolumeOptions;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    Call, Done, Result,
    certificates::may_use,
    given_text,
    proxy::trusted_range,
    services::{create::is_password, random_password},
    told,
};
use crate::{
    access::{host_access, permissions::Permission, session::Member},
    backups::{database::is_free_name, import},
    cloudflare::tunnels,
    common::{activity::Entry, ids::new_id, net},
    compose,
    dashboard::{Service, servers},
    databases::{
        addons, allowlist,
        commands::my_ident,
        container,
        engines::{engine, sh},
        names,
        plan::problems,
        ports::{self, Holder},
        tls, users,
    },
    deploy::{
        Run,
        queue::{self as deploys, New},
        volumes,
    },
    docker,
    domains::{
        certificates,
        dns::{self, Client},
    },
    machine::Machine,
    mesh,
    services::teardown::{DATABASE_MARK, remove_database_records},
    variables::refs::reference_name,
    worker::queue::{Job, enqueue},
};

/// A list of addresses that may connect, each written the one way it is kept.
pub fn ranges(list: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for r in list.iter().filter(|r| !r.trim().is_empty()) {
        let r = trusted_range(r, true).map_err(told)?;
        if !out.contains(&r) {
            out.push(r);
        }
    }
    if out.len() > 100 { Err(told("List at most 100 ranges.")) } else { Ok(out) }
}

/// With access to the machine, what a database runs is a Root admin's decision.
fn check_host(me: &Member, s: &Service) -> Result<()> {
    if host_access::in_runtime(&s.runtime) && !(me.is_instance_admin && me.is_root) {
        return Err(told("Changing a database that has host-level access is only available to admins of the Root organization, for its own services."));
    }
    Ok(())
}

async fn service(call: &Call, me: &Member) -> Result<Service> {
    Ok(Service::find(call.db(), me, &call.text(0)?).await?)
}

async fn redeploy(call: &Call, me: &Member, id: &str) -> Result<String> {
    Ok(deploys::queue(&call.app, id, "redeploy", New { user_id: Some(me.user.id.clone()), ..New::default() }).await?)
}

/* Settings */

/// Fields that count once the container is made again.
const RESTART: [&str; 11] = ["image", "initdbArgs", "hostAuthMethod", "charset", "collation", "initScripts", "customConfig", "extraArgs", "dataMountPath", "tls", "healthcheck"];

/// The settings that were given, checked. Empty text counts as "the usual".
fn checked(input: &Map<String, Value>) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    let bad = |key: &str, what: &str| told(format!("{key}: {what}"));
    let number = |key: &str, v: &Value, min: i64, max: i64| {
        if v.is_null() || v.as_i64().is_some_and(|n| (min..=max).contains(&n)) { Ok(()) } else { Err(bad(key, &format!("Use a number from {min} to {max}"))) }
    };
    for (key, v) in input {
        let value = match key.as_str() {
            "description" | "image" | "initdbArgs" | "charset" | "collation" | "extraArgs" | "dataMountPath" | "customConfig" => {
                let most = match key.as_str() {
                    "charset" => 32,
                    "collation" => 64,
                    "image" => 255,
                    "initdbArgs" => 500,
                    "extraArgs" => 2000,
                    "customConfig" => 64_000,
                    _ => 300,
                };
                let text = v.as_str().or_else(|| v.is_null().then_some("")).ok_or_else(|| bad(key, "Not a text"))?;
                let kept = if key == "customConfig" { text } else { text.trim() };
                if kept.encode_utf16().count() > most {
                    return Err(bad(key, &format!("Use at most {most} characters")));
                }
                if text.trim().is_empty() { Value::Null } else { json!(kept) }
            }
            "hostAuthMethod" if v.is_null() || matches!(v.as_str(), Some("scram-sha-256" | "md5" | "trust")) => v.clone(),
            "initScripts" => {
                let list = v.as_array().filter(|l| l.len() <= 30).ok_or_else(|| bad(key, "Use at most 30 scripts"))?;
                let one = |s: &Value| {
                    let (name, content) = (s["name"].as_str()?.trim(), s["content"].as_str()?);
                    (name.encode_utf16().count() <= 90 && content.encode_utf16().count() <= 512_000).then(|| json!({ "name": name, "content": content }))
                };
                json!(list.iter().map(one).collect::<Option<Vec<_>>>().ok_or_else(|| bad(key, "A script is too long"))?)
            }
            "tls" if v.is_null() => Value::Null,
            "tls" => {
                let mode = &v["mode"];
                if !v["enabled"].is_boolean() || !(mode.is_null() || matches!(mode.as_str(), Some("prefer" | "require"))) {
                    return Err(bad(key, "Not a TLS setting"));
                }
                if mode.is_null() { json!({ "enabled": v["enabled"] }) } else { json!({ "enabled": v["enabled"], "mode": mode }) }
            }
            "healthcheck" if v.is_null() => Value::Null,
            "healthcheck" => {
                let mut kept = Map::new();
                for (name, min, max) in [("interval", 1, 300), ("timeout", 1, 300), ("retries", 1, 100), ("startPeriod", 0, 3600)] {
                    if let Some(n) = v.get(name) {
                        number(&format!("{key}.{name}"), n, min, max)?;
                        kept.insert(name.into(), n.clone());
                    }
                }
                Value::Object(kept)
            }
            "backupRetentionS3" => {
                number(key, v, 1, 365)?;
                v.clone()
            }
            "hostAuthMethod" => return Err(bad(key, "Choose one of the methods")),
            _ => continue,
        };
        out.insert(key.clone(), value);
    }
    Ok(out)
}

/// Saves settings. Says whether the container has to be made again for them.
pub async fn update_settings(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = service(call, &me).await?;
    let now = s.database().clone();
    if !now.is_object() {
        return Err(told("Not a database."));
    }
    // The image, scripts and arguments decide what runs: some options run programs.
    check_host(&me, &s)?;
    let new = checked(&call.arg::<Map<String, Value>>(1)?)?;
    let mut next = now.clone();
    for (key, value) in &new {
        next[key] = value.clone();
    }
    // Everyone who reaches the database gets in without the password: as good as seeing it.
    if next["hostAuthMethod"] == "trust" && now["hostAuthMethod"] != "trust" {
        me.need(Permission::VariablesViewSecrets)?;
    }
    if let Some(why) = problems(&next).into_iter().next() {
        return Err(told(why));
    }
    sqlx::query("update service set database = $2 where id = $1").bind(&s.id).bind(&next).execute(call.db()).await?;
    let changed: Vec<&str> = RESTART.into_iter().filter(|k| next[*k] != now[*k]).collect();
    let restart = !changed.is_empty() && !matches!(s.status.as_str(), "stopped" | "idle");
    Ok(json!({ "restart": restart, "changed": changed }))
}

/// Services beside a database whose variables name it.
async fn dependents(call: &Call, s: &Service) -> Result<Vec<Value>> {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "select s.id, s.name, s.status, v.value from service s left join env_var v on v.service_id = s.id where s.environment_id = $1 and s.id <> $2 order by s.created_at, s.id",
    )
    .bind(&s.environment_id)
    .bind(&s.id)
    .fetch_all(call.db())
    .await?;
    let names: BTreeSet<String> = [s.slug.clone(), s.name.clone(), reference_name(&s.name)].iter().map(|n| n.to_lowercase()).collect();
    let mut out: Vec<Value> = Vec::new();
    for (id, name, status, value) in rows {
        let value = value.and_then(|v| call.app.cipher.decrypt(&v)).unwrap_or_default().to_lowercase();
        let uses = names.iter().any(|n| value.contains(&format!("${{{{{n}.")) || value.contains(&format!("${{{{ {n}.")));
        if uses && !out.iter().any(|o| o["id"] == *id) {
            out.push(json!({ "id": id, "name": name, "status": status }));
        }
    }
    Ok(out)
}

pub async fn list_dependents(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsView).await?;
    Ok(dependents(call, &service(call, &me).await?).await?.into())
}

/// Runs a command in the database's container for a person who waits. `hide`: never shown in what it said.
pub async fn within(call: &Call, s: &Service, command: &str, hide: &[&str]) -> Result<String> {
    let run = async {
        let m = call.app.machine(&s.server_id).await?;
        let id = container::of(&m.docker, s).await?;
        crate::docker::exec::run_with(&m.docker, &id, command, crate::docker::exec::How { limit: Some(Duration::from_secs(120)), ..Default::default() }).await
    };
    let out = run.await.map_err(|e| told(format!("Could not reach the database container: {e:#}")))?;
    let text = hide.iter().filter(|h| !h.is_empty()).fold(out.text, |t, h| t.replace(h, "***"));
    if out.timed_out {
        return Err(told("The database did not answer within 2 minutes."));
    }
    if out.code != 0 {
        let lines: Vec<&str> = text.trim().lines().collect();
        let end = lines[lines.len().saturating_sub(3)..].join(" ");
        return Err(told(if end.is_empty() { "The database refused the change.".into() } else { format!("The database refused the change: {end}") }));
    }
    Ok(text)
}

/// Changes the password in the running database, keeps it, and starts the container again, so that health checks,
/// backups and references use it.
pub async fn change_password(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let own: Option<String> = call.arg::<Option<String>>(1)?.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
    // One of someone's own choosing is a known one: like seeing the one of now.
    if own.is_some() {
        me.need(Permission::VariablesViewSecrets)?;
    }
    let s = service(call, &me).await?;
    if s.database.is_none() {
        return Err(told("Not a database."));
    }
    let next = own.unwrap_or_else(|| random_password(32));
    if !is_password(&next) {
        return Err(told("Use 12 to 128 letters, numbers, dots, dashes, underscores or tildes."));
    }
    let now = container::creds(&call.app, &s);
    if next == now.password {
        return Err(told("That is the current password."));
    }
    if let Some(command) = container::change_password(s.database(), &now, &next) {
        if s.status != "running" {
            return Err(told("Start the database first. The password is changed inside the running database."));
        }
        within(call, &s, &command, &[&now.password, &next]).await?;
    }
    addons::save(&call.app, &s.id, json!({ "password": call.app.cipher.encrypt(&next) })).await?;
    redeploy(call, &me, &s.id).await?;
    call.log_on(&me, &s, "database.password", format!("Changed the password of {}", s.name)).await;
    Ok(json!({ "dependents": dependents(call, &s).await? }))
}

/* The main database */

fn has_main(s: &Service) -> bool {
    matches!(s.database()["engine"].as_str(), Some("postgres" | "mysql" | "mariadb"))
}

/// A name for addresses and commands: a plain one, whatever else the server holds.
fn is_plain(name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    name.len() <= 64 && name.starts_with(word) && name.chars().all(|c| word(c) || c == '$' || c == '-')
}

pub async fn main_choices(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = service(call, &me).await?;
    let all = if has_main(&s) && s.status == "running" { users::databases(&call.app, &s).await?.into_iter().filter(|d| is_plain(d)).collect() } else { Vec::new() };
    Ok(json!({ "databases": all, "main": s.database()["database"] }))
}

/// Leads the connection address to another database of the server.
pub async fn set_main(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = service(call, &me).await?;
    let name = call.text(1)?;
    if !has_main(&s) {
        return Err(told("Only PostgreSQL, MySQL and MariaDB have a main database to choose."));
    }
    let cfg = s.database();
    if cfg["database"] == *name {
        return Err(told(format!("{name} is the main database already.")));
    }
    if !is_plain(&name) {
        return Err(told("Choose a database whose name has only letters, numbers, _, $ and -."));
    }
    if s.status != "running" {
        return Err(told("Start the database first: the choice comes from the databases on it."));
    }
    if !users::databases(&call.app, &s).await?.contains(&name) {
        return Err(told(format!("There is no database named {name}.")));
    }
    let c = container::creds(&call.app, &s);
    if c.engine != "postgres" && c.username != "root" {
        let sql = format!("GRANT ALL PRIVILEGES ON {}.* TO '{}'@'%';", my_ident(&name), c.username.replace('\'', "''"));
        within(call, &s, &format!("MYSQL_PWD={} {} -uroot -e {}", sh(&c.password), c.engine, sh(&sql)), &[&c.password]).await?;
    }
    addons::save(&call.app, &s.id, json!({ "database": name })).await?;
    call.log_on(&me, &s, "database.main", format!("Made {name} the main database of {}", s.name)).await;
    Ok(json!({ "dependents": dependents(call, &s).await? }))
}

/// Services that run, after a password they use changed.
pub async fn redeploy_services(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let ids: Vec<String> = call.arg(0)?;
    let mut queued = 0;
    for id in ids.iter().take(50) {
        let s = Service::find(call.db(), &me, id).await?;
        if !matches!(s.status.as_str(), "stopped" | "idle") {
            redeploy(call, &me, id).await?;
            queued += 1;
        }
    }
    Ok(json!({ "queued": queued }))
}

/* Volumes */

/// Deletes a volume that is not mounted any more, with what is in it.
pub async fn delete_volume(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = service(call, &me).await?;
    let source = call.text(1)?;
    if s.is_database() && source == "data" {
        return Err(told("The data volume holds the database. Delete the service to remove it."));
    }
    let m = call.app.machine(&s.server_id).await?;
    let name = if let Some(c) = s.compose.as_ref().filter(|_| s.r#type == "compose") {
        if compose::named_volumes(given_text(&c["content"])).contains(&source) {
            return Err(told("The compose file still mounts this volume. Remove the mount and redeploy first."));
        }
        // A name of Docker's counts when compose marked it as this stack's.
        let own = docker::found(m.docker.inspect_volume(&source).await).ok().flatten().and_then(|mut v| v.labels.remove("com.docker.compose.project"));
        if own.as_ref() == Some(&s.slug) { source } else { format!("{}_{source}", s.slug) }
    } else {
        if volumes::list(&s.runtime, "volumes").iter().any(|v| v["kind"] == "volume" && v["source"] == *source) {
            return Err(told("Remove the mount and redeploy before deleting its data."));
        }
        volumes::name(&s.slug, &source)
    };
    m.docker.remove_volume(&name, None::<RemoveVolumeOptions>).await.map_err(|e| match docker::status(&e) {
        Some(409) => told(format!("{name} is still used by a container. Redeploy first.")),
        Some(404) => told(format!("{name} does not exist.")),
        _ => told(docker::reason(&e)),
    })?;
    call.log_on(&me, &s, "volume.delete", format!("Deleted volume {name}")).await;
    Ok(Value::Null)
}

/// The named volumes of a stack as Docker has them: how large, and how many containers use them.
pub async fn volume_usage(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let s = service(call, &me).await?;
    let content = s.compose.as_ref().filter(|_| s.r#type == "compose").map(|c| given_text(&c["content"])).ok_or_else(|| told("Not a compose service."))?;
    let m = call.app.machine(&s.server_id).await?;
    let all = tokio::time::timeout(Duration::from_secs(20), m.volume_sizes()).await.map_err(|_| told("The server took too long to report volume sizes."))??;
    let used = |v: Option<&bollard::models::Volume>| {
        let u = v.and_then(|v| v.usage_data.as_ref());
        (u.map(|u| u.size).filter(|n| *n >= 0), u.map_or(0, |u| u.ref_count))
    };
    let mut shown = Vec::new();
    for name in compose::named_volumes(content) {
        let docker_name = compose::volume_name(content, &s.slug, &name);
        let v = all.iter().find(|v| v.name == docker_name);
        let (size, containers) = used(v);
        shown.push(json!({ "volume": name, "dockerName": docker_name, "exists": v.is_some(), "size": size, "containers": containers }));
    }
    // The file does not name them any more, but their data is still there.
    let left = all.iter().filter(|v| v.labels.get("com.docker.compose.project") == Some(&s.slug) && !shown.iter().any(|x| x["dockerName"] == *v.name));
    let left: Vec<Value> = left
        .map(|v| {
            let (size, containers) = used(Some(v));
            json!({ "volume": v.labels.get("com.docker.compose.volume").unwrap_or(&v.name), "dockerName": v.name, "exists": true, "size": size, "containers": containers })
        })
        .collect();
    Ok(json!({ "volumes": shown, "leftovers": left }))
}

/* Imports from elsewhere */

/// Gets a dump from an address or a storage and restores it.
pub async fn import_remote(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DatabasesBackups).await?;
    // It replaces data that is in use.
    if !me.is_admin {
        return Err(told("Only organization admins can import backups."));
    }
    let s = service(call, &me).await?;
    let from: Value = call.arg(1)?;
    let on = |i: usize| call.arg::<Option<bool>>(i).map(|v| v.unwrap_or(false));
    let filled = |i: usize| call.arg::<Option<String>>(i).map(|v| v.filter(|v| !v.is_empty()));
    let (backup_first, users, passphrase, target, into, receive_only) = (on(2)?, on(3)?, filled(4)?, filled(5)?, filled(6)?, on(7)?);
    if s.status != "running" {
        return Err(told(format!("Start the {} before importing.", if s.database.is_some() { "database" } else { "stack" })));
    }
    if into.as_deref().is_some_and(|d| target.is_some() || !is_free_name(d)) {
        return Err(told("Choose a database name of letters, digits, _, $ and -, not a system one."));
    }
    let mut payload = json!({ "backupFirst": backup_first, "users": users });
    let original = match given_text(&from["kind"]) {
        "url" => {
            let url = reqwest::Url::parse(given_text(&from["url"])).ok().filter(|u| u.has_host()).ok_or_else(|| told("url: Enter a valid URL"))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(told("url: Use an http or https URL"));
            }
            let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
            if host.parse::<IpAddr>().is_ok_and(net::is_private) || net::host_is_private(host).await {
                return Err(told("The URL points at a private address. Use a public URL or upload the file."));
            }
            payload["url"] = from["url"].clone();
            percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy().into_owned()
        }
        "s3" => {
            let (id, key) = (given_text(&from["destinationId"]), given_text(&from["key"]).trim());
            if key.is_empty() || key.encode_utf16().count() > 1024 {
                return Err(told("key: Enter the object path"));
            }
            let own = "select exists (select 1 from s3_destination where id = $1 and organization_id = $2)";
            if !sqlx::query_scalar::<_, bool>(own).bind(id).bind(&me.org.id).fetch_one(call.db()).await? {
                return Err(told("Backup storage not found."));
            }
            payload["s3"] = json!({ "destinationId": id, "key": key });
            key.to_owned()
        }
        _ => return Err(told("Choose where the file is")),
    };
    let said = |e: anyhow::Error| told(format!("{e:#}"));
    let (types, stem) = import::target(&call.app, &s, target.as_deref()).await.map_err(said)?;
    let filename = import::file_name(types, &stem, &original, &import::taken(&call.app, &s.id).await?).map_err(said)?;
    let id = new_id();
    sqlx::query("insert into backup (id, service_id, target, trigger, status, filename) values ($1, $2, $3, 'import', 'running', $4)")
        .bind(&id)
        .bind(&s.id)
        .bind(&target)
        .bind(filename)
        .execute(call.db())
        .await?;
    payload["backupId"] = json!(id);
    if receive_only {
        payload["receiveOnly"] = json!(true);
    }
    if let Some(d) = into {
        payload["intoDatabase"] = json!(d);
    }
    if let Some(p) = passphrase {
        payload["passphrase"] = json!(call.app.cipher.encrypt(&p));
    }
    let key = if receive_only { format!("import:{id}") } else { format!("backup:{}", s.id) };
    enqueue(call.db(), Job { kind: "backup.import", payload, key: Some(&key), ..Job::default() }).await?;
    call.log_on(&me, &s, "backup.import", format!("Importing a backup into {}", s.name)).await;
    Ok(json!({ "id": id }))
}

/* The pooler and read replicas */

fn has_replicas(s: &Service) -> bool {
    matches!(s.database()["engine"].as_str(), Some("postgres" | "mysql" | "mariadb" | "mongodb" | "redis" | "valkey"))
}

async fn for_addon(call: &Call, pooler: bool) -> Result<(Member, Service)> {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = service(call, &me).await?;
    if pooler && s.database()["engine"] != "postgres" {
        return Err(told("Connection pooling is for PostgreSQL databases."));
    }
    if !pooler && !has_replicas(&s) {
        return Err(told("Read replicas are for PostgreSQL, MySQL, MariaDB, MongoDB, Redis and Valkey databases."));
    }
    if s.parent_service_id.is_some() {
        return Err(told("Preview databases have no add-ons."));
    }
    check_host(&me, &s)?;
    Ok((me, s))
}

pub async fn set_pooler(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        enabled: bool,
        mode: String,
        pool_size: i64,
        max_clients: i64,
    }
    let (me, mut s) = for_addon(call, true).await?;
    let i: Input = call.arg(1)?;
    if !matches!(i.mode.as_str(), "transaction" | "session") {
        return Err(told("mode: Choose transaction or session"));
    }
    super::whole(i.pool_size, "poolSize", 1, 500)?;
    super::whole(i.max_clients, "maxClients", 10, 10_000)?;
    let before = &s.database()["pooler"];
    let mut pooler = json!({ "enabled": i.enabled, "mode": i.mode, "poolSize": i.pool_size, "maxClients": i.max_clients, "password": before["password"] });
    // Its public side stays as it was set.
    if before["public"].is_object() {
        pooler["public"] = before["public"].clone();
    }
    addons::save(&call.app, &s.id, json!({ "pooler": pooler })).await?;
    s.database.as_mut().expect("it was looked at")["pooler"] = pooler;
    let live = s.status == "running";
    if i.enabled && live {
        addons::ensure_pooler(&Run::quiet(&call.app), &mut s).await.map_err(|e| told(format!("{e:#}")))?;
    } else if let Err(e) = addons::remove_pooler(&call.app, &s).await {
        tracing::warn!("The pooler of {}: {e:#}", s.id);
    }
    let message = if i.enabled { format!("Connection pooling on for {} ({})", s.name, i.mode) } else { format!("Connection pooling off for {}", s.name) };
    call.log_on(&me, &s, "service.updated", message).await;
    Ok(json!({ "started": i.enabled && live }))
}

fn unique<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        if !out.iter().any(|o| o == id) {
            out.push(id.to_owned());
        }
    }
    out
}

/// Sets the read replicas, each on the database's server or on one it reaches privately. New ones copy the
/// database, removed ones lose their copy. The database keeps running.
pub async fn set_replicas(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wanted {
        id: Option<String>,
        server_id: String,
    }
    let (me, mut s) = for_addon(call, false).await?;
    let wanted: Vec<Wanted> = call.arg(1)?;
    let bad_id = |w: &Wanted| w.id.as_ref().is_some_and(|i| !(1..=3).contains(&i.len()) || !i.bytes().all(|b| b.is_ascii_digit()));
    if wanted.len() > 999 || wanted.iter().any(bad_id) {
        return Err(told("Invalid input"));
    }
    let all = servers::for_organization(call.db(), &me.org.id).await?;
    let members = mesh::Mesh::load(call.db()).await?;
    let name_of = |id: &str| all.iter().find(|s| s.id == id).map(|s| s.name.as_str());
    for w in &wanted {
        let name = name_of(&w.server_id).ok_or_else(|| told("One of the chosen servers was not found."))?;
        if !members.connected(&s.server_id, &w.server_id) {
            return Err(told(format!("{name} shares no private network with the database's server. Link them in Servers → Private network first.")));
        }
    }
    let cfg = s.database().clone();
    let before = addons::instances(&s);
    // Those that stay keep their number, and with it their copy.
    let mut next = before.iter().filter_map(|r| r.id.parse::<u32>().ok()).max().unwrap_or(0);
    let instances: Vec<addons::Instance> = wanted
        .into_iter()
        .map(|w| {
            let id = w.id.filter(|id| before.iter().any(|b| b.id == *id)).unwrap_or_else(|| {
                next += 1;
                next.to_string()
            });
            addons::Instance { id, server_id: w.server_id }
        })
        .collect();
    let public = if instances.is_empty() { Value::Null } else { cfg["replica"]["public"].clone() };
    let (old_servers, new_servers) = (unique(before.iter().map(|r| r.server_id.as_str())), unique(instances.iter().map(|r| r.server_id.as_str())));
    if let Some(port) = public["port"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0) {
        for id in new_servers.iter().filter(|id| !old_servers.contains(id)) {
            if ports::busy(&call.app, id, (&s.id, Holder::Replicas)).await?.contains(&port) {
                return Err(told(format!("Port {port} (the replicas' public port) is already used on {}.", name_of(id).unwrap_or("that server"))));
            }
        }
    }
    // These start again once to be ready for replicas: a list of changes, a set of servers.
    let primed = cfg["replica"]["primed"] == true;
    let restart = !instances.is_empty() && matches!(cfg["engine"].as_str(), Some("mariadb" | "mongodb")) && !primed;
    let list: Vec<Value> = instances.iter().map(|r| json!({ "id": r.id, "serverId": r.server_id })).collect();
    let mut replica = json!({ "enabled": !instances.is_empty(), "password": cfg["replica"]["password"], "instances": list, "public": public });
    if primed || restart {
        replica["primed"] = json!(true);
    }
    addons::save(&call.app, &s.id, json!({ "replica": replica })).await?;
    // One on another server than before is a new copy there.
    for old in before.iter().filter(|b| !instances.iter().any(|r| r.id == b.id && r.server_id == b.server_id)) {
        addons::remove_replica(&call.app, &s, old).await.map_err(|e| told(format!("{e:#}")))?;
    }
    s.database.as_mut().expect("it was looked at")["replica"] = replica.clone();
    let live = s.status == "running";
    if restart && live {
        redeploy(call, &me, &s.id).await?;
    } else if live && !(instances.is_empty() && before.is_empty()) {
        addons::ensure_replicas(&Run::quiet(&call.app), &mut s).await.map_err(|e| told(format!("{e:#}")))?;
    }
    if let Some(domain) = cfg["replica"]["public"]["domain"].as_str().filter(|d| !d.is_empty()) {
        // The name follows them: records and certificates where they run now.
        if let Ok(synced) = names::sync(&call.app, &s, &cfg["replica"]["public"], &public, &new_servers).await
            && public.is_object()
        {
            save_public(call, &s, "replica", &names::with_unreachable(&public, &synced.unreachable)).await?;
        }
        for id in old_servers.iter().filter(|id| !new_servers.contains(id)) {
            certificates::retire_for(&call.app, domain, id, &me.org.id).await?;
        }
    }
    if cfg["replica"]["public"]["allow"].as_array().is_some_and(|a| !a.is_empty()) {
        for id in unique(old_servers.iter().chain(&new_servers).map(String::as_str)) {
            let _ = allowlist::apply(&call.app, &id, None).await;
        }
    }
    let added = instances.iter().filter(|r| !before.iter().any(|b| b.id == r.id)).count();
    let removed = before.iter().filter(|b| !instances.iter().any(|r| r.id == b.id)).count();
    let more = |n: usize, what: &str| if n == 0 { String::new() } else { format!(", {n} {what}") };
    let message = format!("Read replicas of {}: {}{}{}", s.name, instances.len(), more(added, "added"), more(removed, "removed"));
    call.log_on(&me, &s, "service.updated", message).await;
    Ok(json!({ "started": !instances.is_empty() && live, "restarted": restart && live }))
}

async fn save_public(call: &Call, s: &Service, part: &str, public: &Value) -> Result<()> {
    sqlx::query("update service set database = jsonb_set(database, array[$2, 'public'], $3) where id = $1").bind(&s.id).bind(part).bind(public).execute(call.db()).await?;
    Ok(())
}

/// Whether the pooler runs, and how the replicas are doing.
pub async fn addon_status(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let s = service(call, &me).await?;
    if !has_replicas(&s) {
        return Ok(json!({ "pooler": null, "replicas": [] }));
    }
    let mut pooler = None;
    if s.database()["engine"] == "postgres" && s.database()["pooler"]["enabled"] == true {
        let runs = async |m: &Machine| m.docker.inspect_container(&addons::pooler_name(&s), None).await.is_ok_and(|i| i.state.and_then(|s| s.running) == Some(true));
        let m = call.app.machine(&s.server_id).await?;
        pooler = Some(if runs(&m).await { "running" } else { "stopped" });
    }
    let replicas: Vec<Value> = addons::statuses(&call.app, &s).await.unwrap_or_default().iter().map(addons::State::json).collect();
    Ok(json!({ "pooler": pooler, "replicas": replicas }))
}

pub async fn start_replica(call: &Call) -> Done {
    let (me, mut s) = for_addon(call, false).await?;
    me.need(Permission::ServicesDeploy)?;
    if s.status != "running" {
        return Err(told("Start the database first: a replica follows it."));
    }
    addons::start_replica(&Run::quiet(&call.app), &mut s, &call.text(1)?).await.map_err(|e| told(format!("{e:#}")))?;
    Ok(Value::Null)
}

/// Makes a replica the database. The public side of the add-ons goes: their ports and names were on the old servers.
pub async fn promote_replica(call: &Call) -> Done {
    let (me, s) = for_addon(call, false).await?;
    me.need(Permission::ServicesDeploy)?;
    let id = call.text(1)?;
    let all = addons::instances(&s);
    if !all.iter().any(|r| r.id == id) {
        return Err(told("That replica is gone."));
    }
    let cfg = s.database().clone();
    let mut without = s.clone();
    if let Some(d) = &mut without.database {
        for part in ["pooler", "replica"] {
            if d[part].is_object() {
                d[part]["public"] = Value::Null;
            }
        }
    }
    addons::promote(&Run::quiet(&call.app), &without, &id).await.map_err(|e| told(format!("{e:#}")))?;
    // Only after it worked: one that stops early leaves everything as it was.
    if cfg["pooler"].is_object() {
        save_public(call, &s, "pooler", &Value::Null).await?;
    }
    let servers = unique(all.iter().map(|r| r.server_id.as_str()));
    for (part, servers) in [("pooler", vec![s.server_id.clone()]), ("replica", servers)] {
        if cfg[part]["public"].is_object() {
            let _ = names::sync(&call.app, &s, &cfg[part]["public"], &Value::Null, &servers).await;
        }
    }
    redeploy(call, &me, &s.id).await?;
    call.log_on(&me, &s, "service.updated", format!("Promoted read replica {id} to be {}", s.name)).await;
    Ok(Value::Null)
}

/* Names and ports for the outside */

/// A name for a database: no wildcard.
fn is_hostname(name: &str) -> bool {
    let label = |l: &str| (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let end = name.rsplit('.').next().unwrap_or_default();
    name.len() <= 253 && name.contains('.') && name.split('.').all(label) && end.len() >= 2 && end.bytes().all(|b| b.is_ascii_lowercase())
}

async fn is_web_name(call: &Call, name: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("select exists (select 1 from domain where hostname = $1)").bind(name).fetch_one(call.db()).await?)
}

/// Whether the organization may use a name and no page of Serve has it.
async fn check_name(call: &Call, me: &Member, name: &str) -> Result<()> {
    may_use(call, me, name).await?;
    if crate::domains::is_of_status_page(&call.app, name).await? {
        return Err(told("That domain belongs to a status page."));
    }
    Ok(())
}

/// The public side of a PostgreSQL's pooler or of read replicas: a port with TLS, who may use it, and a name. The
/// replicas have one port on all their servers, and their name leads to all of them.
pub async fn set_addon_access(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        open: bool,
        port: Option<i64>,
        bind: Option<String>,
        allow: Option<Vec<String>>,
        domain: Option<String>,
        via: Option<String>,
    }
    let me = call.member_who_can(Permission::ServicesManage).await?;
    if !me.can(Permission::DomainsManage) {
        return Err(told("Public access needs the right to manage domains."));
    }
    let mut s = service(call, &me).await?;
    let which = call.text(1)?;
    let i: Input = call.arg(2)?;
    let is_pooler = match which.as_str() {
        "pooler" => true,
        "replicas" => false,
        _ => return Err(told("Invalid input")),
    };
    let cfg = s.database().clone();
    if is_pooler && cfg["engine"] != "postgres" {
        return Err(told("Connection pooling is for PostgreSQL databases."));
    }
    if !is_pooler && !has_replicas(&s) {
        return Err(told("This database has no read replicas."));
    }
    if s.parent_service_id.is_some() {
        return Err(told("Preview databases have no public access."));
    }
    check_host(&me, &s)?;
    if is_pooler && cfg["pooler"]["enabled"] != true {
        return Err(told("Turn on connection pooling first."));
    }
    let replicas = addons::instances(&s);
    if !is_pooler && replicas.is_empty() {
        return Err(told("Add a read replica first."));
    }
    if i.port.is_some_and(|p| !(1024..=65_535).contains(&p)) {
        return Err(told("port: Use a port from 1024 to 65535"));
    }
    if i.bind.as_deref().is_some_and(|b| !matches!(b, "0.0.0.0" | "127.0.0.1")) {
        return Err(told("bind: Choose every address or this machine"));
    }
    let name = i.domain.as_deref().map(|d| d.trim().to_lowercase()).map(|d| d.strip_suffix('.').map_or(d.clone(), str::to_owned)).filter(|d| !d.is_empty());
    // Clients check the certificate of a name: other engines' replicas use the database's own TLS for it.
    if !is_pooler && i.open && name.is_some() && cfg["engine"] != "postgres" && cfg["tls"]["enabled"] != true {
        return Err(told("Turn on TLS for the database first (Settings → TLS): a replica domain is reached over TLS."));
    }
    let part = if is_pooler { "pooler" } else { "replica" };
    let before = cfg[part]["public"].clone();
    let servers = if is_pooler { vec![s.server_id.clone()] } else { unique(replicas.iter().map(|r| r.server_id.as_str())) };
    let mut next = Value::Null;
    let mut without_ip: Vec<String> = Vec::new();
    if i.open {
        if let Some(name) = &name {
            if i.via.as_deref() == Some("tunnel") {
                return Err(told("Domains use their own port. Cloudflare Tunnels are no longer offered for them."));
            }
            if !is_hostname(name) {
                return Err(told("Enter a domain like pool.example.com."));
            }
            check_name(call, &me, name).await?;
            let taken: bool = sqlx::query_scalar(
                "select exists (select 1 from service where type = 'database' and (lower(database->>'domain') = $1
                   or (lower(database->'pooler'->'public'->>'domain') = $1 and not (id = $2 and $3))
                   or (lower(database->'replica'->'public'->>'domain') = $1 and not (id = $2 and not $3))))",
            )
            .bind(name)
            .bind(&s.id)
            .bind(is_pooler)
            .fetch_one(call.db())
            .await?;
            if taken || is_web_name(call, name).await? {
                return Err(told("That domain is already in use."));
            }
            for id in &servers {
                if names::public_ip(&call.app, id).await?.is_none() {
                    without_ip.push(id.clone());
                }
            }
            if without_ip.len() == servers.len() {
                return Err(told(match (is_pooler, servers.len()) {
                    (true, _) => "The database's server has no public IP, so a domain cannot reach the pooler.",
                    (false, 1) => "The replica's server has no public IP, so a domain cannot reach it.",
                    _ => "None of the replica servers has public IP, so a domain cannot reach them.",
                }));
            }
        }
        let allow = ranges(&i.allow.unwrap_or_default())?;
        // A port that was given out stays: clients and firewalls use it.
        let now = before["port"].as_i64().filter(|p| *p > 0);
        if let Some(now) = now.filter(|now| i.port.is_some_and(|p| p != *now)) {
            return Err(told(format!("The port is {now} and stays: clients and firewalls use it. Turn public access off and on again for a new one.")));
        }
        let holder = (s.id.as_str(), if is_pooler { Holder::Pooler } else { Holder::Replicas });
        let port = match now.or(i.port) {
            Some(port) => {
                if now.is_none() {
                    for id in &servers {
                        if ports::busy(&call.app, id, holder).await?.contains(&u16::try_from(port).unwrap_or(0)) {
                            return Err(told(format!("Port {port} is already used on one of the servers.")));
                        }
                    }
                }
                port
            }
            None => {
                let start = if is_pooler { 16_432 } else { engine(given_text(&cfg["engine"])).map_or(5432, |e| e.port) + 12_000 };
                ports::free(&call.app, &servers, holder, u16::try_from(start).unwrap_or(20_000)).await?.into()
            }
        };
        next = json!({ "port": port, "bind": i.bind.as_deref().unwrap_or("0.0.0.0"), "allow": if allow.is_empty() { Value::Null } else { json!(allow) }, "domain": name, "tunnelId": null });
    }
    let mut own = cfg[part].clone();
    own["public"] = next.clone();
    if !is_pooler {
        own["enabled"] = json!(true);
    }
    addons::save(&call.app, &s.id, json!({ part: own.clone() })).await?;
    s.database.as_mut().expect("it was looked at")[part] = own;
    // They start with the new settings first: the name's servers are asked through the open port, then DNS
    // follows, then the firewalls.
    let live = s.status == "running";
    if live {
        let run = Run::quiet(&call.app);
        let started = if is_pooler { addons::ensure_pooler(&run, &mut s).await } else { addons::ensure_replicas(&run, &mut s).await };
        started.map_err(|e| told(format!("{e:#}")))?;
    }
    let mut asked = next.clone();
    if !live && asked.is_object() {
        asked["port"] = Value::Null;
    }
    let synced = names::sync(&call.app, &s, &before, &asked, &servers).await?;
    let mut warnings = synced.warnings;
    if next.is_object() {
        save_public(call, &s, part, &names::with_unreachable(&next, &synced.unreachable)).await?;
    }
    let named = |ids: &[String]| replicas.iter().filter(|r| ids.contains(&r.server_id)).map(|r| format!("replica {}", r.id)).collect::<Vec<_>>();
    let host = name.as_deref().unwrap_or("the domain");
    if !synced.unreachable.is_empty() {
        let who = if is_pooler { "the pooler".to_owned() } else { named(&synced.unreachable).join(", ") };
        warnings.push(format!(
            "Port {} does not answer from the internet for {who}: a router or firewall in front of the server blocks it, so {host} leaves it out. Open the port there and save again.",
            next["port"]
        ));
    }
    for id in &servers {
        if let Err(e) = allowlist::apply(&call.app, id, None).await {
            warnings.push(format!("Firewall not updated: {e:#}"));
        }
    }
    let what = if next.is_object() { format!("public on port {}{}", next["port"], name.as_ref().map(|n| format!(" at {n}")).unwrap_or_default()) } else { "private".into() };
    call.log_on(&me, &s, "database.domain", format!("{} of {}: {what}", if is_pooler { "Pooler" } else { "Read replicas" }, s.name)).await;
    if !without_ip.is_empty() {
        let who = named(&without_ip);
        warnings.push(format!("{host} does not reach {}: {} no public IP.", who.join(", "), if who.len() == 1 { "its server has" } else { "their servers have" }));
    }
    Ok(json!({ "warnings": warnings, "port": next["port"] }))
}

/// Puts a database on a name, or takes it off with null. It gets a public port and speaks TLS with a certificate for
/// the name.
pub async fn save_domain(call: &Call) -> Done {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct More {
        #[serde(deserialize_with = "super::given")]
        allow: Option<Option<Vec<String>>>,
    }
    let me = call.member_who_can(Permission::DomainsManage).await?;
    let s = service(call, &me).await?;
    let (raw, via): (Option<String>, Option<String>) = (call.arg(1)?, call.arg(2)?);
    let more: More = call.arg::<Option<More>>(3)?.unwrap_or_default();
    if !s.is_database() || s.database.is_none() {
        return Err(told("Only databases get a database domain."));
    }
    if s.parent_service_id.is_some() {
        return Err(told("Preview databases cannot have a domain."));
    }
    let cfg = s.database().clone();
    let name = raw.map(|r| r.trim().to_lowercase()).map(|r| r.strip_suffix('.').map_or(r.clone(), str::to_owned)).filter(|r| !r.is_empty());
    let known = engine(given_text(&cfg["engine"])).ok_or_else(|| told("Unsupported database."))?;
    if name.is_some() && via.as_deref() == Some("tunnel") {
        return Err(told("Database domains use their own port. Cloudflare Tunnels are no longer offered for them."));
    }
    if name.is_some() && !known.tls {
        return Err(told(format!("Serve cannot turn on TLS for {}. Use a Cloudflare Tunnel for its domain.", known.label)));
    }
    let list = |v: &Value| v.as_array().map(|a| a.iter().map(|r| given_text(r).to_owned()).collect::<Vec<_>>()).unwrap_or_default();
    let mut allow = None;
    if let (Some(given), true) = (more.allow, name.is_some()) {
        let new = ranges(&given.unwrap_or_default())?;
        if new != list(&cfg["publicAllow"]) {
            // The same list as on the public access page, with the same rights.
            if !me.can(Permission::ServicesManage) || !me.can(Permission::ServicesDeploy) {
                return Err(told("Changing the allowed IPs needs the rights to manage and deploy this service."));
            }
            allow = Some(new);
        }
    }
    let sharing = async |name: &str| -> Result<Vec<(String, String, bool)>> {
        Ok(sqlx::query_as(
            "select s.server_id, p.organization_id, coalesce(s.database->>'domainTunnelId', '') <> '' from service s join project p on p.id = s.project_id
             where s.id <> $1 and s.type = 'database' and lower(s.database->>'domain') = $2",
        )
        .bind(&s.id)
        .bind(name)
        .fetch_all(call.db())
        .await?)
    };
    if let Some(name) = &name {
        if !is_hostname(name) {
            return Err(told("Enter a domain like db.example.com."));
        }
        // Whose it is comes first: what follows must not tell which names others use.
        check_name(call, &me, name).await?;
        if is_web_name(call, name).await? {
            return Err(told("That domain is already in use."));
        }
        // Databases of one server share a name on ports of their own: it leads to one address with one certificate.
        let others = sharing(name).await?;
        if others.iter().any(|(server, organization, tunnel)| *organization != me.org.id || *server != s.server_id || *tunnel) {
            return Err(told(if others.iter().any(|(server, organization, _)| *organization == me.org.id && *server != s.server_id) {
                "Another database uses that domain on a different server. A domain leads to one server: pick another name."
            } else if others.iter().any(|(.., tunnel)| *tunnel) {
                "Another database uses that domain. Through a Cloudflare Tunnel a domain leads to one database: pick another name."
            } else {
                "That domain is already in use."
            }));
        }
    }
    let (old, old_tunnel) = (cfg["domain"].as_str().filter(|d| !d.is_empty()), cfg["domainTunnelId"].as_str().filter(|t| !t.is_empty()));
    let opened = &cfg["domainOpened"];
    let mut next = cfg.clone();
    next["domain"] = json!(name);
    next["domainTunnelId"] = Value::Null;
    let mut port = Value::Null;
    if name.is_some() {
        // What the name turns on is noted, so that taking it off turns off exactly that.
        let was_public = cfg["publicPort"].as_i64().is_some_and(|p| p > 0) && cfg["publicBind"] != "127.0.0.1";
        let had_tls = cfg["tls"]["enabled"] == true;
        if cfg["publicPort"].as_i64().is_none_or(|p| p <= 0) {
            let start = u16::try_from(known.port + 10_000).unwrap_or(20_000);
            next["publicPort"] = json!(ports::free(&call.app, std::slice::from_ref(&s.server_id), (&s.id, Holder::Database), start).await?);
        }
        next["publicBind"] = json!("0.0.0.0");
        if let Some(allow) = allow {
            next["publicAllow"] = if allow.is_empty() { Value::Null } else { json!(allow) };
        }
        // A client must not be talked into plain text. MySQL's addresses cannot say that, and ClickHouse keeps
        // plain ports, so it stays a choice there. A mode someone chose stays.
        let mode = match &cfg["tls"]["mode"] {
            m if had_tls => {
                if m.is_null() {
                    json!("prefer")
                } else {
                    m.clone()
                }
            }
            _ if matches!(known.engine.as_str(), "postgres" | "mongodb") => json!("require"),
            _ => json!("prefer"),
        };
        next["tls"] = json!({ "enabled": true, "mode": mode });
        let bind = if opened["publicBind"].is_null() { &cfg["publicBind"] } else { &opened["publicBind"] };
        next["domainOpened"] = json!({ "public": opened["public"] == true || !was_public, "publicBind": bind, "tls": opened["tls"] == true || !had_tls });
        port = next["publicPort"].clone();
    } else if opened.is_object() {
        if opened["public"] == true {
            next["publicPort"] = if opened["publicBind"] == "127.0.0.1" { cfg["publicPort"].clone() } else { Value::Null };
            next["publicBind"] = if opened["publicBind"].is_null() { json!("0.0.0.0") } else { opened["publicBind"].clone() };
        }
        if opened["tls"] == true {
            next["tls"] = Value::Null;
        }
        next["domainOpened"] = Value::Null;
    }
    sqlx::query("update service set database = $2 where id = $1").bind(&s.id).bind(&next).execute(call.db()).await?;
    if let Some(tunnel) = old_tunnel {
        let _ = tunnels::sync_routes(&call.app, tunnel).await;
    }
    let mut warnings: Vec<String> = Vec::new();
    let mut ready = false;
    if let Some(name) = &name {
        match dns::account_for(&call.app, std::slice::from_ref(name), &me.org.id, None).await? {
            None => warnings.push(format!("Point {name} at this server's IP with an A record. If it is in Cloudflare, keep it DNS only (grey cloud).")),
            Some(account) => match names::public_ip(&call.app, &s.server_id).await? {
                None => warnings.push("Set the public IP of this server so the DNS record can point at it.".into()),
                Some(ip) => {
                    let point = async {
                        let client = Client::of_account(&call.app, &account).await?;
                        let Some(zone) = client.zone_of(name).await? else { return Ok(true) };
                        anyhow::Ok(client.point(&zone, name, &ip, false, DATABASE_MARK).await?.is_some())
                    };
                    match point.await {
                        Ok(true) => {}
                        Ok(false) => warnings.push(format!(
                            "{name} already has an A record for this server. Make sure it is DNS only (grey cloud): Cloudflare's proxy does not carry database traffic."
                        )),
                        Err(e) => warnings.push(format!("DNS record not created: {e:#}")),
                    }
                }
            },
        }
        match tls::ensure(&call.app, name, &s.server_id, &me.org.id).await? {
            Ok(_) => ready = tls::is_active(&call.app, &me.org.id, &s.server_id, name).await?,
            Err(why) => warnings.push(why),
        }
    }
    if let Some(old) = old.filter(|o| Some(*o) != name.as_deref()) {
        certificates::retire_for(&call.app, old, &s.server_id, &me.org.id).await?;
        // Another database on the name keeps its record.
        if sharing(old).await?.is_empty()
            && let Err(e) = remove_database_records(&call.app, old, &me.org.id).await
        {
            warnings.push(format!("The DNS record of {old} was not removed: {e:#}"));
        }
    }
    // It starts again once: now, or after the certificate that is still on its way.
    let changed = (name.is_some() && ready) || (name.is_none() && old.is_some() && old_tunnel.is_none());
    if changed && !matches!(s.status.as_str(), "idle" | "stopped") {
        redeploy(call, &me, &s.id).await?;
    }
    let message = name.as_ref().map_or_else(|| format!("Took {} off its domain", s.name), |n| format!("Put {} on {n}", s.name));
    call.log(&me, Entry { project_id: Some(&s.project_id), target: Some(("service", &s.id)), action: "database.domain", message, ..Entry::default() }).await;
    Ok(json!({ "warnings": warnings, "port": port }))
}

/// Asks again for the certificate of a database's name, or of its pooler's or replicas'.
pub async fn retry_certificate(call: &Call) -> Done {
    let me = call.member_who_can(Permission::DomainsManage).await?;
    let s = service(call, &me).await?;
    let which: Option<String> = call.arg(1)?;
    let cfg = s.database();
    if !cfg.is_object() {
        return Err(told("Not a database."));
    }
    let (name, servers) = match which.as_deref() {
        None | Some("database") => (&cfg["domain"], vec![s.server_id.clone()]),
        Some("pooler") => (&cfg["pooler"]["public"]["domain"], vec![s.server_id.clone()]),
        _ => (&cfg["replica"]["public"]["domain"], unique(addons::instances(&s).iter().map(|r| r.server_id.as_str()))),
    };
    let name = name.as_str().filter(|n| !n.is_empty()).ok_or_else(|| told("There is no domain to get a certificate for."))?;
    let mut problem = None;
    for id in servers {
        problem = problem.or(tls::ensure(&call.app, name, &id, &me.org.id).await?.err());
    }
    problem.map_or(Ok(Value::Null), |why| Err(told(why)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_settings() {
        assert!(is_hostname("db.example.com") && is_hostname("a-b.c.io"));
        for bad in ["db", "*.example.com", "a..b.com", "-a.com", "a.b1", "a_b.com", "a.c"] {
            assert!(!is_hostname(bad), "{bad}");
        }
        let given = json!({ "image": " ", "customConfig": " a=1 ", "tls": { "enabled": true, "x": 1 }, "healthcheck": { "interval": 5, "retries": null }, "password": "no", "extraArgs": " -c x=1 " });
        assert_eq!(
            Value::Object(checked(given.as_object().unwrap()).unwrap()),
            json!({ "image": null, "customConfig": " a=1 ", "tls": { "enabled": true }, "healthcheck": { "interval": 5, "retries": null }, "extraArgs": "-c x=1" })
        );
        assert!(checked(json!({ "healthcheck": { "interval": 0 } }).as_object().unwrap()).is_err());
        assert!(checked(json!({ "hostAuthMethod": "none" }).as_object().unwrap()).is_err());
    }
}
