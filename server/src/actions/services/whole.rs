//! What is done to a service as a whole: removed, copied, moved to another server, updated.

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{super::account::prove, rules};
use crate::{
    access::{limits, permissions::Permission, session::Member},
    actions::{Call, Done, Result, deployments, told},
    cloudflare::tunnels::{self, Tunnel},
    common::activity::Entry,
    dashboard::{Service, servers},
    databases::{addons, ports},
    deploy::queue::{self as deploys, New},
    domains,
    domains::dns::{Client, MARK},
    git::pulls,
    images::{self, scan, updates},
    mesh, proxy,
    servers::for_deploys,
    services::{
        copies::{self, By, One},
        leftovers::Leftovers,
        previews,
        teardown::{self, How, queue_removal, remove_database_records},
        uses_outside,
    },
};

async fn service(call: &Call, me: &Member) -> Result<Service> {
    Ok(Service::find(call.db(), me, &call.text(0)?).await?)
}

fn warned(left: Option<String>) -> Value {
    left.map_or(Value::Null, |w| json!({ "warning": w }))
}

pub async fn delete(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = service(call, &me).await?;
    prove(call, &me.user.id, call.arg::<Option<String>>(2)?.as_deref()).await?;
    let how = How { volumes: call.arg::<Option<bool>>(1)?.unwrap_or(false), user_id: Some(&me.user.id), ..How::default() };
    let left = teardown::teardown(&call.app, std::slice::from_ref(&s), how).await?;
    let entry = Entry { project_id: Some(&s.project_id), action: "service.deleted", message: format!("Deleted {}", s.name), ..Entry::default() };
    call.log(&me, entry).await;
    Ok(warned(left))
}

/* Previews */

async fn parent(call: &Call, me: &Member, kind: &str) -> Result<Service> {
    let s = service(call, me).await?;
    if s.r#type != "app" || s.parent_service_id.is_some() {
        return Err(told("Previews are for apps."));
    }
    if s.source()["type"] != kind {
        return Err(told(if kind == "git" { "This app is not built from a repository." } else { "This app does not run an image." }));
    }
    if !s.previews_enabled {
        return Err(told("Preview deployments are off. Turn them on in Settings → Previews."));
    }
    Ok(s)
}

pub async fn remove_preview(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let p = service(call, &me).await?;
    let (Some(parent), Some(pr)) = (p.parent_service_id.as_deref().filter(|_| p.r#type == "app"), p.preview_pr) else {
        return Err(told("This is not a pull request preview."));
    };
    let parent = Service::load(call.db(), parent).await?.ok_or_else(|| told("The app of this preview no longer exists."))?;
    previews::remove(&call.app, &parent, pr).await?;
    Ok(Value::Null)
}

async fn open_pulls(call: &Call, s: &Service) -> Result<Vec<pulls::Pull>> {
    pulls::open(&call.app, s).await.map_err(|e| told(format!("{e:#}")))
}

pub async fn list_pulls(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let s = parent(call, &me, "git").await?;
    let all = open_pulls(call, &s).await?;
    let made: Vec<(String, Option<i32>)> = sqlx::query_as("select id, preview_pr from service where parent_service_id = $1").bind(&s.id).fetch_all(call.db()).await?;
    let one = |p: pulls::Pull| {
        let preview = made.iter().find(|(_, pr)| *pr == Some(p.number)).map(|(id, _)| id);
        json!({ "number": p.number, "title": p.title, "branch": p.branch, "author": p.author, "fork": p.fork, "url": p.url, "updatedAt": p.updated_at, "previewId": preview })
    };
    Ok(all.into_iter().map(one).collect())
}

async fn deploy(call: &Call, s: &Service, pull: &pulls::Pull) -> Done {
    let made = previews::deploy(&call.app, s, pull).await.map_err(|e| told(format!("{e:#}")))?;
    let made = made.ok_or_else(|| told("The preview could not be created."))?;
    Ok(json!({ "previewId": made.id, "deploymentId": made.deployment_id }))
}

/// The preview of one open pull request, read again from the provider.
pub async fn deploy_pull(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let number: i32 = call.arg(1)?;
    if number < 1 {
        return Err(told("Use a number from 1 up"));
    }
    let s = parent(call, &me, "git").await?;
    let all = open_pulls(call, &s).await?;
    let pull = all.iter().find(|p| p.number == number).ok_or_else(|| told(format!("Pull request #{number} is not open.")))?;
    if pull.fork {
        return Err(told("Pull requests from forks are not deployed: they would run outside code with this app's variables."));
    }
    deploy(call, &s, pull).await
}

/// The preview of an app from an image: a number and the tag it runs.
pub async fn deploy_image(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        pr: i32,
        tag: String,
    }
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let i: Input = call.arg(1)?;
    if !(1..=1_000_000_000).contains(&i.pr) || i.tag.trim().is_empty() || i.tag.trim().len() > 200 {
        return Err(told("Enter a pull request number and a tag"));
    }
    let s = parent(call, &me, "image").await?;
    let image = previews::image_with(s.source()["image"].as_str().unwrap_or_default(), &i.tag).ok_or_else(|| told("Use an image tag like pr-12, or a digest like sha256:…."))?;
    deploy(call, &s, &pulls::Pull { number: i.pr, title: Some(format!("Image {image}")), image: Some(image), ..Default::default() }).await
}

/* Copies */

/// The projects of the organization that a member reaches, with their environments.
pub async fn places(call: &Call, me: &Member) -> Result<Vec<Value>> {
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "select p.id, p.name, e.id, e.name from environment e join project p on p.id = e.project_id where p.organization_id = $1 order by p.name, p.id, e.created_at",
    )
    .bind(&me.org.id)
    .fetch_all(call.db())
    .await?;
    let mut out: Vec<Value> = Vec::new();
    for (project, name, id, environment) in rows.into_iter().filter(|r| me.can_access_project(&r.0)) {
        let environment = json!({ "id": id, "name": environment });
        match out.last_mut().filter(|p| p["id"] == *project) {
            Some(p) => p["environments"].as_array_mut().expect("it was made with a list").push(environment),
            None => out.push(json!({ "id": project, "name": name, "environments": [environment] })),
        }
    }
    Ok(out)
}

pub async fn clone_targets(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let servers = servers::for_organization(call.db(), &me.org.id).await?;
    let servers: Vec<Value> = servers.iter().filter(|s| s.is_local || s.status == "ready").map(|s| json!({ "id": s.id, "name": s.name })).collect();
    Ok(json!({ "projects": places(call, &me).await?, "servers": servers }))
}

/// What a member may take along in a copy.
pub fn by(me: &Member) -> By<'_> {
    By { user_id: Some(&me.user.id), sees_secrets: me.can(Permission::VariablesViewSecrets), host_access: me.is_instance_admin && me.is_root }
}

pub async fn clone(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        name: Option<String>,
        environment_id: String,
        server_id: String,
        #[serde(default)]
        copy_data: bool,
    }
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let i: Input = call.arg(1)?;
    let name = i.name.as_deref().map(rules::name).transpose()?;
    let s = service(call, &me).await?;
    if s.parent_service_id.is_some() {
        return Err(told("Previews cannot be cloned: clone the app they belong to."));
    }
    crate::actions::projects::project_of(call, &me, &i.environment_id).await?;
    let server = for_deploys(&call.app, Some(&i.server_id), &me.org.id).await?.map_err(told)?;
    let distribution = s.distribution.clone().filter(|_| server.id == s.server_id);
    limits::require_copies(&call.app, &me.org.id, &[(s.r#type.clone(), s.runtime.clone(), distribution)]).await?;
    // Reading the data to copy it is a backup's right too.
    if i.copy_data {
        me.need(Permission::DatabasesBackups)?;
    }
    let one = One { environment_id: &i.environment_id, server_id: &server.id, name: name.as_deref(), data: i.copy_data };
    Ok(copies::service(&call.app, &s, one, by(&me)).await?)
}

/* To another server */

#[derive(FromRow)]
struct Domain {
    id: String,
    hostname: String,
    generated: bool,
    tunnel_id: Option<String>,
    cloudflare_zone_id: Option<String>,
}

pub async fn move_to(call: &Call) -> Done {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct More {
        force: bool,
    }
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let mut s = service(call, &me).await?;
    let wanted = call.text(1)?;
    let more: More = call.arg::<Option<More>>(2)?.unwrap_or_default();
    if s.parent_service_id.is_some() {
        return Err(told("Preview deployments follow their parent service."));
    }
    if s.server_id == wanted {
        return Err(told("The service already runs on that server."));
    }
    if uses_outside(&s.runtime, s.database()) {
        return Err(told("This service keeps its data or network names in volumes and networks of its server. It stays on that server."));
    }
    let target = for_deploys(&call.app, Some(&wanted), &me.org.id).await?.map_err(told)?;
    limits::require_servers(&call.app, &me.org.id, std::slice::from_ref(&target.id)).await?;
    let source: Option<String> = sqlx::query_scalar("select name from server where id = $1").bind(&s.server_id).fetch_optional(call.db()).await?;
    let cfg = s.database().clone();
    if s.is_database() && !more.force {
        let more = if cfg["replica"]["enabled"] == true || cfg["pooler"]["public"].is_object() {
            " Its read replicas copy it again, and the public access of its pooler and replicas is turned off until you set it again."
        } else {
            ""
        };
        return Err(told(format!(
            "Moving a database starts it empty on {}. Its data stays in a volume on {}. Back it up and restore it after the move.{more}",
            target.name,
            source.as_deref().unwrap_or("the old server")
        )));
    }
    let busy: bool = sqlx::query_scalar("select exists (select 1 from deployment where service_id = $1 and status in ('queued', 'building', 'deploying'))")
        .bind(&s.id)
        .fetch_one(call.db())
        .await?;
    if busy {
        return Err(told("Wait for the running deployment to finish first."));
    }
    // What runs on the old server goes first: the same queue as the deployment that follows.
    queue_removal(&call.app, &teardown::moved(&s)).await?;
    // Its site goes now. The old server may be gone for good, so nobody waits for it.
    let (app, id, old) = (call.app.clone(), s.id.clone(), s.server_id.clone());
    tokio::spawn(async move { proxy::remove_service(&app, &id, &[old]).await });
    let old_server = std::mem::replace(&mut s.server_id, target.id.clone());
    // The new server cannot be one of the others too, or the one that only builds.
    let distribution = s.distribution.clone().filter(Value::is_object).map(|mut d| {
        if d["buildServerId"] == *target.id {
            d["buildServerId"] = Value::Null;
        }
        let extra: Vec<Value> = d["extraServerIds"].as_array().into_iter().flatten().filter(|x| **x != *target.id).cloned().collect();
        d["extraServerIds"] = json!(extra);
        d
    });
    sqlx::query("update service set server_id = $2, status = 'deploying', up_during_deploy = false, distribution = $3 where id = $1")
        .bind(&s.id)
        .bind(&target.id)
        .bind(distribution)
        .execute(call.db())
        .await?;
    if cfg["pooler"].is_object() || cfg["replica"].is_object() {
        let from = Service { server_id: old_server.clone(), ..s.clone() };
        move_addons(call, &me, &from, &target.id).await?;
    }
    move_names(call, &s, &target.id).await?;
    let new = New { user_id: Some(me.user.id.clone()), ..New::default() };
    let deployment = deploys::queue(&call.app, &s.id, "redeploy", new).await?;
    let has_data = !s.is_database() && s.r#type == "app" && s.runtime["volumes"].as_array().is_none_or(Vec::is_empty);
    let data = if has_data { "" } else { ". Data volumes stay on the old server" };
    let message = format!("Moved {} from {} to {}{data}", s.name, source.as_deref().unwrap_or("another server"), target.name);
    call.log_on(&me, &s, "service.moved", message).await;
    Ok(json!({ "deploymentId": deployment }))
}

/// A database starts empty on its new server: its replicas copy it again, those of the old server move with it,
/// and the public side of all of them is off until someone sets it again.
async fn move_addons(call: &Call, me: &Member, s: &Service, target: &str) -> Result<()> {
    let cfg = s.database();
    let before = addons::instances(s);
    let mut left = Leftovers::default();
    for r in &before {
        left.note(format!("Read replica {} of {}", r.id, s.name), addons::remove_replica(&call.app, s, r).await);
    }
    for public in [&cfg["pooler"]["public"], &cfg["replica"]["public"]] {
        if let Some(name) = public["domain"].as_str().filter(|n| !n.is_empty()) {
            left.note(format!("DNS record of {name}"), remove_database_records(&call.app, name, &me.org.id).await);
            let servers: std::collections::BTreeSet<&str> = before.iter().map(|r| r.server_id.as_str()).chain([s.server_id.as_str()]).collect();
            for server in servers {
                left.note(format!("Certificate for {name}"), crate::domains::certificates::retire_for(&call.app, name, server, &me.org.id).await.map_err(Into::into));
            }
        }
        if let Some(tunnel) = public["tunnelId"].as_str().filter(|t| !t.is_empty()) {
            left.note("Cloudflare Tunnel routes", tunnels::sync_routes(&call.app, tunnel).await);
        }
    }
    left.record(call.db(), Entry { user_id: Some(&me.user.id), project_id: Some(&s.project_id), ..Entry::default() }).await;
    let mut next = cfg.clone();
    if next["pooler"].is_object() {
        next["pooler"]["public"] = Value::Null;
    }
    if next["replica"].is_object() {
        // One on a server that the new one shares no private network with could not reach it.
        let members = mesh::Mesh::load(call.db()).await?;
        let on = |r: &addons::Instance| if r.server_id == s.server_id { target.to_owned() } else { r.server_id.clone() };
        let stay: Vec<Value> = before
            .iter()
            .map(|r| (r.id.clone(), on(r)))
            .filter(|(_, server)| members.connected(target, server))
            .map(|(id, server)| json!({ "id": id, "serverId": server }))
            .collect();
        next["replica"]["enabled"] = json!(!stay.is_empty());
        next["replica"]["instances"] = json!(stay);
        next["replica"]["public"] = Value::Null;
    }
    sqlx::query("update service set database = $2 where id = $1").bind(&s.id).bind(next).execute(call.db()).await?;
    Ok(())
}

/// Automatic names have the server's address in them, and tunnels end on a server: both follow the service.
async fn move_names(call: &Call, s: &Service, target: &str) -> Result<()> {
    let all: Vec<Domain> = sqlx::query_as("select id, hostname, generated, tunnel_id, cloudflare_zone_id from domain where service_id = $1 order by created_at")
        .bind(&s.id)
        .fetch_all(call.db())
        .await?;
    for d in all.iter().filter(|d| d.generated) {
        if let Some((name, https)) = domains::automatic(&call.app, &s.slug, target).await?.filter(|(n, _)| *n != d.hostname) {
            sqlx::query("update domain set hostname = $2, https = $3, force_https = $3 where id = $1 and not exists (select 1 from domain where hostname = $2)")
                .bind(&d.id)
                .bind(name)
                .bind(https)
                .execute(call.db())
                .await?;
        }
    }
    let shared: Option<String> =
        sqlx::query_scalar("update cloudflare_tunnel set server_id = $2 where service_id = $1 returning id").bind(&s.id).bind(target).fetch_optional(call.db()).await?;
    if let Some(id) = &shared {
        let (app, id) = (call.app.clone(), id.clone());
        tokio::spawn(async move {
            if let Ok(Some(t)) = Tunnel::find(&app, &id).await {
                let _ = tunnels::connect_all(&app, &t).await;
            }
        });
    }
    let mut touched = std::collections::BTreeSet::new();
    for d in all.iter().filter(|d| d.tunnel_id.is_some() && d.tunnel_id != shared) {
        let Some(old) = Tunnel::find(&call.app, d.tunnel_id.as_deref().unwrap_or_default()).await? else { continue };
        touched.insert(old.id.clone());
        let next: Option<String> = sqlx::query_scalar("select id from cloudflare_tunnel where server_id = $1 and cloudflare_account_id = $2 and service_id is null")
            .bind(target)
            .bind(&old.cloudflare_account_id)
            .fetch_optional(call.db())
            .await?;
        let next = match next {
            Some(id) => Tunnel::find(&call.app, &id).await?,
            None => None,
        };
        if let (Some(t), Some(zone)) = (&next, &d.cloudflare_zone_id) {
            let pointed = async {
                let client = Client::of_account(&call.app, &t.cloudflare_account_id).await?;
                let Some(zone) = client.zone(zone).await? else { return Ok(()) };
                client.point_at_tunnel(&zone, &d.hostname, &t.cf_tunnel_id, MARK).await.map(drop)
            };
            if let Err(e) = pointed.await {
                tracing::warn!("The DNS record of {}: {e:#}", d.hostname);
            }
            touched.insert(t.id.clone());
        }
        let next = next.filter(|_| d.cloudflare_zone_id.is_some()).map(|t| t.id);
        sqlx::query("update domain set tunnel_id = $2 where id = $1").bind(&d.id).bind(next).execute(call.db()).await?;
    }
    for id in touched {
        let _ = tunnels::sync_routes(&call.app, &id).await;
    }
    // Names that want a tunnel take one of the new server.
    let _ = tunnels::reattach_on(&call.app, target, None).await;
    Ok(())
}

/* Updates */

/// Makes a database's container again with its settings of now.
pub async fn apply_database(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let s = service(call, &me).await?;
    if !s.is_database() {
        return Err(told("Not a database."));
    }
    if let Some(port) = s.database()["publicPort"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0)
        && ports::held(&call.app, &s.server_id, (&s.id, ports::Holder::Database)).await?.contains(&port)
    {
        return Err(told("Another database (or a pooler or replica) on this server already uses that public port."));
    }
    let id = deploys::queue(&call.app, &s.id, "redeploy", New { user_id: Some(me.user.id.clone()), ..New::default() }).await?;
    Ok(json!({ "id": id }))
}

pub async fn check_images(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    updates::check(&call.app, &service(call, &me).await?.id).await?;
    Ok(Value::Null)
}

/// Deploys again with every image pulled. Small versions that the last check found go into the stack's file
/// first, with the same rights as an edit of it.
pub async fn update_images(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let s = service(call, &me).await?;
    if s.status == "idle" {
        return Err(told("Deploy the service first."));
    }
    let content = s.compose.as_ref().filter(|c| s.r#type == "compose" && c["mode"] != "git").and_then(|c| c["content"].as_str());
    if let Some(before) = content {
        let found = s.image_check.as_ref().and_then(|c| c["images"].as_array()).into_iter().flatten();
        let after = found.fold(before.to_owned(), |text, i| match (i["ref"].as_str().and_then(|r| r.rsplit_once(':')), i["smallUpdate"].as_str().filter(|t| !t.is_empty())) {
            (Some((name, tag)), Some(next)) => images::replace(&text, &format!("{name}:{tag}"), &format!("{name}:{next}")),
            _ => text,
        });
        if after != before {
            super::settings::update(&call.with(vec![json!(s.id), json!({ "compose": { "content": after } })])).await?;
        }
    }
    let new = New { user_id: Some(me.user.id.clone()), pull_images: true, commit_message: Some("Image update".into()), ..New::default() };
    Ok(json!({ "deploymentId": deploys::queue(&call.app, &s.id, "redeploy", new).await? }))
}

pub async fn scan_images(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let s = service(call, &me).await?;
    if s.status != "running" {
        return Err(told("Start the service first: the scan looks at the images it runs."));
    }
    if scan::queue(&call.app, &s.id).await? { Ok(Value::Null) } else { Err(told("Image scans are off on this server. An admin of the server can turn them on.")) }
}

/// Every service of a tag that the member reaches.
pub async fn deploy_tag(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let id = call.text(0)?;
    let known: bool = sqlx::query_scalar("select exists (select 1 from tag where id = $1 and organization_id = $2)").bind(&id).bind(&me.org.id).fetch_one(call.db()).await?;
    if !known {
        return Err(told("Tag not found."));
    }
    Ok(deployments::deploy_tag(&call.app, &id, "redeploy", Some(&me)).await?)
}
