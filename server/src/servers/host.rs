//! Commands as root on the machine itself, not in a container.

use std::{collections::HashMap, time::Duration};

use bollard::models::{ContainerCreateBody, HostConfig};
use tokio::{sync::mpsc::Sender, time::timeout};

use crate::{
    docker::{self, label},
    machine::{
        Machine,
        process::{Options, Output},
        sh,
    },
};

pub const HELPER: &str = "alpine:3.22.6";
/// What a command that took too long ends with.
pub const LATE: i32 = 124;

/// On Serve's own machine through a container that shares the machine's namespaces, elsewhere over SSH.
pub async fn run(m: &Machine, script: &str, limit: Duration, lines: Option<Sender<String>>) -> anyhow::Result<Output> {
    if !m.is_local() {
        let command = if m.row.username == "root" { script.to_owned() } else { format!("sudo -n sh -c {}", sh(script)) };
        return m.run_with(&command, Options { limit: Some(limit), lines, ..Options::default() }).await;
    }
    let body = ContainerCreateBody {
        image: Some(HELPER.into()),
        cmd: Some(["nsenter", "-t", "1", "-m", "-u", "-i", "-n", "-p", "--", "sh", "-c", script].map(str::to_owned).into()),
        labels: Some(HashMap::from([(label::KIND.to_owned(), "host-command".to_owned())])),
        host_config: Some(HostConfig { privileged: Some(true), pid_mode: Some("host".into()), network_mode: Some("host".into()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let told = |line: &str| {
        if let Some(to) = &lines {
            // Of a flood of lines some can go: the whole text is kept.
            let _ = to.try_send(line.to_owned());
        }
    };
    Ok(match timeout(limit, docker::run_once(&m.docker, body, told)).await {
        Ok(done) => {
            let (code, stdout) = done?;
            Output { code: i32::try_from(code).unwrap_or(1), stdout, stderr: String::new() }
        }
        Err(_) => Output { code: LATE, ..Output::default() },
    })
}
