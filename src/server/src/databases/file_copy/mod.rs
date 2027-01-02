//! A database copied by its files into another one on the same machine: many times faster than a dump, which writes
//! every row again and builds each index anew. The engine's own tool copies them while the database works, in a
//! container on the new server's volume, so the data never passes through Serve. The copy is made ready beside the
//! new server's data and changes places with it only at the end, so until then that server is as it was.
//!
//! The files hold the whole server, and a dump only one database. So before anybody can reach the copy, its other
//! databases go, and it takes only the logins the new server had.

mod my;
mod postgres;

use anyhow::{Context, bail};
use bollard::query_parameters::StopContainerOptionsBuilder;

use super::{commands::Creds, container, copy::healthy, engines::sh, plan::data_path, upgrade::Side};
use crate::{App, Shared, backups::volumes::Helper, dashboard::Service, deploy::Cancel, docker};

const NEW: &str = ".serve-copy";
const OLD: &str = ".serve-before-copy";
/// Where the new server's volume is in the container that copies.
const AT: &str = "/mnt/new";

/// Both servers, and how to sign in to each.
struct Pair<'a> {
    from: &'a Service,
    to: &'a Service,
    /// The first server's.
    c: Creds,
    a: Side,
    b: Side,
}

/// Whether the files of this engine can be copied.
pub fn can(s: &Service) -> bool {
    matches!(s.database()["engine"].as_str(), Some("postgres" | "mysql" | "mariadb"))
}

async fn side(app: &App, cancel: &Cancel, s: &Service) -> anyhow::Result<Side> {
    let (m, c) = (app.machine(&s.server_id).await?, container::creds(app, s));
    let container = container::of(&m.docker, s).await?;
    let env = if c.engine == "postgres" { postgres::env(&c) } else { vec![format!("MYSQL_PWD={}", c.password)] };
    Ok(Side { docker: m.docker.clone(), container, env, password: c.password, cancel: cancel.clone() })
}

/// Copies one service into another that was just made and runs. An error: the other one is as it was, and a dump may
/// still do it.
pub async fn copy(app: &Shared, cancel: &Cancel, from: &Service, to: &Service) -> anyhow::Result<()> {
    let (c, new) = (container::creds(app, from), container::creds(app, to));
    if (&c.database, &c.username) != (&new.database, &new.username) {
        bail!("its database or user has another name");
    }
    if from.server_id != to.server_id {
        bail!("it goes to another server");
    }
    let (a, b) = (side(app, cancel, from).await?, side(app, cancel, to).await?);
    let pair = Pair { from, to, c, a, b };
    match pair.c.engine.as_str() {
        "postgres" => postgres::copy(app, cancel, &pair).await,
        _ => my::copy(app, cancel, &pair).await,
    }
}

impl Pair<'_> {
    /// A container on the new server's volume, which reaches the first server over its own 127.0.0.1. `binds`: what
    /// else it mounts.
    async fn helper(&self, mut binds: Vec<String>) -> anyhow::Result<Helper> {
        let dir = data_path(self.to.database()).trim_end_matches('/');
        let volume = mounted(&self.b, dir).await?;
        self.b.run(&format!("rm -rf {}", sh(&format!("{dir}/{NEW}")))).await?;
        let image = self.b.docker.inspect_container(&self.b.container, None).await?.image.context("the image is not known")?;
        let name = helper_name(self.to);
        docker::remove_now(&self.b.docker, &name).await?;
        binds.push(format!("{volume}:{AT}"));
        Helper::of(&self.b.docker, name, &image, binds, &format!("container:{}", self.a.container)).await
    }

    fn inside(&self, helper: &Helper, env: &[(&str, &str)]) -> Side {
        Side { container: helper.inside.container.clone(), env: env.iter().map(|(k, v)| format!("{k}={v}")).collect(), ..self.a.clone() }
    }

    /// Gives the new server the files when `made` is fine, and leaves nothing of the work.
    async fn end(&self, app: &Shared, cancel: &Cancel, helper: Helper, made: anyhow::Result<()>) -> anyhow::Result<()> {
        let done = match made {
            Ok(()) => swap(app, cancel, self.to, &self.b, &helper).await,
            Err(e) => Err(e),
        };
        helper.end().await;
        if done.is_err() {
            // Also after a stop: it takes as much room as the data.
            tidy_up(app, self.to).await;
        }
        done
    }
}

fn helper_name(to: &Service) -> String {
    format!("serve-copy-{}", to.slug)
}

/// The volume or folder that holds the data.
async fn mounted(s: &Side, dir: &str) -> anyhow::Result<String> {
    let mounts = s.docker.inspect_container(&s.container, None).await?.mounts.unwrap_or_default();
    let found = mounts.into_iter().find(|m| m.destination.as_deref().map(|d| d.trim_end_matches('/')) == Some(dir));
    found.and_then(|m| m.name.filter(|n| !n.is_empty()).or(m.source)).context("the data is not in a volume")
}

/// After a copy that did not end: nothing of it stays, and the database runs.
pub async fn tidy_up(app: &App, to: &Service) {
    if !can(to) {
        return;
    }
    let work = async {
        let m = app.machine(&to.server_id).await?;
        docker::remove_now(&m.docker, &helper_name(to)).await?;
        let b = side(app, &Cancel::default(), to).await?;
        docker::done(b.docker.start_container(&b.container, None).await, &[304])?;
        b.run(&format!("cd {} && rm -rf {NEW} {OLD}", sh(data_path(to.database())))).await
    };
    if let Err(e) = work.await {
        tracing::warn!("Nothing could be tidied up after the copy into {}: {e:#}", to.name);
    }
}

/// Stops the new server for a moment to give it the files. When it does not start with them, it gets its old ones back.
async fn swap(app: &Shared, cancel: &Cancel, to: &Service, b: &Side, helper: &Helper) -> anyhow::Result<()> {
    // Not stopped in the middle: it takes seconds.
    let whole = Cancel::default();
    let stop = async || b.docker.stop_container(&b.container, Some(StopContainerOptionsBuilder::default().t(60).build())).await;
    let start = async || docker::done(b.docker.start_container(&b.container, None).await, &[304]).map_err(|e| anyhow::anyhow!(docker::reason(&e)));
    let work = async {
        stop().await?;
        // Files with a dot stay: the health check's password is in one.
        let change = format!(
            "set -e; cd {AT}; rm -rf {OLD}; mkdir {OLD}; mv -- * {OLD}/; touch {OLD}/.whole; mv {NEW}/* .; rmdir {NEW}; [ -e mariadb_upgrade_info ] || cp -p {OLD}/mariadb_upgrade_info . 2>/dev/null || true"
        );
        helper.inside.quiet(&whole, &change).await?;
        start().await?;
        healthy(app, cancel, to).await
    };
    let done = work.await;
    if done.is_ok() {
        helper.inside.quiet(&whole, &format!("rm -rf {AT}/{OLD}")).await?;
        return Ok(());
    }
    let _ = stop().await;
    let back = format!("cd {AT}; [ -d {OLD} ] || exit 0; [ ! -e {OLD}/.whole ] || rm -rf -- *; mv {OLD}/* . && rm -rf {OLD}");
    helper.inside.quiet(&whole, &back).await?;
    start().await?;
    healthy(app, &whole, to).await?;
    done
}

#[cfg(test)]
mod live;
