//! Containers made outside Serve that become services.

pub mod plan;

use anyhow::bail;
use serde_json::{Value, json};

use self::plan::Plan;
use crate::{
    App, Shared,
    access::limits::Reserved,
    actions::services::{create::random_secret, rules::default_runtime},
    common::ids::new_id,
    databases::engines::engine,
    deploy::{
        handoff::{Handoff, Pair},
        queue::{self as deploys, New},
        volumes,
    },
    docker::{self, label},
    machine::Machine,
    services::{free_name, free_slug},
};

/// Serve's own containers: the proxy, helpers and the dashboard's.
pub fn is_system(labels: &Value, name: &str) -> bool {
    let has = |key: &str| labels[key].as_str().is_some_and(|v| !v.is_empty());
    if has(label::SERVICE) {
        return false;
    }
    let own_proxy = std::env::var("SERVE_PROXY_CONTAINER").is_ok_and(|n| n == name);
    has(label::MANAGED)
        || has(label::KIND)
        || labels["com.docker.compose.project"] == "serve"
        || own_proxy
        || matches!(name, "serve" | "serve-worker" | "serve-db" | "serve-proxy" | "serve-host-shell")
}

/// Reads a container and plans the service that takes its place.
pub async fn planned(app: &App, m: &Machine, id: &str) -> anyhow::Result<Plan> {
    let Some(info) = docker::found(m.docker.inspect_container(id, None).await)? else { bail!("Container not found.") };
    let info = json!(info);
    let labels = &info["Config"]["Labels"];
    let name = info["Name"].as_str().unwrap_or_default().trim_start_matches('/').to_owned();
    if labels[label::SERVICE].as_str().is_some_and(|s| !s.is_empty()) {
        bail!("This container already belongs to a Serve service.");
    }
    if is_system(labels, &name) {
        bail!("Serve's own containers cannot be moved.");
    }
    let image = docker::found(m.docker.inspect_image(info["Image"].as_str().unwrap_or_default()).await)?.map_or(Value::Null, |i| json!(i));
    let mut p = plan::plan(&info, &image);
    // The port that the image declares is a guess: the container says which ones it listens on.
    if p.container.running
        && let Ok((_, said)) = docker::exec(&m.docker, &p.container.id, &["cat", "/proc/net/tcp", "/proc/net/tcp6"], &[]).await
        && said.contains("local_address")
    {
        let before = p.port;
        p.port = plan::port(p.port, &plan::listening(&said), &p.exposed);
        if let (Some(port), None) = (before, p.port) {
            p.notes.push(format!("It does not listen on port {port}: Serve checks that it keeps running instead."));
        }
    }
    // Serve's own networks are joined the usual way.
    let own = m.network();
    p.networks.retain(|n| {
        let net = n["name"].as_str().unwrap_or_default();
        net != own && !net.strip_prefix("serve").is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_']))
    });
    if name.ends_with("-before-serve") {
        p.blockers.push("This container was replaced by a Serve service already.".into());
    }
    if image.is_null() {
        p.notes.push("Its image is not on the server any more by name; Serve runs it by its id.".into());
    }
    // Two containers on one data folder damage it.
    let outside: Vec<&str> = p.volumes.iter().filter(|v| v["external"] == true || v["kind"] == "bind").filter_map(|v| v["source"].as_str()).collect();
    if !outside.is_empty() {
        let user: Option<String> = sqlx::query_scalar(
            "select name from service where server_id = $1 and (database->>'dataVolume' = any($2)
               or exists (select 1 from jsonb_array_elements(coalesce(runtime->'volumes', '[]')) v where v->'external' = 'true' and v->>'source' = any($2))) order by created_at limit 1",
        )
        .bind(&m.row.id)
        .bind(&outside)
        .fetch_optional(&app.db)
        .await?;
        p.blockers.extend(user.map(|name| format!("Its data is used by the service {name} already.")));
    }
    let busy: bool = sqlx::query_scalar("select exists (select 1 from deployment where adopt->>'containerId' = $1 and status in ('queued', 'building', 'deploying'))")
        .bind(&p.container.id)
        .fetch_one(&app.db)
        .await?;
    if busy {
        p.blockers.push("A move of this container is running already.".into());
    }
    Ok(p)
}

/// Whether a password opens the running database.
pub async fn signs_in(m: &Machine, p: &Plan, password: &str) -> bool {
    let Some(d) = &p.database else { return false };
    let command = match d.engine.as_str() {
        // Over its own address: the image trusts the socket and 127.0.0.1 without a password.
        "postgres" => {
            r#"IP=$(hostname -i 2>/dev/null | awk '{print $1}'); PGPASSWORD="$SERVE_PW" psql -X -h "${IP:-127.0.0.1}" -U "$SERVE_USER" -d "$SERVE_DB" -tAc "select 'serve-ok'""#
        }
        "mysql" | "mariadb" => r#"C=$(command -v mariadb || command -v mysql); MYSQL_PWD="$SERVE_PW" "$C" -h127.0.0.1 -uroot -N -e "select 'serve-ok'""#,
        "redis" | "valkey" => r#"C=$(command -v valkey-cli || command -v redis-cli); R=$(REDISCLI_AUTH="$SERVE_PW" "$C" ping 2>&1); [ "$R" = PONG ] && echo serve-ok"#,
        "mongodb" => {
            r#"C=$(command -v mongosh || command -v mongo); "$C" --quiet -u "$SERVE_USER" -p "$SERVE_PW" --authenticationDatabase admin --eval "if (db.runCommand({ ping: 1 }).ok) print('serve-ok')""#
        }
        _ => return false,
    };
    let env = [format!("SERVE_PW={password}"), format!("SERVE_USER={}", d.username), format!("SERVE_DB={}", d.database)];
    docker::exec(&m.docker, &p.container.id, &["sh", "-c", command], &env).await.is_ok_and(|(code, said)| code == 0 && said.contains("serve-ok"))
}

/// The container's name as the service's private one, unless another service answers to it.
async fn free_hostname(app: &App, environment_id: &str, wanted: Option<&str>) -> sqlx::Result<Option<String>> {
    let Some(wanted) = wanted.filter(|w| plan::is_hostname(w) && !w.starts_with("serve-")) else { return Ok(None) };
    let taken: bool = sqlx::query_scalar("select exists (select 1 from service where slug = $1 or starts_with($1, slug || '-') or (environment_id = $2 and hostname = $1))")
        .bind(wanted)
        .bind(environment_id)
        .fetch_one(&app.db)
        .await?;
    Ok((!taken).then(|| wanted.to_owned()))
}

/// A valid name of any text: "Uptime Kuma" is "Uptime-Kuma".
fn service_name(text: &str) -> String {
    let dashed = text.split_whitespace().collect::<Vec<_>>().join("-");
    let plain: String = dashed.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let mut name = plain.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    name.truncate(60);
    let name = name.trim_end_matches('-');
    if name.is_empty() { "service".into() } else { name.into() }
}

pub struct Wish<'a> {
    pub project_id: &'a str,
    pub environment_id: &'a str,
    pub name: Option<&'a str>,
    pub as_database: bool,
    /// The container goes on running, and the service gets a copy of its data.
    pub copy: bool,
    /// When the one in its variables is wrong or missing.
    pub password: Option<&'a str>,
    /// Built from this repository from the next deployment on.
    pub git: Option<Value>,
    pub user_id: &'a str,
}

/// Makes the service, and queues the deployment that takes over from the container or copies it: the service's id, its
/// name, and the deployment.
pub async fn adopt(app: &Shared, m: &Machine, p: Plan, w: Wish<'_>, reserved: &Reserved) -> anyhow::Result<(String, String, String)> {
    if let Some(why) = p.blockers.first() {
        bail!(why.clone());
    }
    let password = w.password.filter(|p| !p.is_empty()).or(p.database.as_ref().map(|d| d.password.as_str())).unwrap_or_default().to_owned();
    if w.as_database {
        if p.database.is_none() {
            bail!(p.database_problems.first().cloned().unwrap_or_else(|| "This container cannot move as a database. Move it as a container.".into()));
        }
        if !signs_in(m, &p, &password).await {
            bail!("Serve could not sign in to the database with this password. Type the right one, or use it as a container.");
        }
    }
    let id = new_id();
    let name = free_name(&app.db, w.environment_id, &service_name(w.name.filter(|n| !n.is_empty()).unwrap_or(&p.container.name))).await?;
    let slug = free_slug(&app.db, &name).await?;
    let hostname = free_hostname(app, w.environment_id, p.hostname.as_deref()).await?;
    let base = json!({
        // A copy has its name in the project only: on the old networks the original answers.
        "networks": if w.copy { json!([]) } else { json!(p.networks) },
        "memoryLimit": p.memory_limit,
        "cpuLimit": p.cpu_limit,
        "shmSize": p.shm_size,
        "privileged": p.privileged,
        "capAdd": p.cap_add,
        "capDrop": p.cap_drop,
        "noNewPrivileges": p.no_new_privileges,
        "securityOpt": p.security_opt,
        "cpuset": p.cpuset,
        "cpuWeight": p.cpu_weight,
        "swapLimit": p.swap_limit,
        "extraHosts": p.extra_hosts,
    });
    let runtime = |port: Option<i64>, more: Value| {
        let mut out = default_runtime(port);
        [&base, &more].into_iter().flat_map(|v| v.as_object().into_iter().flatten()).for_each(|(k, v)| out[k] = v.clone());
        reserved.fill(&mut out);
        out
    };
    let mut copied = Vec::new();
    let (kind, source, runtime, database) = if let Some(d) = p.database.as_ref().filter(|_| w.as_database) {
        let settings: Vec<&Value> = d.volumes.iter().filter(|v| !w.copy || (v["kind"] == "bind" && v["readOnly"] == true)).collect();
        let restart = if p.restart_policy == "no" { "unless-stopped" } else { &p.restart_policy };
        let mut cfg = json!({
            "engine": d.engine, "version": d.version, "image": p.image, "username": d.username, "password": app.cipher.encrypt(&password), "database": d.database, "extraArgs": d.extra_args,
            // The original keeps its port.
            "publicPort": d.public_port.filter(|_| !w.copy), "backupSchedule": null, "backupRetention": 7, "s3DestinationId": null,
        });
        if !w.copy {
            // A copy starts on a volume of its own, laid out as Serve lays them out.
            cfg["dataVolume"] = json!(d.data_volume);
            cfg["dataMountPath"] = json!(d.data_mount_path);
            cfg["pgdata"] = json!(d.pgdata);
            if let Some(bind) = &d.public_bind {
                cfg["publicBind"] = json!(bind);
            }
        }
        (d.engine.as_str(), None, runtime(engine(&d.engine).map(|e| e.port), json!({ "restartPolicy": restart, "volumes": settings })), Some(cfg))
    } else {
        let (outside, rest): (Vec<Value>, Vec<Value>) = p.volumes.iter().cloned().partition(|v| v["external"] == true);
        // A copy gets volumes of its own, filled before its first start. Folders of the server stay shared: two
        // containers may use one folder, and Serve cannot tell a file from one.
        let volumes = if w.copy {
            let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().to_owned();
            let own = volumes::missing(&outside.iter().map(|v| text(v, "mountPath")).collect::<Vec<_>>(), &[]);
            for v in &own {
                if let Some(from) = outside.iter().find(|o| text(o, "mountPath").trim_end_matches('/') == text(v, "mountPath").trim_end_matches('/')) {
                    copied.push(Pair { from: text(from, "source"), to: volumes::name(&slug, &text(v, "source")) });
                }
            }
            rest.into_iter().chain(own).collect()
        } else {
            p.volumes.clone()
        };
        let more = json!({
            "restartPolicy": p.restart_policy,
            "volumes": volumes,
            // The original keeps its ports.
            "ports": if w.copy { json!([]) } else { json!(p.ports) },
            "entrypoint": p.entrypoint,
            "workingDir": p.working_dir,
            "user": p.user,
            "init": p.init,
            // The image is here already, and may be nowhere else.
            "pullPolicy": "missing",
            "detectPort": false,
        });
        ("app", Some(json!({ "type": "image", "image": p.image, "registryId": null, "registryUsername": null, "registryPassword": null })), runtime(p.port, more), None)
    };
    let is_app = kind == "app";
    let mut tx = app.db.begin().await?;
    sqlx::query(
        "insert into service (id, project_id, environment_id, server_id, name, slug, hostname, type, source, runtime, database, webhook_secret) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(&id)
    .bind(w.project_id)
    .bind(w.environment_id)
    .bind(&m.row.id)
    .bind(&name)
    .bind(&slug)
    .bind(hostname)
    .bind(if is_app { "app" } else { "database" })
    .bind(source)
    .bind(runtime)
    .bind(database)
    .bind(random_secret(24))
    .execute(&mut *tx)
    .await?;
    for v in p.env.iter().filter(|_| is_app) {
        sqlx::query("insert into env_var (id, service_id, key, value, build_time, runtime) values ($1, $2, $3, $4, false, true)")
            .bind(new_id())
            .bind(&id)
            .bind(&v.key)
            .bind(app.cipher.encrypt(&v.value))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let handoff = Handoff { container_id: p.container.id, name: p.container.name, mode: w.copy.then(|| "copy".into()), volumes: copied, git: w.git.filter(|_| is_app) };
    let deployment = deploys::queue(app, &id, "create", New { user_id: Some(w.user_id.into()), adopt: Some(json!(handoff)), ..New::default() }).await?;
    Ok((id, name, deployment))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for (text, name) in [(" Uptime Kuma ", "Uptime-Kuma"), ("shop_db--1", "shopdb-1"), ("--", "service"), ("é", "service")] {
            assert_eq!(service_name(text), name);
        }
        assert_eq!(service_name(&"a-".repeat(40)).len(), 59);
        assert!(is_system(&json!({ "serve.kind": "x" }), "a") && is_system(&json!({}), "serve-db") && !is_system(&json!({ "serve.service": "x", "serve.managed": "true" }), "a"));
    }
}
