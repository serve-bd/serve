//! A running command, here or on another server.

use std::{process::Stdio, time::Duration};

use anyhow::{Context, bail};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy},
    process::{Child, Command},
    sync::{mpsc, oneshot},
    time::timeout,
};

pub type Reader = Box<dyn AsyncRead + Send + Unpin>;
pub type Writer = Box<dyn AsyncWrite + Send + Unpin>;

pub enum Exit {
    Local(Box<Child>),
    Remote(oneshot::Receiver<i32>),
}

/// Dropping it stops the command.
pub struct Process {
    pub stdin: Option<Writer>,
    pub stdout: Reader,
    pub stderr: Reader,
    pub exit: Exit,
    /// New sizes of its terminal: columns and rows.
    pub resize: Option<mpsc::Sender<(u16, u16)>>,
}

/// What a command reads.
#[derive(Default)]
pub enum Input {
    #[default]
    Nothing,
    Text(Vec<u8>),
    From(Reader),
}

#[derive(Default)]
pub struct Options {
    pub input: Input,
    /// Stopped after this long, with code 124.
    pub limit: Option<Duration>,
    /// Gets each line as it is written.
    pub lines: Option<mpsc::Sender<String>>,
    /// What is kept of the output, in bytes; 0 is the usual 4 MB.
    pub keep: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// Its output, or what it said when it failed.
    pub fn ok(self) -> anyhow::Result<String> {
        if self.code == 0 {
            return Ok(self.stdout);
        }
        let said = if self.stderr.trim().is_empty() { self.stdout.trim() } else { self.stderr.trim() };
        if said.is_empty() { bail!("The command ended with code {}.", self.code) } else { bail!("{said}") }
    }
}

/// Runs a program of this machine.
pub fn spawn(command: &mut Command) -> anyhow::Result<Process> {
    // Nothing Serve starts needs its own secrets.
    for name in ["DATABASE_URL", "SERVE_ENCRYPTION_KEY", "BETTER_AUTH_SECRET"] {
        command.env_remove(name);
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
    Ok(Process {
        stdin: child.stdin.take().map(|s| Box::new(s) as Writer),
        stdout: Box::new(child.stdout.take().context("it has an output")?),
        stderr: Box::new(child.stderr.take().context("it has an output")?),
        exit: Exit::Local(Box::new(child)),
        resize: None,
    })
}

impl Process {
    /// Its code, once it ended.
    pub async fn wait(&mut self) -> i32 {
        match &mut self.exit {
            Exit::Local(child) => child.wait().await.ok().and_then(|s| s.code()).unwrap_or(1),
            Exit::Remote(code) => code.await.unwrap_or(1),
        }
    }

    /// Feeds it, collects what it writes and waits for its end.
    pub async fn run(mut self, options: Options) -> Output {
        let stdin = self.stdin.take();
        let feed = async {
            let Some(mut stdin) = stdin else { return };
            // The program may end before it read everything.
            let _ = match options.input {
                Input::Nothing => Ok(0),
                Input::Text(text) => stdin.write_all(&text).await.map(|()| 0),
                Input::From(mut reader) => copy(&mut reader, &mut stdin).await,
            };
            let _ = stdin.shutdown().await;
        };
        let keep = if options.keep == 0 { 4_000_000 } else { options.keep };
        let (mut stdout, mut stderr) = (String::new(), String::new());
        let read = async {
            tokio::join!(
                feed,
                collect(&mut self.stdout, &mut stdout, keep, options.lines.as_ref()),
                collect(&mut self.stderr, &mut stderr, keep.min(1_000_000), options.lines.as_ref()),
            );
        };
        let ended = match options.limit {
            Some(limit) => timeout(limit, read).await.is_ok(),
            None => {
                read.await;
                true
            }
        };
        let code = if ended { self.wait().await } else { 124 };
        Output { code, stdout, stderr }
    }
}

/// Reads to the end. Lines go on as they are whole.
async fn collect(from: &mut Reader, into: &mut String, keep: usize, lines: Option<&mpsc::Sender<String>>) {
    let mut buffer = vec![0; 32 * 1024];
    // Bytes of a character that is not whole yet.
    let mut rest: Vec<u8> = Vec::new();
    let mut line = String::new();
    loop {
        let n = from.read(&mut buffer).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        rest.extend_from_slice(&buffer[..n]);
        let whole = match std::str::from_utf8(&rest) {
            Ok(_) => rest.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => rest.len(),
        };
        let text = String::from_utf8_lossy(&rest[..whole]).into_owned();
        rest.drain(..whole);
        if into.len() < keep {
            into.push_str(&text);
        }
        if let Some(lines) = lines {
            line.push_str(&text);
            while let Some(end) = line.find('\n') {
                let done: String = line.drain(..=end).collect();
                let _ = lines.send(done.trim_end_matches(['\n', '\r']).to_owned()).await;
            }
        }
    }
    if let Some(lines) = lines.filter(|_| !line.is_empty()) {
        let _ = lines.send(line).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Process {
        spawn(Command::new("sh").arg("-c").arg(script)).unwrap()
    }

    #[tokio::test]
    async fn commands() {
        let out = sh("cat; echo no >&2; exit 3").run(Options { input: Input::Text("ü\n".into()), ..Options::default() }).await;
        assert_eq!((out.code, out.stdout.as_str(), out.stderr.as_str()), (3, "ü\n", "no\n"));
        assert_eq!(out.ok().unwrap_err().to_string(), "no");
        let slow = sh("echo a; sleep 5").run(Options { limit: Some(Duration::from_millis(200)), ..Options::default() }).await;
        assert_eq!((slow.code, slow.stdout.as_str()), (124, "a\n"));
        let (lines, mut got) = mpsc::channel(9);
        sh("printf 'a\\r\\nb'").run(Options { lines: Some(lines), ..Options::default() }).await;
        assert_eq!((got.recv().await.as_deref(), got.recv().await.as_deref(), got.recv().await), (Some("a"), Some("b"), None));
        // One that does not read its input is no error.
        assert_eq!(sh("true").run(Options { input: Input::Text(vec![b'x'; 1 << 20]), ..Options::default() }).await.code, 0);
    }
}
