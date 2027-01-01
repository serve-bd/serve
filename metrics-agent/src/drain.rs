//! `serve-agent drain`, in the container of an agent that runs: what it could not send, for a dashboard that collects over
//! SSH. The two talk over a socket, one line each way.

use std::{io::Write, rc::Rc, time::Duration};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    time::timeout,
};

use crate::{Agent, MOST_KEPT};

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Ask {
    /// The run whose samples are kept already, up to `ack`.
    boot: Option<String>,
    ack: Option<u64>,
    max: Option<usize>,
}

fn read(args: &[String]) -> Ask {
    let mut ask = Ask::default();
    for pair in args.as_chunks::<2>().0 {
        match pair[0].trim_start_matches('-') {
            "boot" => ask.boot = Some(pair[1].clone()),
            "ack" => ask.ack = pair[1].parse().ok(),
            "max" => ask.max = pair[1].parse().ok(),
            _ => {}
        }
    }
    ask
}

pub async fn ask(socket: &str, args: &[String]) -> anyhow::Result<()> {
    let said = timeout(Duration::from_secs(10), async {
        let mut s = UnixStream::connect(socket).await.context("No agent runs here")?;
        let mut line = serde_json::to_vec(&read(args))?;
        line.push(b'\n');
        s.write_all(&line).await?;
        let mut said = Vec::new();
        s.read_to_end(&mut said).await?;
        anyhow::Ok(said)
    });
    let said = said.await.context("The agent did not answer in 10 seconds")??;
    Ok(std::io::stdout().write_all(&said)?)
}

/// Answers for as long as the agent runs.
pub async fn answer(agent: Rc<Agent>) {
    let socket = &agent.config.socket;
    let _ = std::fs::remove_file(socket);
    let listener = match UnixListener::bind(socket) {
        Ok(l) => l,
        Err(e) => {
            println!("serve-agent: {socket}: {e}");
            return std::future::pending().await;
        }
    };
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        // One that hangs is not waited for.
        let _ = timeout(Duration::from_secs(10), one(&agent, stream)).await;
    }
}

async fn one(agent: &Agent, stream: UnixStream) -> anyhow::Result<()> {
    let (from, mut to) = stream.into_split();
    let mut line = String::new();
    BufReader::new(from.take(4096)).read_line(&mut line).await?;
    let ask: Ask = serde_json::from_str(&line)?;
    if ask.boot.as_ref() == Some(&agent.boot)
        && let Some(seq) = ask.ack
    {
        agent.ack(seq);
    }
    let most = ask.max.filter(|m| (1..=MOST_KEPT).contains(m)).unwrap_or(240);
    to.write_all(&serde_json::to_vec(&agent.batch(most))?).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_dashboard_asks() {
        let args = ["--max", "240", "--boot", "ab", "--ack", "7"].map(str::to_owned);
        assert_eq!(read(&args), Ask { boot: Some("ab".into()), ack: Some(7), max: Some(240) });
        assert_eq!(read(&["--max".to_owned()]), Ask::default());
    }
}
