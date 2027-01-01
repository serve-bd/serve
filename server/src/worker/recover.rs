//! What a worker that stopped in the middle left: it is brought to an end before the first job.

use std::path::Path;

use serde_json::{Value, json};
use sqlx::FromRow;

use super::jobs::{fail_branch, fail_proxy_switch, settle_deployment, settle_service};
use crate::{
    Shared, backups,
    databases::copy,
    deploy::Cancel,
    instance,
    servers::{rotate, updates},
    worker::queue::{Job, enqueue},
};

#[derive(FromRow)]
struct Cut {
    r#type: String,
    payload: Value,
    concurrency_key: Option<String>,
}

impl Cut {
    fn text(&self, key: &str) -> &str {
        self.payload[key].as_str().unwrap_or_default()
    }
}

fn note(what: &str, done: anyhow::Result<()>) {
    if let Err(e) = done {
        tracing::error!("After the restart, {what}: {e:#}");
    }
}

pub async fn run(app: &Shared) -> anyhow::Result<()> {
    let db = &app.db;
    note("instance backups", instance::backups::recover(app).await);
    // Tests of backups: done again at the next round.
    sqlx::query("update backup set verify_status = null where verify_status = 'running'").execute(db).await?;
    let cut: Vec<Cut> = sqlx::query_as("update job set status = 'failed', error = 'Worker restarted while the job was running', finished_at = now() where status = 'running' returning type, payload, concurrency_key").fetch_all(db).await?;
    if !cut.is_empty() {
        tracing::info!("Recovered {} interrupted job(s)", cut.len());
    }
    empty_build_folders().await;
    for j in &cut {
        note(&j.r#type, one(app, j).await);
    }
    // Deployments that were on their way.
    let stuck: Vec<(String, String)> = sqlx::query_as(
        "update deployment set status = 'failed', error = 'The worker restarted during this deployment.', finished_at = now() where status in ('building', 'deploying') returning id, service_id",
    )
    .fetch_all(db)
    .await?;
    for (id, service) in &stuck {
        note("a deployment", settle_deployment(app, id, service).await);
    }
    // An update that was cut off while it backed up or pulled must not block the next one.
    note("the update", instance::updates::recover(app).await);

    // Backups and restores that still wait for their job are left alone.
    let waiting: Vec<String> = sqlx::query_scalar(
        "select distinct payload->>'backupId' from job where status = 'pending' and type in ('backup.run', 'backup.restore', 'backup.import') and payload ? 'backupId'",
    )
    .fetch_all(db)
    .await?;
    let ran: Vec<String> = cut.iter().filter(|j| matches!(j.r#type.as_str(), "backup.restore" | "backup.import")).map(|j| j.text("backupId").to_owned()).collect();
    note("backups", backups::recover(app, &waiting, &ran).await);

    // Certificates that were being issued get another try.
    let certificates: Vec<String> = sqlx::query_scalar("update certificate set status = 'pending' where status = 'issuing' returning id").fetch_all(db).await?;
    for id in certificates {
        enqueue(db, Job { kind: "certificate.issue", payload: json!({ "certificateId": id }), key: Some(&format!("cert:{id}")), ..Job::default() }).await?;
    }
    // Deployments that never got a job.
    let lost: Vec<(String, String)> = sqlx::query_as(
        "select id, service_id from deployment d where status = 'queued' and not exists (select 1 from job j where j.type = 'deploy' and j.status = 'pending' and j.payload->>'deploymentId' = d.id)
         order by created_at",
    )
    .fetch_all(db)
    .await?;
    for (id, service) in lost {
        enqueue(db, Job { kind: "deploy", payload: json!({ "deploymentId": id }), key: Some(&format!("service:{service}")), ..Job::default() }).await?;
    }
    Ok(())
}

async fn one(app: &Shared, j: &Cut) -> anyhow::Result<()> {
    let db = &app.db;
    match j.r#type.as_str() {
        // The service's row is gone: nothing else would ever remove the rest.
        "service.delete" => {
            enqueue(db, Job { kind: "service.delete", payload: j.payload.clone(), key: j.concurrency_key.as_deref(), ..Job::default() }).await?;
            Ok(())
        }
        // "Run now" would be refused while a run never ends.
        "task.run" => {
            sqlx::query(
                "update task_run set status = 'failed', finished_at = now(), output = 'Interrupted: the worker restarted during this run.' where id = $1 and status = 'running'",
            )
            .bind(j.text("runId"))
            .execute(db)
            .await?;
            Ok(())
        }
        "proxy.switch" => Ok(fail_proxy_switch(app, j.text("serverId"), "The worker restarted during the switch. Switch again to finish it.").await?),
        "ssh-key.rotate" => Ok(rotate::fail(app, j.text("keyId"), "The worker restarted in the middle. Start it again.").await?),
        // It would say "Copying data…" for good, and block a reset.
        "database.branch" => {
            let why = if j.payload["op"] == "delete" {
                "Not deleted: the worker restarted. Delete it again."
            } else {
                "The worker restarted during the copy. Reset the branch to copy it again."
            };
            Ok(fail_branch(app, j.text("branchId"), why).await?)
        }
        "environment.copy-data" => copy::interrupted(app, &j.payload, "the worker restarted.").await,
        // A stop that was cut off left "stopped", which nobody watches, while some containers may still run: it runs again,
        // unless something else was asked for since.
        "service.stop" => {
            let id = j.text("serviceId");
            let again: bool = sqlx::query_scalar(
                "select exists (select 1 from service where id = $1 and status = 'stopped') and not exists (select 1 from job where concurrency_key = 'service:' || $1 and status = 'pending')",
            )
            .bind(id)
            .fetch_one(db)
            .await?;
            if again {
                enqueue(db, Job { kind: "service.stop", payload: json!({ "serviceId": id }), key: Some(&format!("service:{id}")), ..Job::default() }).await?;
            }
            Ok(())
        }
        // The preview would never be deployed, and a copy that was not cleaned up yet would keep personal data.
        "preview.database" => copy::prepare_preview(app, &Cancel::default(), &j.payload, true).await,
        // It would stay "validating", which deployments wait for and the look for servers leaves out.
        "server.setup" => {
            enqueue(db, Job { kind: "server.setup", payload: j.payload.clone(), key: Some(&format!("server:{}", j.text("serverId"))), ..Job::default() }).await?;
            Ok(())
        }
        // It would seem to run, and refuse each later install.
        "server.os-updates" => Ok(updates::fail(app, j.text("serverId"), "The worker restarted during the install. Check the server, then install again.").await?),
        // "deploying" is not watched: the containers say what runs.
        "service.start" => settle_service(app, j.text("serviceId"), "deploying").await,
        _ => Ok(()),
    }
}

/// Clones of builds that were cut off. Their ".auth" folders have the SSH key of git in them, which else goes right after
/// the clone.
async fn empty_build_folders() {
    let data = instance::data_dir();
    let below = async |dir: &Path| {
        let mut all = Vec::new();
        if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
            while let Ok(Some(e)) = entries.next_entry().await {
                all.push(e.path());
            }
        }
        all
    };
    for path in below(&data.join("builds")).await {
        let _ = tokio::fs::remove_dir_all(path).await;
    }
    for path in below(&data.join("services")).await {
        let _ = tokio::fs::remove_dir_all(path.join("repo.auth")).await;
    }
}
