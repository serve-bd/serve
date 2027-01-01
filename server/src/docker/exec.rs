//! Commands in running containers.

use std::time::Duration;

use anyhow::bail;
use bollard::{
    Docker,
    exec::{CreateExecOptions, StartExecResults},
};
use futures_util::StreamExt;
use tokio::{io::AsyncWriteExt, sync::mpsc, time::timeout};

use crate::docker;

#[derive(Default)]
pub struct How<'a> {
    /// Stopped after this long, with code 124. None: 10 minutes.
    pub limit: Option<Duration>,
    pub user: Option<&'a str>,
    pub env: Vec<String>,
    /// Gets each line as it is written.
    pub lines: Option<mpsc::Sender<String>>,
    /// Gets the output as it is written.
    pub parts: Option<mpsc::Sender<Vec<u8>>>,
    /// The command goes in on standard input: Linux takes at most 128 KB for one argument.
    pub long: bool,
    /// What is kept of the output; 0 is the usual 256 KB.
    pub keep: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: i64,
    pub text: String,
    pub timed_out: bool,
}

/// Kills what a command started when it is dropped: Docker has no call for it, and a command nobody waits for
/// any more would keep its locks and its load.
pub struct Marked {
    docker: Docker,
    container: String,
    /// In the environment of all it starts.
    pub mark: String,
    /// It ended on its own.
    pub over: bool,
}

impl Marked {
    pub fn new(docker: &Docker, container: &str) -> Self {
        Self { docker: docker.clone(), container: container.to_owned(), mark: format!("SERVE_EXEC={}", hex::encode(rand::random::<[u8; 8]>())), over: false }
    }

    /// Kills it and waits for that.
    pub async fn stop(mut self) {
        self.over = true;
        Self::kill(self.docker.clone(), self.container.clone(), self.mark.clone()).await;
    }

    async fn kill(docker: Docker, container: String, mark: String) {
        // Its own environment does not hold the mark, so it does not find itself.
        let script = format!("for p in /proc/[0-9]*; do grep -qs '{mark}' \"$p/environ\" && kill -9 \"${{p#/proc/}}\" 2>/dev/null; done; exit 0");
        let _ = timeout(Duration::from_secs(10), docker::exec(&docker, &container, &["sh", "-c", &script], &[])).await;
    }
}

impl Drop for Marked {
    fn drop(&mut self) {
        if !self.over {
            tokio::spawn(Self::kill(self.docker.clone(), std::mem::take(&mut self.container), std::mem::take(&mut self.mark)));
        }
    }
}

/// The code a command ended with, once its output ended: Docker may call it running for a moment after.
/// None: it did not end in that time.
pub async fn code(docker: &Docker, exec: &str, most: Duration) -> anyhow::Result<Option<i64>> {
    let end = tokio::time::Instant::now() + most;
    loop {
        let state = docker.inspect_exec(exec).await?;
        if state.running != Some(true) {
            // A connection that broke leaves it unknown, which is no success.
            return Ok(Some(state.exit_code.unwrap_or(1)));
        }
        if tokio::time::Instant::now() > end {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Runs `sh -c command` in a container.
pub async fn run_with(docker: &Docker, container: &str, command: &str, how: How<'_>) -> anyhow::Result<Output> {
    // It is saved to a file first, so what it runs reads an empty input, not the rest of the script.
    const FROM_INPUT: &str = r#"f="$(mktemp)" || exit 125; cat > "$f" || { rm -f "$f"; exit 125; }; exec 3< "$f"; rm -f "$f"; exec sh /proc/self/fd/3 < /dev/null"#;
    let mut marked = Marked::new(docker, container);
    let mut env = vec!["TERM=dumb".to_owned(), marked.mark.clone()];
    env.extend(how.env);
    let options = CreateExecOptions {
        cmd: Some(["sh", "-c", if how.long { FROM_INPUT } else { command }].map(str::to_owned).into()),
        env: Some(env),
        user: how.user.map(str::to_owned),
        attach_stdin: Some(how.long),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        ..CreateExecOptions::default()
    };
    let id = docker.create_exec(container, options).await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))?.id;
    let started = docker.start_exec(&id, None).await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))?;
    let StartExecResults::Attached { mut output, mut input } = started else { bail!("The command did not start.") };
    let keep = if how.keep == 0 { 256_000 } else { how.keep };
    let (mut text, mut open) = (Vec::new(), Vec::new());
    let mut cut = false;
    let read = async {
        if how.long {
            input.write_all(command.as_bytes()).await?;
            input.shutdown().await?;
        }
        while let Some(part) = output.next().await {
            let part = part?.into_bytes();
            if text.len() < keep {
                text.extend_from_slice(&part);
            } else {
                cut = true;
            }
            if let Some(parts) = &how.parts {
                // Nobody reads any more: the command is stopped.
                anyhow::ensure!(parts.send(part.to_vec()).await.is_ok(), "Nobody waits for the output any more.");
            }
            let Some(lines) = &how.lines else { continue };
            open.extend_from_slice(&part);
            while let Some(end) = open.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = open.drain(..=end).collect();
                let _ = lines.send(String::from_utf8_lossy(&line).trim_end().to_owned()).await;
            }
        }
        if let Some(lines) = how.lines.as_ref().filter(|_| !open.is_empty()) {
            let _ = lines.send(String::from_utf8_lossy(&open).trim_end().to_owned()).await;
        }
        anyhow::Ok(())
    };
    let timed_out = match timeout(how.limit.unwrap_or(Duration::from_secs(600)), read).await {
        Ok(done) => {
            done?;
            false
        }
        Err(_) => true,
    };
    let mut text = String::from_utf8_lossy(&text).into_owned();
    if cut {
        text += "\n… output truncated";
    }
    if timed_out {
        marked.stop().await;
        return Ok(Output { code: 124, text, timed_out });
    }
    let code = code(docker, &id, Duration::from_secs(3)).await?;
    marked.over = code.is_some();
    Ok(Output { code: code.unwrap_or(1), text, timed_out })
}

/// The same with its lines, for its code.
pub async fn run(docker: &Docker, container: &str, command: &str, lines: Option<mpsc::Sender<String>>) -> anyhow::Result<i64> {
    // The caller has a limit of its own.
    let how = How { lines, limit: Some(Duration::from_secs(24 * 3600)), ..How::default() };
    Ok(run_with(docker, container, command, how).await?.code)
}
