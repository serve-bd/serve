//! The data of one database service copied into another: for copied environments, and for previews of pull requests.

use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use super::{branches, commands::Creds, container, file_copy};
use crate::{
    App, Shared,
    actions::services::random_password,
    backups::{
        Journal,
        database::{Database, Options, Touched, extension},
        pipe::Input,
    },
    common::{
        activity::{self, Entry},
        ids::new_id,
    },
    dashboard::Service,
    databases::engines::{engine, sh},
    deploy::{
        Cancel,
        queue::{self as deploys, New},
    },
    docker,
    services::{self, teardown},
};

async fn load(app: &App, id: &str) -> anyhow::Result<Service> {
    Service::load(&app.db, id).await?.context("The service was deleted.")
}

/// Deploys a database unless it runs, and waits until it answers.
async fn ensure_running(app: &Shared, cancel: &Cancel, s: &Service, user_id: Option<&str>) -> anyhow::Result<()> {
    if s.status != "running" {
        let id = deploys::queue(app, &s.id, "create", New { user_id: user_id.map(str::to_owned), ..New::default() }).await?;
        let started = std::time::Instant::now();
        loop {
            let row: Option<(String, Option<String>)> = sqlx::query_as("select status, error from deployment where id = $1").bind(&id).fetch_optional(&app.db).await?;
            let (status, error) = row.with_context(|| format!("The deployment of {} was removed.", s.name))?;
            match status.as_str() {
                "success" => break,
                "failed" | "cancelled" | "superseded" => {
                    let why = error.map_or_else(|| ".".into(), |e| format!(": {}", e.chars().take(300).collect::<String>()));
                    bail!("{} did not start{why}", s.name);
                }
                _ if started.elapsed() > Duration::from_secs(15 * 60) => bail!("{} did not start within 15 minutes.", s.name),
                _ => cancel.sleep(Duration::from_secs(2)).await?,
            }
        }
    }
    healthy(app, cancel, s).await
}

/// Waits until a database that was started answers.
pub(super) async fn healthy(app: &Shared, cancel: &Cancel, s: &Service) -> anyhow::Result<()> {
    let m = app.machine(&s.server_id).await?;
    for _ in 0..60 {
        let state = docker::found(m.docker.inspect_container(&s.slug, None).await)?.and_then(|i| i.state).unwrap_or_default();
        let health = state.health.and_then(|h| h.status).map(|h| h.to_string()).unwrap_or_default();
        if state.restarting == Some(true) {
            bail!("{} does not start.", s.name);
        }
        if state.running == Some(true) && matches!(health.as_str(), "" | "none" | "healthy") {
            return Ok(());
        }
        cancel.sleep(Duration::from_secs(2)).await?;
    }
    bail!("{} is not healthy.", s.name)
}

/// The client that runs clean-up SQL on a copy. None: the engine has none.
pub fn cleaner(c: &Creds) -> Option<String> {
    let (password, database) = (sh(&c.password), sh(&c.database));
    match c.engine.as_str() {
        "postgres" => Some(format!("PGPASSWORD={password} psql -X -v ON_ERROR_STOP=1 -q -U {} -d {}", sh(&c.username), sh(&super::commands::pg_name(&c.database)))),
        cli @ ("mysql" | "mariadb") => Some(format!("MYSQL_PWD={password} {cli} -uroot {database}")),
        "clickhouse" => Some(c.restore()),
        _ => None,
    }
}

/// Copies one database into another of the same engine, which was made for it, then runs the clean-up SQL there.
/// By its files when that works, otherwise by a dump.
pub async fn copy(app: &Shared, cancel: &Cancel, from: &str, to: &str, user_id: Option<&str>, clean: Option<&str>) -> anyhow::Result<()> {
    let (from, mut to) = (load(app, from).await?, load(app, to).await?);
    if from.database.is_none() || to.database.is_none() {
        bail!("Both services must be databases.");
    }
    if from.database()["engine"] != to.database()["engine"] {
        bail!("{} and {} use different engines.", from.name, to.name);
    }
    if from.status != "running" {
        bail!("{} is not running, so there is nothing to copy.", from.name);
    }
    ensure_running(app, cancel, &to, user_id).await?;
    to = load(app, &to.id).await?;
    let mut copied = false;
    if file_copy::can(&from) {
        match file_copy::copy(app, cancel, &from, &to).await {
            Ok(()) => copied = true,
            Err(e) => {
                cancel.check()?;
                tracing::info!("{} is copied with a dump, not by its files: {e:#}", from.name);
            }
        }
    }
    let source = Database::of_service(app, &from, None, false).await?;
    // Beside the backups: a system's folder for passing files is often in memory.
    let dir = crate::backups::folder().join(".copies");
    tokio::fs::create_dir_all(&dir).await?;
    let file = dir.join(format!("{}.{}", new_id(), extension(&source.creds.engine)));
    let work = async {
        let target = Database::of_service(app, &to, None, false).await?;
        if !copied {
            source.save(cancel, &file, None, false).await?;
            target.restore(cancel, &file, &Journal::nowhere(app), &Options::default(), &Touched::new()).await?;
        }
        if let Some(sql) = clean.filter(|c| !c.trim().is_empty()) {
            let c = container::creds(app, &to);
            let command = cleaner(&c).with_context(|| format!("Clean-up SQL is not supported for {}.", engine(&c.engine).map_or(c.engine.as_str(), |e| &e.label)))?;
            target.inside.feed(cancel, &command, Input::Text(sql), None).await?;
        }
        anyhow::Ok(())
    };
    let done = work.await;
    let _ = tokio::fs::remove_file(&file).await;
    done
}

/// Fills the databases of a copied environment, one after the other: the job "environment.copy-data".
pub async fn environment(app: &Shared, cancel: &Cancel, payload: &Value) -> anyhow::Result<()> {
    let Some((project, name)) = place(app, payload).await? else { return Ok(()) };
    let mut failed = Vec::new();
    for (from, to) in pairs(payload) {
        let Some(target) = Service::load(&app.db, &to).await? else { continue };
        let done = copy(app, cancel, &from, &to, payload["userId"].as_str(), None).await;
        cancel.check()?;
        let (action, message) = match done {
            Ok(()) => ("environment.data-copied", format!("Copied the data of {} into {name}", target.name)),
            Err(e) => {
                failed.push(target.name.clone());
                let why: String = format!("{e:#}").chars().take(300).collect();
                ("environment.data-copy-failed", format!("Could not copy the data of {} into {name}: {why}", target.name))
            }
        };
        activity::log(&app.db, Entry { project_id: Some(&project), action, target: Some(("service", &to)), message, ..Entry::default() }).await;
    }
    if failed.is_empty() { Ok(()) } else { bail!("Data copy failed for {}", failed.join(", ")) }
}

fn pairs(payload: &Value) -> Vec<(String, String)> {
    let of = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    payload["pairs"].as_array().into_iter().flatten().map(|p| (of(&p["from"]), of(&p["to"]))).collect()
}

/// The project and name of the environment.
async fn place(app: &App, payload: &Value) -> sqlx::Result<Option<(String, String)>> {
    sqlx::query_as("select project_id, name from environment where id = $1").bind(payload["environmentId"].as_str()).fetch_optional(&app.db).await
}

/// A copy that stopped part way: each database it had not finished says so where the person looks. It may hold
/// only a part, and nothing else would tell.
pub async fn interrupted(app: &App, payload: &Value, why: &str) -> anyhow::Result<()> {
    let Some((project, name)) = place(app, payload).await? else { return Ok(()) };
    let done: Vec<String> =
        sqlx::query_scalar("select target_id from activity where action in ('environment.data-copied', 'environment.data-copy-failed') and target_id is not null")
            .fetch_all(&app.db)
            .await?;
    for (_, to) in pairs(payload).into_iter().filter(|(_, to)| !done.contains(to)) {
        let Some(target) = Service::load(&app.db, &to).await? else { continue };
        file_copy::tidy_up(app, &target).await;
        let message = format!("The data copy of {} into {name} stopped: {why} It may hold only part of the data.", target.name);
        activity::log(&app.db, Entry { project_id: Some(&project), action: "environment.data-copy-failed", target: Some(("service", &to)), message, ..Entry::default() }).await;
    }
    Ok(())
}

/* Previews */

/// What a copy of a database starts with: a password of its own, and nothing that would clash with the original.
pub fn settings_of_copy(app: &App, cfg: &Value) -> Value {
    let mut out = cfg.clone();
    out["password"] = json!(app.cipher.encrypt(&random_password(28)));
    if cfg["token"].as_str().is_some_and(|t| !t.is_empty()) {
        out["token"] = json!(app.cipher.encrypt(&random_password(48)));
    }
    for key in ["publicPort", "backupSchedule", "domain", "domainTunnelId", "domainOpened", "dataVolume", "replica"] {
        out[key] = Value::Null;
    }
    out
}

/// A database of its own for a pull request's preview, of the source's engine and version, with its address in the
/// preview's variable. None: the source is gone.
pub async fn for_preview(app: &App, preview_id: &str, parent: &Service, pr: i32) -> anyhow::Result<Option<String>> {
    let Some(cfg) = parent.preview_database.as_ref().filter(|c| c.is_object()) else { return Ok(None) };
    let from = Service::load(&app.db, cfg["sourceServiceId"].as_str().unwrap_or_default()).await?;
    let Some(from) = from.filter(|s| s.environment_id == parent.environment_id && s.r#type == "database" && s.database.is_some()) else { return Ok(None) };
    let mut slug: String = format!("{}-pr{pr}", from.slug).chars().take(60).collect();
    if services::is_slug_taken(&app.db, &slug).await? {
        slug = services::free_slug(&app.db, &format!("{}-pr{pr}", from.name)).await?;
    }
    let mut database = settings_of_copy(app, from.database());
    database["s3DestinationId"] = Value::Null;
    database["pooler"] = Value::Null;
    let mut runtime = services::without_outside(&from.runtime);
    runtime["ports"] = json!([]);
    let id = new_id();
    sqlx::query(
        "insert into service (id, project_id, environment_id, server_id, name, slug, type, icon, runtime, database, auto_deploy, webhook_secret, parent_service_id, preview_pr)
         select $1, $2, $3, server_id, $4, $5, 'database', $6, $7, $8, false, $9, id, $10 from service where id = $11",
    )
    .bind(&id)
    .bind(&from.project_id)
    .bind(&from.environment_id)
    .bind(format!("{} · PR #{pr}", from.name))
    .bind(&slug)
    .bind(&from.icon)
    .bind(runtime)
    .bind(database)
    .bind(crate::actions::services::random_secret(24))
    .bind(pr)
    .bind(preview_id)
    .execute(&app.db)
    .await?;
    branches::set_reference(app, preview_id, cfg["variable"].as_str().unwrap_or("DATABASE_URL"), &format!("${{{{{slug}.DATABASE_URL}}}}")).await?;
    Ok(Some(id))
}

/// Fills a preview's database, then deploys the preview: the job "preview.database". With clean-up SQL a copy that
/// failed is removed and nothing is deployed: it could hold the personal data the SQL takes out. `cut_off`: Serve
/// stopped in the middle.
pub async fn prepare_preview(app: &Shared, cancel: &Cancel, payload: &Value, cut_off: bool) -> anyhow::Result<()> {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let id = |key: &str| payload[key].as_str().unwrap_or_default();
    let parent = Service::load(&app.db, id("parentId")).await?;
    let Some(preview) = Service::load(&app.db, id("previewId")).await? else { return Ok(()) };
    let cfg = parent.and_then(|p| p.preview_database).filter(Value::is_object);
    let clean = cfg.as_ref().and_then(|c| text(&c["scrubSql"])).filter(|s| !s.trim().is_empty());
    let work = async {
        let cfg = cfg.as_ref().context("Preview databases were turned off.")?;
        if cut_off {
            bail!("The worker restarted during the copy.");
        }
        copy(app, cancel, cfg["sourceServiceId"].as_str().unwrap_or_default(), id("databaseId"), None, clean.as_deref()).await
    };
    if cut_off && let Some(copy) = Service::load(&app.db, id("databaseId")).await? {
        file_copy::tidy_up(app, &copy).await;
    }
    let log = async |action: &str, message: String| {
        activity::log(&app.db, Entry { project_id: Some(&preview.project_id), action, target: Some(("service", &preview.id)), message, ..Entry::default() }).await;
    };
    match work.await {
        Ok(()) => log("preview.database", format!("Database copy ready for {}", preview.name)).await,
        Err(e) => {
            let why: String = format!("{e:#}").chars().take(300).collect();
            if clean.is_some() {
                if let Some(copy) = Service::load(&app.db, id("databaseId")).await? {
                    teardown::teardown(app, &[copy], teardown::How { volumes: true, ..teardown::How::default() }).await?;
                }
                let message = format!("{} was not deployed: preparing its database copy failed ({why}). The copy was removed so no unmasked data stays behind.", preview.name);
                log("preview.database-failed", message).await;
                return Ok(());
            }
            log("preview.database-failed", format!("The database copy for {} failed: {why}", preview.name)).await;
        }
    }
    let d = &payload["deployment"];
    let new = New { commit_sha: text(&d["commitSha"]), commit_message: text(&d["commitMessage"]), branch: text(&d["branch"]), ..New::default() };
    deploys::queue(app, &preview.id, "webhook", new).await?;
    Ok(())
}
