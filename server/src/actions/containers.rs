//! Containers that Serve did not make, and how a server is doing.

use bollard::query_parameters::{RestartContainerOptionsBuilder, StopContainerOptionsBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{Call, Done, Result, services::rules, told};
use crate::{
    access::{limits, permissions::Permission, session::Member},
    adopt::{self, Wish, is_system},
    common::activity::Entry,
    docker::{self, label},
    git::{Login, clone},
    machine::LOCAL,
    servers,
};

fn checked_id(id: &str) -> Result<()> {
    let fine = (12..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if fine { Ok(()) } else { Err(told("Container not found.")) }
}

/// Starts, stops or restarts a container that is not a service's.
pub async fn control(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        server_id: Option<String>,
        id: String,
        action: String,
    }
    let i: Input = call.arg(0)?;
    checked_id(&i.id)?;
    let (me, row) = servers::managed(&call.app, &call.headers, i.server_id.as_deref().unwrap_or(LOCAL)).await?;
    let m = call.app.machine(&row.id).await?;
    let info = docker::found(m.docker.inspect_container(&i.id, None).await).map_err(anyhow::Error::from)?.ok_or_else(|| told("Container not found."))?;
    let info = json!(info);
    let labels = &info["Config"]["Labels"];
    let name = info["Name"].as_str().unwrap_or_default().trim_start_matches('/');
    if labels[label::SERVICE].as_str().is_some_and(|s| !s.is_empty()) {
        return Err(told("This container belongs to a service. Use the service page instead."));
    }
    if is_system(labels, name) {
        return Err(told("The dashboard's own containers cannot be controlled here."));
    }
    if i.action != "stop" {
        need_free_data(&m.docker, &info).await?;
    }
    let done = match i.action.as_str() {
        "start" => docker::done(m.docker.start_container(&i.id, None).await, &[304]),
        "stop" => docker::done(m.docker.stop_container(&i.id, Some(StopContainerOptionsBuilder::default().t(15).build())).await, &[304]),
        "restart" => m.docker.restart_container(&i.id, Some(RestartContainerOptionsBuilder::default().t(10).build())).await,
        _ => return Err(told("Unknown action.")),
    };
    done.map_err(|e| told(docker::reason(&e)))?;
    let verb = match i.action.as_str() {
        "stop" => "Stopped",
        "start" => "Started",
        _ => "Restarted",
    };
    let place = if m.is_local() { String::new() } else { format!(" on {}", row.name) };
    call.log(&me, Entry { action: &format!("server.container.{}", i.action), message: format!("{verb} container {name}{place}"), ..Entry::default() }).await;
    Ok(Value::Null)
}

/// One whose data another running container uses must not start: two databases on one folder damage it. A service that
/// took the data over is such another.
async fn need_free_data(d: &bollard::Docker, info: &Value) -> Result<()> {
    let own: Vec<&str> = info["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "volume" && m["RW"] != false).filter_map(|m| m["Name"].as_str()).collect();
    if own.is_empty() {
        return Ok(());
    }
    for c in d.list_containers(None).await.map_err(anyhow::Error::from)? {
        let c = json!(c);
        let shares = c["Mounts"].as_array().into_iter().flatten().any(|m| m["Type"] == "volume" && m["Name"].as_str().is_some_and(|n| own.contains(&n)));
        if c["Id"] != info["Id"] && shares {
            let name = c["Names"][0].as_str().or(c["Id"].as_str().and_then(|id| id.get(..12))).unwrap_or_default().trim_start_matches('/').to_owned();
            let what = if c["Labels"][label::SERVICE].is_string() { " (it is a Serve service)" } else { "" };
            return Err(told(format!("{name} is running on the same data{what}. Stop it first: two containers on one data directory corrupt it.")));
        }
    }
    Ok(())
}

/// How a server is doing while it is checked.
pub async fn progress(call: &Call) -> Done {
    #[derive(FromRow)]
    struct Row {
        status: String,
        status_message: Option<String>,
        setup_log: Option<String>,
        info: Option<Value>,
        host_key: Option<String>,
        tunnel: Option<Value>,
        tailscale: Option<Value>,
    }
    let (_, row) = servers::managed(&call.app, &call.headers, &call.text(0)?).await?;
    let r: Row = sqlx::query_as("select status, status_message, setup_log, info, host_key, tunnel, tailscale from server where id = $1").bind(&row.id).fetch_one(call.db()).await?;
    let filled = |v: &Value| v.as_str().is_some_and(|t| !t.is_empty());
    // Whether one that connects out is connected; its keys stay here.
    let tunnel = r.tunnel.filter(Value::is_object).map(|t| json!({ "connectedAt": t["connectedAt"], "joined": filled(&t["clientKey"]) }));
    let tailscale = r.tailscale.filter(Value::is_object).map(|t| json!({ "joined": filled(&t["joinedAt"]) && !filled(&t["tokenHash"]), "address": t["address"] }));
    Ok(json!({ "status": r.status, "statusMessage": r.status_message, "setupLog": r.setup_log, "info": r.info, "hostKey": r.host_key, "tunnel": tunnel, "tailscale": tailscale }))
}

/* Moving one into a project */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    server_id: String,
    container_id: String,
}

/// The service gets the container's folders, ports and networks: only for those who may give host access.
async fn mover(call: &Call, p: &Place) -> Result<Member> {
    checked_id(&p.container_id)?;
    let me = call.member_who_can(Permission::ServicesManage).await?;
    if !me.is_instance_admin || !me.is_root {
        return Err(told("Only admins of the Root organization can move containers into projects."));
    }
    servers::managed(&call.app, &call.headers, &p.server_id).await?;
    servers::for_deploys(&call.app, Some(&p.server_id), &me.org.id).await?.map_err(told)?;
    Ok(me)
}

/// What moving would make, and where it can go. Secrets stay here.
pub async fn preview(call: &Call) -> Done {
    let place: Place = call.arg(0)?;
    let me = mover(call, &place).await?;
    let m = call.app.machine(&place.server_id).await?;
    let p = adopt::planned(&call.app, &m, &place.container_id).await.map_err(|e| told(format!("{e:#}")))?;
    let works = match &p.database {
        Some(d) => adopt::signs_in(&m, &p, &d.password).await,
        None => false,
    };
    let projects: Vec<(String, String)> = sqlx::query_as("select id, name from project where organization_id = $1 order by name").bind(&me.org.id).fetch_all(call.db()).await?;
    let ids: Vec<&String> = projects.iter().map(|(id, _)| id).collect();
    let environments: Vec<(String, String, String)> =
        sqlx::query_as("select id, name, project_id from environment where project_id = any($1) order by created_at, id").bind(ids).fetch_all(call.db()).await?;
    let logins: Vec<(String, String, String)> =
        sqlx::query_as("select id, name, provider from git_credential where organization_id = $1 order by name").bind(&me.org.id).fetch_all(call.db()).await?;
    let database = p.database.as_ref().map(|d| {
        let mut out = json!(d);
        out.as_object_mut().map(|o| o.remove("password"));
        out["passwordFound"] = (!d.password.is_empty()).into();
        out["loginWorks"] = works.into();
        out
    });
    let port = |v: &Value| {
        let address = if v["bindAddress"] == "127.0.0.1" { "127.0.0.1:" } else { "" };
        format!("{address}{}→{}{}", v["host"], v["container"], if v["protocol"] == "udp" { "/udp" } else { "" })
    };
    Ok(json!({
        "name": p.container.name,
        "running": p.container.running,
        "image": p.image_label,
        "envKeys": p.env.iter().map(|e| &e.key).collect::<Vec<_>>(),
        "volumes": p.volumes.iter().map(|v| json!({ "source": v["source"], "mountPath": v["mountPath"], "kind": v["kind"] })).collect::<Vec<_>>(),
        "ports": p.ports.iter().map(port).collect::<Vec<_>>(),
        "networks": p.networks,
        "hostname": p.hostname,
        "notes": p.notes,
        "blockers": p.blockers,
        "database": database,
        "databaseProblems": p.database_problems,
        "git": p.git,
        "credentials": logins.iter().map(|(id, name, provider)| json!({ "id": id, "name": name, "provider": provider })).collect::<Vec<_>>(),
        "projects": projects.iter().map(|(id, name)| {
            let own = environments.iter().filter(|(_, _, project)| project == id).map(|(id, name, _)| json!({ "id": id, "name": name }));
            json!({ "id": id, "name": name, "environments": own.collect::<Vec<_>>() })
        }).collect::<Vec<_>>(),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    repository: String,
    branch: Option<String>,
    credential_id: Option<String>,
}

/// Where it is built from after the move.
async fn repository(call: &Call, me: &Member, r: Repository) -> Result<Value> {
    let url = rules::repository(&r.repository)?;
    let branch = r.branch.as_deref().map_or("main", str::trim);
    if branch.is_empty() || branch.len() > 200 {
        return Err(told("branch: Enter a branch"));
    }
    let login = r.credential_id.filter(|id| !id.is_empty());
    if let Some(id) = &login {
        let l = Login::of(&call.app, id, &me.org.id).await?.ok_or_else(|| told("Git connection not found."))?;
        // The token only goes to the repository's own server.
        if url.to_lowercase().starts_with("http") {
            clone::check_host(&l, &url).map_err(|e| told(format!("{e:#}")))?;
        }
    }
    Ok(json!({ "repository": url, "branch": branch, "credentialId": login }))
}

pub async fn take(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        #[serde(flatten)]
        place: Place,
        project_id: String,
        environment_id: String,
        name: Option<String>,
        r#as: String,
        mode: Option<String>,
        password: Option<String>,
        git: Option<Repository>,
    }
    let i: Input = call.arg(0)?;
    let (as_database, copy) = (i.r#as == "database", i.mode.as_deref() == Some("copy"));
    if !as_database && i.r#as != "container" {
        return Err(told("Choose a database or a container."));
    }
    let me = mover(call, &i.place).await?;
    let project: bool =
        sqlx::query_scalar("select exists (select 1 from project where id = $1 and organization_id = $2)").bind(&i.project_id).bind(&me.org.id).fetch_one(call.db()).await?;
    if !project {
        return Err(told("Project not found."));
    }
    let environment: bool =
        sqlx::query_scalar("select exists (select 1 from environment where id = $1 and project_id = $2)").bind(&i.environment_id).bind(&i.project_id).fetch_one(call.db()).await?;
    if !environment {
        return Err(told("Environment not found."));
    }
    let git = match i.git.filter(|_| !as_database) {
        Some(r) => Some(repository(call, &me, r).await?),
        None => None,
    };
    let reserved = limits::require_service(&call.app, &me.org.id, if as_database { "database" } else { "app" }, &i.place.server_id).await?;
    let m = call.app.machine(&i.place.server_id).await?;
    let made = async {
        let p = adopt::planned(&call.app, &m, &i.place.container_id).await?;
        let wish = Wish {
            project_id: &i.project_id,
            environment_id: &i.environment_id,
            name: i.name.as_deref().map(str::trim),
            as_database,
            copy,
            password: i.password.as_deref(),
            git,
            user_id: &me.user.id,
        };
        adopt::adopt(&call.app, &m, p, wish, &reserved).await
    };
    let (id, name, deployment) = made.await.map_err(|e| told(format!("{e:#}")))?;
    let message = format!("{} container {name} into the project", if copy { "Copied" } else { "Moved" });
    call.log(&me, Entry { project_id: Some(&i.project_id), target: Some(("service", &id)), action: "service.created", message, ..Entry::default() }).await;
    Ok(json!({ "id": id, "projectId": i.project_id, "deploymentId": deployment }))
}
