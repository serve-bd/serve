//! Serve installs a newer version of itself.

use std::time::Duration;

use anyhow::{Context, bail};
use bollard::{
    models::{ContainerCreateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum},
    query_parameters::{CreateContainerOptionsBuilder, ListImagesOptionsBuilder},
};
use chrono::Utc;
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

use super::{backups, check_for_updates, data_dir, is_compose_install, is_newer, now_iso, update_repository, version};
use crate::{
    App,
    common::{cron, ids::new_id, settings},
    databases::engines::sh,
    docker::{self, label},
    machine::LOCAL,
    notify::{Event, To, notify},
    worker::queue::{Job, enqueue},
};

const CONTAINER: &str = "serve-updater";
const DEFAULT_IMAGE: &str = "ghcr.io/serve-bd/serve:latest";
/// How the container ends when the new version failed and the one before runs again.
const WENT_BACK: i64 = 2;
/// A new image, a backup, and room to spare.
const NEEDED: u64 = 2 << 30;
/// Characters of the log that are kept.
const LOG: usize = 20_000;

/// Whether a check found something newer than this.
pub fn is_available(check: &Value) -> bool {
    check["latest"].as_str().is_some_and(|v| is_newer(v, &version()))
}

fn is_running(run: &Value) -> bool {
    run["state"] == "backing-up" || run["state"] == "running"
}

async fn saved(app: &App) -> anyhow::Result<Value> {
    Ok(settings::get(&app.db, "updateRun").await?.unwrap_or_default())
}

/// Changes what is known of the update. It is read and written whole, so one at a time: a line of the log that comes
/// late must not bring back a state that is over.
async fn change(app: &App, f: impl FnOnce(&mut Value)) -> anyhow::Result<()> {
    static ONE: Mutex<()> = Mutex::const_new(());
    let _one = ONE.lock().await;
    let mut run = saved(app).await?;
    if run.is_object() {
        f(&mut run);
        settings::save(&app.db, "updateRun", Some(&run)).await?;
    }
    Ok(())
}

fn add_line(run: &mut Value, text: &str) {
    let all = format!("{}{text}\n", run["log"].as_str().unwrap_or_default());
    let start = all.char_indices().rev().nth(LOG - 1).map_or(0, |(i, _)| i);
    run["log"] = all[start..].into();
}

async fn line(app: &App, text: &str) {
    if let Err(e) = change(app, |run| add_line(run, text)).await {
        tracing::warn!("The log of the update: {e:#}");
    }
}

/// Notes the start of an update, which the job "instance.update" then carries out. None: one runs already.
pub async fn begin(app: &App, to: &str) -> anyhow::Result<Option<Value>> {
    if is_running(&saved(app).await?) {
        return Ok(None);
    }
    let run = json!({ "id": new_id(), "state": "backing-up", "from": version(), "to": to, "startedAt": now_iso(), "finishedAt": null, "container": null, "log": "" });
    settings::save(&app.db, "updateRun", Some(&run)).await?;
    Ok(Some(run))
}

pub async fn queue(app: &App, to: &str) -> sqlx::Result<()> {
    enqueue(&app.db, Job { kind: "instance.update", payload: json!({ "to": to }), key: Some("instance-update"), ..Job::default() }).await.map(drop)
}

/// The worker looks once a minute: for a release when that schedule fires (and once when there was no look yet), and
/// installs it when the other one does.
pub async fn tick(app: &App) -> anyhow::Result<()> {
    static LAST: Mutex<Option<chrono::DateTime<Utc>>> = Mutex::const_new(None);
    let keys = ["updateCheckEnabled", "updateCheckSchedule", "updateCheck", "autoUpdateEnabled", "autoUpdateSchedule", "autoUpdateLastDue", "timezone"];
    let s = settings::many(&app.db, &keys.map(str::to_owned)).await?;
    let text = |key: &str, default: &str| s.get(key).and_then(Value::as_str).unwrap_or(default).to_owned();
    let (now, zone) = (Utc::now(), text("timezone", "UTC"));
    let installs = s.get("autoUpdateEnabled").is_some_and(|v| v == true);
    let before = s.get("updateCheck").filter(|c| c.is_object());
    if s.get("updateCheckEnabled").is_none_or(|v| v != false) {
        let mut last = LAST.lock().await;
        let due = cron::due(&text("updateCheckSchedule", "0 * * * *"), &zone, now, *last);
        *last = due.or(*last);
        drop(last);
        if due.is_some() || before.is_none() {
            let check = check_for_updates(&app.db).await?;
            // Once for each new version, not at every look.
            if is_available(&check) && !installs && before.is_none_or(|b| b["latest"] != check["latest"]) {
                let latest = check["latest"].as_str().unwrap_or_default();
                let e = Event {
                    title: format!("Serve {latest} is available"),
                    body: format!("This instance runs {}. Open Settings → Updates to see what changed.", version()),
                    ok: true,
                    url: Some("/settings/updates".into()),
                    status: Some("available".into()),
                    data: json!({ "current": version(), "latest": latest, "releaseUrl": check["url"] }),
                    ..Event::default()
                };
                notify(app, &settings::root_organization(&app.db).await?.unwrap_or_default(), "instance.update.available", e, To::Followers).await;
            }
        }
    }
    if !installs || !is_compose_install() {
        return Ok(());
    }
    let schedule = text("autoUpdateSchedule", "0 3 * * *");
    let last = s.get("autoUpdateLastDue").and_then(Value::as_str).and_then(|t| t.parse().ok());
    let Some(due) = cron::due(&schedule, &zone, now, last) else { return Ok(()) };
    // Saved: a restart in the same minute must not start a second one.
    settings::save(&app.db, "autoUpdateLastDue", Some(&json!(due.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)))).await?;
    if is_running(&saved(app).await?) {
        return Ok(());
    }
    let check = check_for_updates(&app.db).await?;
    let Some(to) = check["latest"].as_str().filter(|_| is_available(&check)) else { return Ok(()) };
    if begin(app, to).await?.is_some() {
        line(app, &format!("Started automatically by the update schedule ({schedule}).")).await;
        queue(app, to).await?;
    }
    Ok(())
}

/* Installing */

/// The image without its tag or digest.
fn repository(image: &str) -> &str {
    let image = image.split('@').next().unwrap_or_default();
    image.rsplit_once(':').filter(|(_, tag)| !tag.contains('/')).map_or(image, |(name, _)| name)
}

/// The image that the installation runs now, from its .env.
async fn installed_image() -> String {
    let text = tokio::fs::read_to_string(data_dir().join(".env")).await.unwrap_or_default();
    let image = text.lines().find_map(|l| l.strip_prefix("SERVE_IMAGE=")).map(str::trim).filter(|i| !i.is_empty());
    image.unwrap_or(DEFAULT_IMAGE).to_owned()
}

/// Installs only what the release workflow built and signed. It signs without a key of its own: the signature names
/// the workflow and the tag it ran for, and GitHub vouches for that. A copy that someone else pushed has none.
async fn check_signature(app: &App, digest: &str) -> anyhow::Result<()> {
    if std::env::var("SERVE_UPDATE_VERIFY").is_ok_and(|v| v == "off") {
        line(app, "Signature check skipped (SERVE_UPDATE_VERIFY=off).").await;
        return Ok(());
    }
    let own = update_repository();
    let signer = format!(r"^https://github\.com/{}/\.github/workflows/image\.yml@refs/tags/v", regex::escape(&own));
    let mut run = tokio::process::Command::new("cosign");
    run.args(["verify", "--certificate-identity-regexp", &signer, "--certificate-oidc-issuer", "https://token.actions.githubusercontent.com", digest]).kill_on_drop(true);
    let out = match tokio::time::timeout(Duration::from_secs(120), run.output()).await.context("cosign did not answer within 2 minutes")? {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("cosign is not installed, so the release signature cannot be checked. Set SERVE_UPDATE_VERIFY=off to update without the check.")
        }
        out => out?,
    };
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = said.lines().filter(|l| !l.is_empty()).collect();
        bail!("The image is not signed by the {own} release workflow: {}", lines[lines.len().saturating_sub(2)..].join(" "));
    }
    line(app, &format!("Signature checked: signed by the {own} release workflow.")).await;
    Ok(())
}

/// What the container does: put the new compose file in place, start the new version and wait for it, or go back.
fn script(dir: &str, previous: &str, image: &str) -> String {
    include_str!("../../data/instance/update.sh").replace("'@DIR@'", &sh(dir)).replace("'@PREVIOUS@'", &sh(previous)).replace("'@IMAGE@'", &sh(image))
}

/// Between the note that the container runs and its start.
static STARTING: Mutex<()> = Mutex::const_new(());

/// Backs up the instance, pulls the new image, and starts a container of it that restarts everything. It has to be
/// another container: the restart replaces this one.
pub async fn run(app: &App, to: &str) -> anyhow::Result<()> {
    if !is_compose_install() {
        bail!("This installation is not managed by Docker Compose; update it by hand.");
    }
    let started = saved(app).await?;
    // A job from before a restart must not start a second one.
    if started["state"] != "backing-up" || started["to"] != to {
        return Ok(());
    }
    let done = install(app, to).await;
    if let Err(e) = &done {
        let why = format!("==> {e:#}");
        change(app, |run| {
            add_line(run, &why);
            run["state"] = "failed".into();
            run["finishedAt"] = now_iso().into();
        })
        .await?;
    }
    done
}

async fn install(app: &App, to: &str) -> anyhow::Result<()> {
    let dir = data_dir();
    if let Ok(free) = fs4::available_space(&dir)
        && free < NEEDED
    {
        let gb = free as f64 / f64::from(1 << 30);
        bail!("Only {gb:.1} GB is free on {}; an update needs at least 2 GB. Free some space (Servers → Clean up) and try again.", dir.display());
    }
    line(app, "==> Backing up this instance first").await;
    let backup = backups::note(app, "update", false).await?.unwrap_or_default();
    let (lines, mut told) = mpsc::unbounded_channel::<String>();
    let log = move |text: String| drop(lines.send(text));
    let written = async {
        while let Some(text) = told.recv().await {
            line(app, &text).await;
        }
    };
    let made = async move { backups::run(app, &backup, &log).await };
    tokio::join!(made, written).0?;
    line(app, "Backup finished").await;

    let previous = installed_image().await;
    let own = repository(&previous).to_owned();
    // The exact version, so that there is a tag to come back to.
    let tagged = format!("{own}:{}", to.trim_start_matches(['v', 'V']));
    line(app, &format!("==> Pulling {tagged}")).await;
    let m = app.machine(LOCAL).await?;
    let (lines, mut told) = mpsc::channel::<String>(64);
    let written = async {
        // A line now and then: each layer tells of each step.
        let mut last = None;
        while let Some(text) = told.recv().await {
            if last.is_none_or(|t: std::time::Instant| t.elapsed() > Duration::from_secs(3)) {
                last = Some(std::time::Instant::now());
                line(app, &text).await;
            }
        }
    };
    let pulled = async move { docker::pull(&app.machine(LOCAL).await?.docker, &tagged, None, None, Some(&lines)).await.map(|()| tagged) };
    let (tagged, ()) = tokio::join!(pulled, written);
    let tagged = tagged?;
    line(app, "Image pulled").await;

    // By digest: the bytes that are checked are the ones that run, whatever the tag leads to later.
    line(app, "==> Checking the release signature").await;
    let digests = m.docker.inspect_image(&tagged).await?.repo_digests.unwrap_or_default();
    let digest = digests.iter().find(|d| repository(d) == own).with_context(|| format!("{tagged} has no registry digest, so its signature cannot be checked."))?;
    check_signature(app, digest).await?;
    let image = format!("{tagged}@{}", digest.split_once('@').map_or("", |(_, d)| d));
    change(app, |run| {
        run["previousImage"] = previous.clone().into();
        run["image"] = image.clone().into();
    })
    .await?;

    docker::remove_now(&m.docker, CONTAINER).await?;
    let socket = std::env::var("DOCKER_SOCKET").unwrap_or_else(|_| "/var/run/docker.sock".into());
    let dir = dir.display().to_string();
    let body = ContainerCreateBody {
        image: Some(image.clone()),
        entrypoint: Some(vec!["sh".into(), "-c".into()]),
        cmd: Some(vec![script(&dir, &previous, &image)]),
        labels: Some([(label::MANAGED.to_owned(), "true".to_owned()), (label::KIND.to_owned(), "updater".to_owned())].into()),
        host_config: Some(HostConfig {
            binds: Some(vec![format!("{socket}:/var/run/docker.sock"), format!("{dir}:{dir}")]),
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None }),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    m.docker.create_container(Some(CreateContainerOptionsBuilder::default().name(CONTAINER).build()), body).await?;
    // Noted before the start: it replaces this worker soon after, and an update that still says it backs up would be
    // called failed then.
    let _starting = STARTING.lock().await;
    change(app, |run| {
        run["state"] = "running".into();
        run["container"] = CONTAINER.into();
    })
    .await?;
    m.docker.start_container(CONTAINER, None).await?;
    line(app, "The update container is running. The dashboard restarts in a moment.").await;
    Ok(())
}

/// What the update's container has said so far.
pub async fn output(app: &App) -> Option<String> {
    let m = app.machine(LOCAL).await.ok()?;
    docker::last_lines(&m.docker, CONTAINER, 200).await.ok()
}

/// At the worker's start and each minute: once the container is done, keeps how it went and what it said, and removes
/// it with the images that are not needed any more.
pub async fn settle(app: &App) -> anyhow::Result<()> {
    let run = saved(app).await?;
    let (Some(container), "running", Ok(_starting)) = (run["container"].as_str(), run["state"].as_str().unwrap_or_default(), STARTING.try_lock()) else { return Ok(()) };
    let m = app.machine(LOCAL).await?;
    let state = docker::found(m.docker.inspect_container(container, None).await)?.map(|c| c.state.unwrap_or_default());
    if state.as_ref().is_some_and(|s| s.running == Some(true)) {
        return Ok(());
    }
    let said = output(app).await.unwrap_or_default();
    // One that never started has code 0, which says nothing.
    let was_made_only = state.as_ref().and_then(|s| s.status).is_some_and(|s| s == bollard::models::ContainerStateStatusEnum::CREATED);
    let code = state.as_ref().and_then(|s| s.exit_code).filter(|_| !was_made_only);
    let (from, to) = (run["from"].as_str().unwrap_or_default(), run["to"].as_str().unwrap_or_default());
    let is_new = !is_newer(to, &version());
    let ended = match code {
        Some(0) => "success",
        None if state.is_none() && is_new => "success",
        Some(WENT_BACK) => "rolled-back",
        _ => "failed",
    };
    let code_text = code.map_or("unknown".to_owned(), |c| c.to_string());
    change(app, |run| {
        add_line(run, said.trim_end());
        if ended == "failed" {
            add_line(run, &format!("\nThe update container exited with code {code_text}."));
        }
        run["state"] = ended.into();
        run["finishedAt"] = now_iso().into();
    })
    .await?;
    docker::remove_now(&m.docker, container).await?;
    if ended == "success"
        && let Err(e) = drop_old_images(&m.docker, &run).await
    {
        tracing::warn!("Images of older versions: {e:#}");
    }
    let (title, body) = match ended {
        "success" => (format!("Serve updated to {to}"), format!("Updated from {from}.")),
        "rolled-back" => (
            format!("Serve update to {to} was rolled back"),
            format!("The new version did not start correctly, so Serve went back to {from}. Open Settings → Updates for the log."),
        ),
        _ => (format!("Serve update to {to} failed"), format!("The update container exited with code {code_text}. Serve keeps running {}.", version())),
    };
    let ok = ended == "success";
    let e = Event {
        title,
        body,
        ok,
        url: Some("/settings/updates".into()),
        status: Some((if ok { "updated" } else { "failed" }).into()),
        dedup_key: Some(format!("instance-update:{to}")),
        data: json!({ "from": from, "to": to, "exitCode": code }),
        ..Event::default()
    };
    let root = settings::root_organization(&app.db).await?.unwrap_or_default();
    notify(app, &root, if ok { "instance.update.success" } else { "instance.update.failed" }, e, To::Followers).await;
    Ok(())
}

/// An update that was backing up when the worker stopped.
pub async fn recover(app: &App) -> anyhow::Result<()> {
    give_up(app, "==> The worker restarted before the update began. Start it again.").await
}

/// An update that does not get past its backup.
pub async fn give_up(app: &App, line: &str) -> anyhow::Result<()> {
    if saved(app).await?["state"] == "backing-up" {
        change(app, |run| {
            add_line(run, line);
            run["state"] = "failed".into();
            run["finishedAt"] = now_iso().into();
        })
        .await?;
    }
    Ok(())
}

/// All but the new image and the one before.
async fn drop_old_images(d: &bollard::Docker, run: &Value) -> anyhow::Result<()> {
    let Some(image) = run["image"].as_str() else { return Ok(()) };
    let kept: Vec<&str> = [Some(image), run["previousImage"].as_str()].into_iter().flatten().filter_map(|i| i.split('@').next()).collect();
    let filters: std::collections::HashMap<&str, Vec<&str>> = [("reference", vec![repository(image)])].into();
    for i in d.list_images(Some(ListImagesOptionsBuilder::default().filters(&filters).build())).await? {
        if !i.repo_tags.is_empty() && !i.repo_tags.iter().any(|t| kept.contains(&t.as_str())) {
            // One in use stays.
            let _ = d.remove_image(&i.id, None::<bollard::query_parameters::RemoveImageOptions>, None).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_and_script() {
        assert_eq!(repository("ghcr.io/serve-bd/serve:1.2@sha256:abc"), "ghcr.io/serve-bd/serve");
        assert_eq!((repository("localhost:5000/serve"), repository("serve:latest")), ("localhost:5000/serve", "serve"));
        let s = script("/data/it's", "a:1", "a:2");
        assert!(s.contains("D='/data/it'\\''s'") && s.contains("PREV='a:1'") && s.contains("NEW='a:2'") && !s.contains("='@"));
        assert!(std::process::Command::new("sh").args(["-n", "-c", &s]).status().unwrap().success());
        let mut run = json!({ "log": "a\n" });
        add_line(&mut run, "b");
        assert_eq!(run["log"], "a\nb\n");
        add_line(&mut run, &"é".repeat(LOG));
        assert_eq!(run["log"].as_str().unwrap().chars().count(), LOG);
    }
}
