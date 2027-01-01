//! Deploying a stack: its services wave by wave, each once what it needs is ready.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, types::Json};

use super::file::Need;
use crate::{
    App, Shared,
    common::ids::new_id,
    deploy::queue::{self as deploys, New},
    worker::queue::{Job, enqueue},
};

/// How long a run waits for the CLI to send a folder.
const UPLOAD: TimeDelta = TimeDelta::minutes(30);
/// One that still goes on after this, like a deploy that waits for approval all day, ends.
const MOST: TimeDelta = TimeDelta::hours(6);
const TICK: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub key: String,
    pub service_id: String,
    pub wave: usize,
    pub needs: Vec<Need>,
    /// waiting, deploying, success, unchanged, failed or skipped.
    pub state: String,
    pub deployment_id: Option<String>,
    pub note: Option<String>,
    #[serde(default)]
    pub awaiting_upload: bool,
    #[serde(default)]
    pub upload: Option<Value>,
}

impl Step {
    fn is_good(&self) -> bool {
        matches!(self.state.as_str(), "success" | "unchanged")
    }

    fn is_over(&self) -> bool {
        self.is_good() || matches!(self.state.as_str(), "failed" | "skipped")
    }

    fn end(&mut self, state: &str, note: impl Into<String>) {
        self.state = state.into();
        self.note = Some(note.into());
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct Run {
    pub id: String,
    pub environment_id: String,
    pub stack_name: String,
    pub status: String,
    pub steps: Json<Vec<Step>>,
    pub user_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

const SELECT: &str = "select id, environment_id, stack_name, status, steps, user_id, created_at, finished_at from stack_run";

impl Run {
    pub async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} where id = $1"))).bind(id).fetch_optional(&app.db).await
    }

    pub async fn last(app: &App, environment_id: &str, stack: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} where environment_id = $1 and stack_name = $2 order by created_at desc limit 1")))
            .bind(environment_id)
            .bind(stack)
            .fetch_optional(&app.db)
            .await
    }

    /// It stays locked: an upload that comes meanwhile waits, and is not written over.
    async fn locked(tx: &mut PgConnection, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} where id = $1 for update"))).bind(id).fetch_optional(tx).await
    }

    /// As the API shows it.
    pub fn view(&self) -> Value {
        let time = |t: DateTime<Utc>| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let step = |s: &Step| {
            json!({
                "key": s.key, "serviceId": s.service_id, "wave": s.wave, "needs": s.needs, "state": s.state, "deploymentId": s.deployment_id, "note": s.note,
                "awaitingUpload": s.awaiting_upload,
            })
        };
        json!({
            "id": self.id, "stack": self.stack_name, "status": self.status, "createdAt": time(self.created_at), "finishedAt": self.finished_at.map(time),
            "services": self.steps.iter().map(step).collect::<Vec<_>>(),
        })
    }
}

pub struct Part {
    pub key: String,
    pub service_id: String,
    pub wave: usize,
    pub needs: Vec<Need>,
    /// Else it is ready: it did not change, and runs.
    pub deploy: bool,
    /// The CLI sends its folder next.
    pub upload: bool,
}

async fn queue(app: &App, id: &str, trigger: &str, at: Option<DateTime<Utc>>) -> sqlx::Result<()> {
    let job = Job { kind: "stack.advance", payload: json!({ "runId": id, "trigger": trigger }), key: Some(&format!("stack:{id}")), attempts: 3, at };
    enqueue(&app.db, job).await.map(drop)
}

/// A newer one takes over: what the older one did not start is left out.
pub async fn start(app: &App, environment_id: &str, stack: &str, parts: Vec<Part>, user_id: &str, trigger: &str) -> sqlx::Result<String> {
    cancel_all(app, environment_id, stack, "A newer serve compose up took over.").await?;
    let steps: Vec<Step> = parts
        .into_iter()
        .map(|p| Step {
            state: if p.deploy { "waiting".into() } else { "unchanged".into() },
            awaiting_upload: p.deploy && p.upload,
            key: p.key,
            service_id: p.service_id,
            wave: p.wave,
            needs: p.needs,
            ..Step::default()
        })
        .collect();
    let (id, works) = (new_id(), steps.iter().any(|s| s.state == "waiting"));
    sqlx::query("insert into stack_run (id, environment_id, stack_name, steps, user_id, status) values ($1, $2, $3, $4, $5, $6)")
        .bind(&id)
        .bind(environment_id)
        .bind(stack)
        .bind(Json(steps))
        .bind(user_id)
        .bind(if works { "running" } else { "success" })
        .execute(&app.db)
        .await?;
    if works {
        queue(app, &id, trigger, None).await?;
    }
    Ok(id)
}

/// What is not started yet is left out; deployments that run go on.
pub async fn cancel_all(app: &App, environment_id: &str, stack: &str, why: &str) -> sqlx::Result<()> {
    let ids: Vec<String> = sqlx::query_scalar("select id from stack_run where environment_id = $1 and stack_name = $2 and status = 'running'")
        .bind(environment_id)
        .bind(stack)
        .fetch_all(&app.db)
        .await?;
    for id in ids {
        let mut tx = app.db.begin().await?;
        let Some(mut run) = Run::locked(&mut tx, &id).await?.filter(|r| r.status == "running") else { continue };
        run.steps.iter_mut().filter(|s| s.state == "waiting").for_each(|s| s.end("skipped", why));
        sqlx::query("update stack_run set steps = $2, status = 'cancelled', finished_at = now() where id = $1").bind(&id).bind(run.steps).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    Ok(())
}

/// The folder that the CLI sent for a service. Only the one who started the run may: it is deployed, and approved, as
/// theirs.
pub async fn attach(app: &App, id: &str, service_id: &str, upload: Value, user_id: &str) -> sqlx::Result<bool> {
    let mut tx = app.db.begin().await?;
    let Some(mut run) = Run::locked(&mut tx, id).await?.filter(|r| r.status == "running" && r.user_id.as_deref() == Some(user_id)) else { return Ok(false) };
    let Some(step) = run.steps.iter_mut().find(|s| s.service_id == service_id && s.awaiting_upload && s.state == "waiting") else { return Ok(false) };
    step.upload = Some(upload);
    step.awaiting_upload = false;
    sqlx::query("update stack_run set steps = $2 where id = $1").bind(id).bind(run.steps).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}

/// The job "stack.advance": follows the deployments, and starts what may start. It queues itself until the end.
pub async fn advance(app: &Shared, payload: &Value) -> anyhow::Result<()> {
    let (id, trigger) = (payload["runId"].as_str().unwrap_or_default(), payload["trigger"].as_str().unwrap_or("manual"));
    let mut tx = app.db.begin().await?;
    let Some(mut run) = Run::locked(&mut tx, id).await?.filter(|r| r.status == "running") else { return Ok(()) };
    let age = Utc::now() - run.created_at;
    let steps = &mut run.steps.0;
    follow(app, steps, age > MOST).await?;
    for i in 0..steps.len() {
        if steps[i].state == "waiting" {
            begin(app, steps, i, age, trigger, run.user_id.as_deref()).await?;
        }
    }
    let over = steps.iter().all(Step::is_over);
    let status = if !over {
        "running"
    } else if steps.iter().all(Step::is_good) {
        "success"
    } else {
        "failed"
    };
    sqlx::query("update stack_run set steps = $2, status = $3, finished_at = case when $4 then now() end where id = $1")
        .bind(id)
        .bind(&run.steps)
        .bind(status)
        .bind(over)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if !over {
        queue(app, id, trigger, Some(Utc::now() + TICK)).await?;
    }
    Ok(())
}

#[derive(FromRow)]
struct Deployment {
    id: String,
    status: String,
    error: Option<String>,
}

fn first_line(text: Option<String>, otherwise: &str) -> String {
    text.as_deref().and_then(|t| t.lines().next()).filter(|l| !l.is_empty()).unwrap_or(otherwise).to_owned()
}

/// `late`: past the limit the run ends. A deployment that still runs has a limit of its own, and is not followed any
/// more.
async fn follow(app: &App, steps: &mut [Step], late: bool) -> sqlx::Result<()> {
    for s in steps {
        if late && s.state == "waiting" {
            s.end("skipped", "The run took longer than 6 hours.");
        }
        let Some(id) = s.deployment_id.clone().filter(|_| s.state == "deploying") else { continue };
        let mut d: Option<Deployment> = sqlx::query_as("select id, status, error from deployment where id = $1").bind(id).fetch_optional(&app.db).await?;
        // A newer one took its place, by a push or a person: that one counts.
        if d.as_ref().is_some_and(|d| d.status == "superseded") {
            d = sqlx::query_as("select id, status, error from deployment where service_id = $1 order by created_at desc limit 1")
                .bind(&s.service_id)
                .fetch_optional(&app.db)
                .await?;
            s.deployment_id = d.as_ref().map(|d| d.id.clone()).or_else(|| s.deployment_id.take());
        }
        let Some(d) = d else {
            s.end("failed", "Its deployment is gone.");
            continue;
        };
        match d.status.as_str() {
            "success" => (s.state, s.note) = ("success".into(), None),
            "cancelled" => s.end("failed", "Its deployment was cancelled."),
            "failed" => s.end("failed", first_line(d.error, "Its deployment failed.")),
            "waiting" if late => s.end("failed", "Its deployment still waits for approval: approve it in the dashboard."),
            "waiting" => s.note = Some("Waiting for approval.".into()),
            _ if late => s.end("failed", "Its deployment had not finished after 6 hours. See its deployment."),
            _ => {}
        }
    }
    Ok(())
}

/// Starts one that waits, when all that it needs is ready.
async fn begin(app: &Shared, steps: &mut [Step], i: usize, age: TimeDelta, trigger: &str, user_id: Option<&str>) -> anyhow::Result<()> {
    for n in steps[i].needs.clone() {
        let Some(on) = steps.iter().find(|s| s.key == n.on) else { continue };
        if matches!(on.state.as_str(), "failed" | "skipped") {
            let why = format!("{} {}.", on.key, if on.state == "failed" { "failed" } else { "was skipped" });
            steps[i].end("skipped", why);
            return Ok(());
        }
        let ready = on.is_good()
            || (n.condition == "started" && on.state == "deploying" && {
                let status: Option<String> = sqlx::query_scalar("select status from deployment where id = $1").bind(&on.deployment_id).fetch_optional(&app.db).await?;
                status.as_deref() == Some("deploying")
            });
        if !ready {
            return Ok(());
        }
    }
    let s = &mut steps[i];
    if s.awaiting_upload {
        if age > UPLOAD {
            s.end("failed", "Its folder was never uploaded. Run serve compose up again.");
        } else {
            s.note = Some("Waiting for its files from the CLI.".into());
        }
        return Ok(());
    }
    // "cli" reads as files that the CLI sent: without any it is as from the API.
    let trigger = if trigger == "cli" && s.upload.is_none() { "api" } else { trigger };
    match deploys::queue(app, &s.service_id, trigger, New { user_id: user_id.map(str::to_owned), upload: s.upload.clone(), ..New::default() }).await {
        Err(e) => s.end("failed", e.to_string()),
        Ok(id) => {
            let d: Option<(String, Option<String>)> = sqlx::query_as("select status, error from deployment where id = $1").bind(&id).fetch_optional(&app.db).await?;
            match d {
                Some((status, why)) if matches!(status.as_str(), "failed" | "cancelled") => s.end("failed", first_line(why, "The deployment did not start.")),
                _ => (s.state, s.deployment_id, s.note) = ("deploying".into(), Some(id), None),
            }
        }
    }
    Ok(())
}
