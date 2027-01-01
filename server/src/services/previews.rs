//! Previews of pull requests: a service of its own for each, with the variables of its app, an address, and a
//! database when the app asks for one.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::FromRow;

use super::{teardown, turn, without_host_access};
use crate::{
    App, Shared,
    access::limits,
    actions::services::random_secret,
    cloudflare::tunnels::{self, Tunnel},
    common::{
        activity::{self, Entry},
        ids::new_id,
    },
    dashboard::Service,
    databases::{branches, copy},
    deploy::queue::{self as deploys, New},
    domains,
    domains::{
        certificates,
        dns::{Client, MARK},
    },
    git::{self, pulls::Pull},
};

/// An image with another tag or digest. None: that is neither.
pub fn image_with(image: &str, tag: &str) -> Option<String> {
    let reference = image.trim().split('@').next().unwrap_or_default();
    let repo = match reference.rfind(':') {
        Some(colon) if reference.rfind('/').is_none_or(|slash| colon > slash) => &reference[..colon],
        _ => reference,
    };
    let tag = tag.trim();
    if tag.strip_prefix("sha256:").is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))) {
        return Some(format!("{repo}@{tag}"));
    }
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let is_tag = tag.len() <= 128 && tag.bytes().next().is_some_and(word) && tag.bytes().all(|b| word(b) || b == b'.' || b == b'-');
    is_tag.then(|| format!("{repo}:{tag}"))
}

#[derive(FromRow)]
struct Domain {
    port: Option<i32>,
    path_prefix: Option<String>,
    https: bool,
    force_https: bool,
    generated: bool,
    redirect_to: Option<String>,
    tunnel_id: Option<String>,
    cloudflare_account_id: Option<String>,
    cloudflare_record_id: Option<String>,
}

impl Domain {
    fn redirects(&self) -> bool {
        self.redirect_to.as_deref().is_some_and(|r| !r.is_empty())
    }
}

async fn domains_of(app: &App, service_id: &str) -> sqlx::Result<Vec<Domain>> {
    sqlx::query_as(
        "select port, path_prefix, https, force_https, generated, redirect_to, tunnel_id, cloudflare_account_id, cloudflare_record_id from domain where service_id = $1 order by created_at",
    )
    .bind(service_id)
    .fetch_all(&app.db)
    .await
}

/// The DNS record of a preview's name: the account, zone, record and tunnel.
type Route = (String, String, String, Option<String>);

/// Leads a preview's name the way its app's own domain is reached. None: a record someone made leads there.
async fn route(app: &App, parent: &Service, like: &Domain, name: &str) -> anyhow::Result<Option<Route>> {
    if let Some(id) = &like.tunnel_id {
        // An app's shared tunnel goes to all its servers; a preview runs on one. It takes that server's own.
        let mut tunnel = Tunnel::find(app, id).await?;
        if let Some(t) = tunnel.as_ref().filter(|t| t.service_id.is_some() && t.server_id == parent.server_id) {
            let own: Option<String> = sqlx::query_scalar("select id from cloudflare_tunnel where server_id = $1 and cloudflare_account_id = $2 and service_id is null")
                .bind(&parent.server_id)
                .bind(&t.cloudflare_account_id)
                .fetch_optional(&app.db)
                .await?;
            tunnel = match own {
                Some(id) => Tunnel::find(app, &id).await?,
                None => None,
            };
        }
        let Some(t) = tunnel.filter(|t| t.server_id == parent.server_id) else { return Ok(None) };
        let client = Client::of_account(app, &t.cloudflare_account_id).await?;
        let Some(zone) = client.zone_of(name).await? else { return Ok(None) };
        let record = client.point_at_tunnel(&zone, name, &t.cf_tunnel_id, MARK).await?;
        return Ok(Some((t.cloudflare_account_id, zone.id, record.id, Some(t.id))));
    }
    let (Some(account), Some(_)) = (&like.cloudflare_account_id, &like.cloudflare_record_id) else { return Ok(None) };
    let ip: Option<Option<String>> = sqlx::query_scalar("select public_ip from server where id = $1").bind(&parent.server_id).fetch_optional(&app.db).await?;
    let Some(ip) = ip.flatten().filter(|ip| !ip.is_empty()) else { return Ok(None) };
    let client = Client::of_account(app, account).await?;
    let Some(zone) = client.zone_of(name).await? else { return Ok(None) };
    let record = client.point(&zone, name, &ip, false, MARK).await?;
    Ok(record.map(|r| (account.clone(), zone.id.clone(), r.id, None)))
}

/// Gives a preview the address its app's template says. False: it has none, or another service has it. Err: its
/// DNS record could not be made; the preview keeps its automatic address, and the next push tries again.
async fn add_name(app: &App, parent: &Service, preview_id: &str, pr: i32) -> anyhow::Result<Result<bool, String>> {
    let Some(template) = parent.preview_domain.as_deref().filter(|t| !t.is_empty() && t.matches("{pr}").count() == 1) else { return Ok(Ok(false)) };
    let name = template.replacen("{pr}", &pr.to_string(), 1);
    let taken: bool = sqlx::query_scalar("select exists (select 1 from domain where hostname = $1)").bind(&name).fetch_one(&app.db).await?;
    if taken {
        return Ok(Ok(false));
    }
    let own = domains_of(app, &parent.id).await?;
    let like = own.iter().find(|d| d.tunnel_id.is_some()).or_else(|| own.iter().find(|d| !d.generated && !d.redirects()));
    let route = match like {
        Some(d) => match route(app, parent, d, &name).await {
            Ok(route) => route,
            Err(e) => {
                let why: String = format!("{e:#}").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect();
                return Ok(Err(format!("The DNS record for {name} could not be created in Cloudflare: {why}")));
            }
        },
        None => None,
    };
    let (account, zone, record, tunnel) = route.map_or((None, None, None, None), |(a, z, r, t)| (Some(a), Some(z), Some(r), t));
    // Cloudflare has the certificate of a name behind a tunnel.
    let https = tunnel.is_none() && like.is_none_or(|d| d.https);
    let id = new_id();
    let added = sqlx::query(
        "insert into domain (id, service_id, hostname, port, path_prefix, https, force_https, cloudflare_account_id, cloudflare_zone_id, cloudflare_record_id, tunnel_id, wants_tunnel)
         values ($1, $2, $3, $4, coalesce($5, '/'), $6, $7, $8, $9, $10, $11, $11 is not null) on conflict do nothing",
    )
    .bind(&id)
    .bind(preview_id)
    .bind(&name)
    .bind(like.and_then(|d| d.port))
    .bind(like.and_then(|d| d.path_prefix.clone()))
    .bind(https)
    .bind(https && like.is_none_or(|d| d.force_https))
    .bind(account)
    .bind(zone)
    .bind(record)
    .bind(&tunnel)
    .execute(&app.db)
    .await?
    .rows_affected();
    if added == 0 {
        return Ok(Ok(false));
    }
    if let Some(tunnel) = tunnel {
        let _ = tunnels::sync_routes(app, &tunnel).await;
    } else if https {
        certificates::ensure_for(app, &id, &parent.organization_id, false).await?;
    }
    Ok(Ok(true))
}

async fn find(app: &App, parent_id: &str, pr: i32) -> sqlx::Result<Option<Service>> {
    let id: Option<String> =
        sqlx::query_scalar("select id from service where parent_service_id = $1 and preview_pr = $2 and type = 'app'").bind(parent_id).bind(pr).fetch_optional(&app.db).await?;
    match id {
        Some(id) => Service::load(&app.db, &id).await,
        None => Ok(None),
    }
}

/// What came of a preview that was asked for.
pub struct Made {
    pub id: String,
    /// None: its database is filled first, and deploys it after.
    pub deployment_id: Option<String>,
    pub dns_problem: Option<String>,
}

/// Makes or updates the preview of a pull request and deploys it. None: the service has no previews.
pub async fn deploy(app: &Shared, parent: &Service, pr: &Pull) -> anyhow::Result<Option<Made>> {
    let _turn = turn(&format!("preview:{}:{}", parent.id, pr.number)).await;
    let mut source = parent.source().clone();
    match source["type"].as_str() {
        Some("git") if parent.r#type == "app" => {
            source["branch"] = json!(pr.branch);
            if !pr.repository.is_empty() {
                source["repository"] = json!(pr.repository);
            }
            // The hook of the repository is the app's.
            source["webhook"] = Value::Null;
        }
        Some("image") if parent.r#type == "app" && pr.image.is_some() => source["image"] = json!(pr.image),
        _ => return Ok(None),
    }
    let log = async |action: &str, target: Option<&str>, message: String| {
        activity::log(&app.db, Entry { project_id: Some(&parent.project_id), action, target: target.map(|t| ("service", t)), message, ..Entry::default() }).await;
    };
    let (mut dns_problem, mut database, mut branch) = (None, None, None);
    let (id, name) = match find(app, &parent.id, pr.number).await? {
        Some(p) => {
            sqlx::query("update service set source = $2 where id = $1").bind(&p.id).bind(&source).execute(&app.db).await?;
            if parent.preview_domain.is_some() && domains_of(app, &p.id).await?.iter().all(|d| d.generated) {
                dns_problem = add_name(app, parent, &p.id, pr.number).await?.err();
            }
            (p.id, p.name)
        }
        None => {
            limits::require_copies(app, &parent.organization_id, &[("app".into(), parent.runtime.clone(), None)]).await?;
            let (id, name) = create(app, parent, pr, &source).await?;
            let cfg = parent.preview_database.as_ref().filter(|c| c.is_object());
            if let Some(cfg) = cfg {
                if cfg["mode"] == "branch" {
                    let from = Service::load(&app.db, cfg["sourceServiceId"].as_str().unwrap_or_default()).await?;
                    if let Some(from) = from.filter(|s| s.environment_id == parent.environment_id && branches::are_possible(s)) {
                        let (b, was_there) = branches::for_preview(app, &id, &from, pr.number, cfg["variable"].as_str().unwrap_or("DATABASE_URL")).await?;
                        branch = Some((b.id, from.id, was_there));
                    }
                } else {
                    database = copy::for_preview(app, &id, parent, pr.number).await?;
                }
            }
            match add_name(app, parent, &id, pr.number).await? {
                Ok(true) => {}
                other => {
                    dns_problem = other.err();
                    add_automatic(app, parent, &id, pr.number).await?;
                }
            }
            let title = pr.title.as_deref().filter(|t| !t.is_empty()).map(|t| format!(" ({t})")).unwrap_or_default();
            log("preview.created", Some(&id), format!("Preview created for PR #{}{title}", pr.number)).await;
            (id, name)
        }
    };
    if let Some(problem) = &dns_problem {
        log("preview.dns-failed", Some(&id), format!("{name}: {problem}")).await;
    }
    let branch_name = (source["type"] == "git").then(|| pr.branch.clone());
    let deployment = json!({ "commitSha": pr.sha, "commitMessage": pr.title, "branch": branch_name });
    let mut deployment_id = None;
    if let Some((branch, service, was_there)) = branch {
        let preview = json!({ "previewId": id, "deployment": deployment });
        branches::queue(app, &branch, if was_there { "reset" } else { "create" }, &service, Some(preview)).await?;
    } else if let Some(database) = database {
        let payload = json!({ "previewId": id, "databaseId": database, "parentId": parent.id, "deployment": deployment });
        crate::worker::queue::enqueue(
            &app.db,
            crate::worker::queue::Job { kind: "preview.database", payload, key: Some(&format!("service:{database}:copy")), ..Default::default() },
        )
        .await?;
    } else {
        let new = New { commit_sha: pr.sha.clone(), commit_message: pr.title.clone(), branch: branch_name, ..New::default() };
        let made = deploys::queue(app, &id, "webhook", new).await?;
        if let Some(problem) = &dns_problem {
            sqlx::query("update deployment set logs = logs || $2 where id = $1").bind(&made).bind(format!("{problem}. The next push tries again.\n")).execute(&app.db).await?;
        }
        deployment_id = Some(made);
    }
    Ok(Some(Made { id, deployment_id, dns_problem }))
}

/// The row of a new preview, with its app's variables.
async fn create(app: &App, parent: &Service, pr: &Pull, source: &Value) -> anyhow::Result<(String, String)> {
    let id = new_id();
    let name = format!("{} · PR #{}", parent.name, pr.number);
    let slug: String = format!("{}-pr{}", parent.slug, pr.number).chars().take(60).collect();
    let mut runtime = without_host_access(&parent.runtime);
    runtime["replicas"] = json!(1);
    if let Some(volumes) = runtime["volumes"].as_array_mut() {
        // Empty volumes of its own; files hold settings of the live app.
        volumes.retain(|v| v["kind"] == "volume");
    }
    let mut tx = app.db.begin().await?;
    sqlx::query(
        "insert into service (id, project_id, environment_id, server_id, name, slug, type, icon, source, build, runtime, auto_deploy, webhook_secret, parent_service_id, preview_pr)
         values ($1, $2, $3, $4, $5, $6, 'app', $7, $8, $9, $10, true, $11, $12, $13)",
    )
    .bind(&id)
    .bind(&parent.project_id)
    .bind(&parent.environment_id)
    .bind(&parent.server_id)
    .bind(&name)
    .bind(slug)
    .bind(&parent.icon)
    .bind(source)
    .bind(&parent.build)
    .bind(runtime)
    .bind(random_secret(24))
    .bind(&parent.id)
    .bind(pr.number)
    .execute(&mut *tx)
    .await?;
    let vars: Vec<(String, String, bool, bool, bool, bool)> =
        sqlx::query_as("select key, value, build_time, runtime, literal, multiline from env_var where service_id = $1").bind(&parent.id).fetch_all(&mut *tx).await?;
    // Values of the previews' own go over the app's; the two that Serve sets give way to both.
    let mut rows: Vec<(String, String, bool, bool, bool, bool)> = vars;
    for (key, value) in [("SERVE_PREVIEW", "true".to_owned()), ("SERVE_PR_NUMBER", pr.number.to_string())] {
        if !rows.iter().any(|r| r.0 == key) {
            rows.push((key.into(), app.cipher.encrypt(&value), true, true, false, false));
        }
    }
    for (key, value) in parent.preview_vars.iter().filter_map(Value::as_object).flatten() {
        let value = value.as_str().unwrap_or_default().to_owned();
        match rows.iter_mut().find(|r| r.0 == *key) {
            Some(r) => (r.1, r.4) = (value, false),
            None => rows.push((key.clone(), value, true, true, false, false)),
        }
    }
    for (key, value, build_time, runtime, literal, multiline) in rows {
        sqlx::query("insert into env_var (id, service_id, key, value, build_time, runtime, literal, multiline) values ($1, $2, $3, $4, $5, $6, $7, $8)")
            .bind(new_id())
            .bind(&id)
            .bind(key)
            .bind(value)
            .bind(build_time)
            .bind(runtime)
            .bind(literal)
            .bind(multiline)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok((id, name))
}

/// The address Serve makes, on the port of the app's own domain.
async fn add_automatic(app: &App, parent: &Service, preview_id: &str, pr: i32) -> anyhow::Result<()> {
    let slug: String = format!("{}-pr{pr}", parent.slug).chars().take(60).collect();
    let Some((name, https)) = domains::automatic(app, &slug, &parent.server_id).await? else { return Ok(()) };
    let port = domains_of(app, &parent.id).await?.into_iter().find(|d| !d.redirects() && d.port.is_some_and(|p| p != 0)).and_then(|d| d.port);
    let id = new_id();
    let added = sqlx::query("insert into domain (id, service_id, hostname, port, https, force_https, generated) values ($1, $2, $3, $4, $5, $5, true) on conflict do nothing")
        .bind(&id)
        .bind(preview_id)
        .bind(name)
        .bind(port)
        .bind(https)
        .execute(&app.db)
        .await?
        .rows_affected();
    if added > 0 && https {
        certificates::ensure_for(app, &id, &parent.organization_id, false).await?;
    }
    Ok(())
}

/// Removes the preview of a pull request with its data. False: it has none.
pub async fn remove(app: &Shared, parent: &Service, pr: i32) -> anyhow::Result<bool> {
    let Some(preview) = find(app, &parent.id, pr).await? else { return Ok(false) };
    teardown::teardown(app, &[preview], teardown::How { volumes: true, ..teardown::How::default() }).await?;
    let entry = Entry { project_id: Some(&parent.project_id), action: "preview.removed", message: format!("Preview for PR #{pr} removed"), ..Entry::default() };
    activity::log(&app.db, entry).await;
    comment_later(app, parent, pr, None, None, Say::Removed);
    Ok(true)
}

/* The comment on the pull request */

pub enum Say {
    /// Where the preview is, when it has an address, and why its DNS record could not be made.
    Ready {
        url: Option<String>,
        dns_problem: Option<String>,
    },
    Removed,
}

/// Text in a code span: nothing in it ends the span.
fn code(text: &str) -> String {
    let text: String = text.split(['`', '\r', '\n']).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    format!("`{}`", text.chars().take(400).collect::<String>())
}

fn body(service: &str, sha: Option<&str>, say: &Say) -> String {
    let head = format!("**Serve preview** for {}", code(service));
    let Say::Ready { url, dns_problem } = say else { return format!("{head}\n\nThe preview was removed.") };
    let main = match (dns_problem, url) {
        (Some(problem), url) => {
            let meanwhile = url.as_ref().map_or_else(|| "Until then the preview has no address.".into(), |u| format!("Until then the preview answers at {u}"));
            format!("⚠️ {}\n\nServe tries again on the next push. {meanwhile}", code(problem))
        }
        (None, Some(url)) => format!("🔗 {url}"),
        (None, None) => "Deploying…".into(),
    };
    let commit = sha.filter(|s| (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())).map_or("latest", |s| &s[..7]);
    format!("{head}\n\n{main}\n\nCommit {}", code(commit))
}

/// Writes a preview's state into its pull request. A failure is logged, nothing more.
pub async fn comment(app: &App, parent: &Service, pr: i32, sha: Option<&str>, repository: Option<&str>, say: Say) {
    let _turn = turn(&format!("comment:{}:{pr}", parent.id)).await;
    let source = parent.source();
    let written = async {
        let Some(id) = source["credentialId"].as_str().filter(|c| !c.is_empty() && source["type"] == "git") else { return Ok(()) };
        let Some(login) = git::Login::find(app, id).await? else { return Ok(()) };
        let repository = repository.or(source["repository"].as_str()).unwrap_or_default();
        git::pulls::comment(app, &login, repository, pr, &body(&parent.name, sha, &say), !matches!(say, Say::Removed)).await
    };
    if let Err(e) = written.await {
        tracing::error!("[previews] could not comment on pull request #{pr} for service {}: {e:#}", parent.id);
    }
}

/// The same without waiting for it.
pub fn comment_later(app: &Shared, parent: &Service, pr: i32, sha: Option<String>, repository: Option<String>, say: Say) {
    let (app, parent) = (Arc::clone(app), parent.clone());
    tokio::spawn(async move { comment(&app, &parent, pr, sha.as_deref(), repository.as_deref(), say).await });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_and_comments() {
        let digest = format!("sha256:{}", "a".repeat(64));
        assert_eq!(image_with("host:5000/a/b:1", "pr-2").as_deref(), Some("host:5000/a/b:pr-2"));
        assert_eq!(image_with("host:5000/a/b", "x").as_deref(), Some("host:5000/a/b:x"));
        assert_eq!(image_with("a@sha256:00", &digest), Some(format!("a@{digest}")));
        assert_eq!((image_with("a", "-x"), image_with("a", "sha256:zz"), image_with("a", "")), (None, None, None));
        let say = Say::Ready { url: Some("https://x".into()), dns_problem: Some("a `b`\nc".into()) };
        assert_eq!(
            body("web", Some("0123456789"), &say),
            "**Serve preview** for `web`\n\n⚠️ `a  b  c`\n\nServe tries again on the next push. Until then the preview answers at https://x\n\nCommit `0123456`"
                .replace("a  b  c", "a  b c")
        );
        assert!(body("web", None, &Say::Removed).ends_with("The preview was removed."));
    }
}
