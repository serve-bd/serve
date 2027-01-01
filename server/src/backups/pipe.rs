//! Files out of and into a container: a dump of a database, or a packed folder.

use std::{fmt::Write as _, path::Path, pin::Pin, sync::LazyLock, time::Duration};

use anyhow::{anyhow, bail};
use async_compression::{
    Level,
    tokio::{bufread::GzipDecoder, write::GzipEncoder},
};
use bollard::{
    Docker,
    container::LogOutput,
    exec::{CreateExecOptions, StartExecResults},
};
use futures_util::{FutureExt, StreamExt};
use regex::Regex;
use tokio::{
    fs::File,
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, BufWriter},
    select,
    time::{MissedTickBehavior, interval},
};

use super::{Journal, filter::Filter};
use crate::{
    databases::engines::sh,
    deploy::Cancel,
    docker,
    docker::exec::{self, Marked},
};

const BUFFER: usize = 256 * 1024;
/// What is kept of a command's output: a restore that tells its progress for hours must not fill the memory.
const KEPT: usize = 64 * 1024;
/// A list has to be whole.
const LISTED: usize = 64 * 1024 * 1024;
const TO_END: Duration = Duration::from_secs(60);

/// The bytes of a file, unpacked.
pub async fn reader(file: &Path, gzip: bool) -> std::io::Result<Box<dyn AsyncBufRead + Send + Unpin>> {
    let from = BufReader::with_capacity(BUFFER, File::open(file).await?);
    if !gzip {
        return Ok(Box::new(from));
    }
    let mut unpacked = GzipDecoder::new(from);
    // A file may be several packed ones, one after another.
    unpacked.multiple_members(true);
    Ok(Box::new(BufReader::with_capacity(BUFFER, unpacked)))
}

/// Goes through the lines of a file, without their ends. Lines are bytes: dumps may hold data that is no text.
pub async fn each_line(file: &Path, gzip: bool, mut line: impl FnMut(&[u8])) -> std::io::Result<()> {
    let mut from = reader(file, gzip).await?;
    let mut one = Vec::new();
    while from.read_until(b'\n', &mut one).await? > 0 {
        line(bare(&one));
        one.clear();
    }
    Ok(())
}

fn bare(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// What a command reads.
pub enum Input<'a> {
    Nothing,
    Text(&'a str),
    File { path: &'a Path, gzip: bool, filter: Option<Filter> },
}

/// Errors are for people: the file could not be read to its end, or the container was gone.
async fn pump(input: Input<'_>, to: Pin<Box<dyn AsyncWrite + Send>>) -> Result<(), String> {
    let mut to = BufWriter::with_capacity(BUFFER, to);
    let gone = |_| "The connection to the container broke.".to_owned();
    let sent = async {
        match input {
            Input::Nothing => {}
            Input::Text(t) => to.write_all(t.as_bytes()).await.map_err(gone)?,
            Input::File { path, gzip, mut filter } => {
                let unread = |e: std::io::Error| format!("Reading the file failed: {e}");
                let mut from = reader(path, gzip).await.map_err(unread)?;
                let mut line = Vec::new();
                loop {
                    let Some(filter) = &mut filter else {
                        let part = from.fill_buf().await.map_err(unread)?;
                        if part.is_empty() {
                            break;
                        }
                        to.write_all(part).await.map_err(gone)?;
                        let n = part.len();
                        from.consume(n);
                        continue;
                    };
                    line.clear();
                    if from.read_until(b'\n', &mut line).await.map_err(unread)? == 0 {
                        break;
                    }
                    for mut out in filter.line(bare(&line)) {
                        out.push(b'\n');
                        to.write_all(&out).await.map_err(gone)?;
                    }
                }
            }
        }
        to.flush().await.map_err(gone)
    }
    .await;
    let _ = to.shutdown().await;
    sent
}

#[derive(Clone)]
pub struct Inside {
    pub docker: Docker,
    pub container: String,
    /// Never shown in what a command says.
    pub secrets: Vec<String>,
}

#[derive(Default)]
pub struct Saving {
    /// Packs it on its way: some images have no gzip.
    pub gzip: bool,
    /// Stopped after this long.
    pub minutes: Option<i64>,
    /// Lets everything else on the server go first.
    pub low: bool,
}

impl Inside {
    fn mask(&self, text: &str) -> String {
        self.secrets.iter().filter(|s| !s.is_empty()).fold(text.to_owned(), |t, s| t.replace(s.as_str(), "***"))
    }

    /// Saves what a command writes. Returns the size of the file.
    pub async fn save(&self, cancel: &Cancel, command: &str, file: &Path, how: Saving) -> anyhow::Result<u64> {
        let marked = Marked::new(&self.docker, &self.container);
        // A priority, no limit: Docker has none for one command. Images without `nice` run it as usual.
        let command =
            if how.low { format!("if command -v nice >/dev/null 2>&1; then exec nice -n 19 sh -c {0}; else exec sh -c {0}; fi", sh(command)) } else { command.to_owned() };
        let options = CreateExecOptions {
            cmd: Some(["sh", "-c", &command].map(str::to_owned).into()),
            env: Some(vec![marked.mark.clone()]),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            ..CreateExecOptions::default()
        };
        let id = self.docker.create_exec(&self.container, options).await.map_err(|e| anyhow!(docker::reason(&e)))?.id;
        let StartExecResults::Attached { mut output, .. } = self.docker.start_exec(&id, None).await? else { bail!("The command did not start.") };
        let to = BufWriter::with_capacity(BUFFER, File::create(file).await?);
        let mut to: Pin<Box<dyn AsyncWrite + Send>> = if how.gzip { Box::pin(GzipEncoder::with_quality(to, Level::Precise(6))) } else { Box::pin(to) };
        let work = async {
            let mut said = Vec::new();
            while let Some(part) = output.next().await {
                match part? {
                    LogOutput::StdErr { message } => {
                        said.extend_from_slice(&message);
                        said.drain(..said.len().saturating_sub(KEPT));
                    }
                    part => to.write_all(&part.into_bytes()).await?,
                }
            }
            to.shutdown().await?;
            anyhow::Ok((exec::code(&self.docker, &id, TO_END).await?, String::from_utf8_lossy(&said).into_owned()))
        };
        let limit = async {
            match how.minutes.filter(|m| *m > 0) {
                Some(m) => tokio::time::sleep(Duration::from_secs(m.unsigned_abs() * 60)).await,
                None => std::future::pending().await,
            }
        };
        let done = select! {
            done = cancel.or(work) => done,
            () = limit => Err(anyhow!("The backup took longer than {} minutes and was stopped.", how.minutes.unwrap_or(0))),
        };
        let (code, said) = match done {
            Ok(done) => done,
            Err(e) => {
                marked.stop().await;
                return Err(e);
            }
        };
        let said = self.mask(said.trim());
        let why = |other: String| if said.is_empty() { other } else { said.clone() };
        match code {
            Some(0) => {}
            Some(code) => bail!(why(format!("Backup command exited with {code}"))),
            None => {
                marked.stop().await;
                bail!(why("The backup command did not finish".into()));
            }
        }
        let mut marked = marked;
        marked.over = true;
        let size = tokio::fs::metadata(file).await?.len();
        if size == 0 {
            bail!(why("Backup produced an empty file".into()));
        }
        Ok(size)
    }

    /// Runs a command that reads something: what it said. `log` gets it as it comes, about once a second.
    pub async fn feed(&self, cancel: &Cancel, command: &str, input: Input<'_>, log: Option<&Journal>) -> anyhow::Result<String> {
        self.run(cancel, command, input, false, log).await
    }

    /// What a command says of a file. It may stop reading early.
    pub async fn list(&self, cancel: &Cancel, command: &str, input: Input<'_>) -> anyhow::Result<String> {
        self.run(cancel, command, input, true, None).await
    }

    async fn run(&self, cancel: &Cancel, command: &str, input: Input<'_>, partial: bool, log: Option<&Journal>) -> anyhow::Result<String> {
        cancel.check()?;
        let mut marked = Marked::new(&self.docker, &self.container);
        let key = marked.mark.split_once('=').map_or("", |(_, k)| k).to_owned();
        // Docker keeps the connection open for up to a minute when a command stops before it read everything. So
        // the command says itself that it is done, and with which code. Errors go the same way as the output:
        // on their own they could come after that line.
        let options = CreateExecOptions {
            cmd: Some(vec!["sh".into(), "-c".into(), format!("exec 2>&1\n(\n{command}\n)\nc=$?; printf '\\n%s\\n' \"$SERVE_EXEC:$c\"; exit $c")]),
            env: Some(vec![marked.mark.clone()]),
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            ..CreateExecOptions::default()
        };
        let id = self.docker.create_exec(&self.container, options).await.map_err(|e| anyhow!(docker::reason(&e)))?.id;
        let StartExecResults::Attached { mut output, input: to } = self.docker.start_exec(&id, None).await? else { bail!("The command did not start.") };
        let ended = Regex::new(&format!(r"\n?{key}:(\d+)\n")).expect("the pattern is valid");
        let work = async {
            let mut pump = Box::pin(pump(input, to));
            let mut pumped = None;
            let (mut kept, mut open) = (Vec::new(), Vec::new());
            let mut tick = interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let code = loop {
                select! {
                    done = &mut pump, if pumped.is_none() => pumped = Some(done),
                    part = output.next() => {
                        let Some(part) = part else { break None };
                        let part = part?.into_bytes();
                        kept.extend_from_slice(&part);
                        kept.drain(..kept.len().saturating_sub(if partial { LISTED } else { KEPT }));
                        if log.is_some() {
                            open.extend_from_slice(&part);
                        }
                        let code = ended.captures(&String::from_utf8_lossy(&kept[kept.len().saturating_sub(part.len() + 64)..])).and_then(|c| c[1].parse::<i64>().ok());
                        // One that ended well has its input to read to the end: a broken file fails the restore.
                        if code.is_some_and(|c| c != 0 || partial || pumped.is_some()) {
                            break code;
                        }
                    }
                    _ = tick.tick() => {
                        if let (Some(log), Some(end)) = (log, open.iter().rposition(|b| *b == b'\n')) {
                            let lines: Vec<u8> = open.drain(..=end).collect();
                            self.tell(log, &ended, &lines).await;
                        }
                    }
                }
            };
            if let Some(log) = log {
                self.tell(log, &ended, &open).await;
            }
            let pumped = pumped.or_else(|| pump.now_or_never());
            let kept = String::from_utf8_lossy(&kept).into_owned();
            let code = match code.or_else(|| ended.captures(&kept).and_then(|c| c[1].parse().ok())) {
                None => exec::code(&self.docker, &id, TO_END).await?,
                code => code,
            };
            anyhow::Ok((code, pumped, kept))
        };
        let (code, pumped, kept) = match cancel.or(work).await {
            Ok(done) => done,
            Err(e) => {
                marked.stop().await;
                return Err(e);
            }
        };
        marked.over = code.is_some();
        let text = self.mask(&ended.replace_all(&kept, "")).trim().to_owned();
        let end = |t: &str| t.chars().rev().take(1500).collect::<Vec<_>>().into_iter().rev().collect::<String>();
        // What went to the log already is not said again: the reason, or the last line.
        let said = if log.is_some() { reason(&text).unwrap_or_else(|| text.lines().last().unwrap_or_default().to_owned()) } else { end(&text) };
        match code {
            Some(0) => {}
            Some(code) if said.is_empty() => bail!("Command exited with {code}"),
            Some(_) => bail!(said),
            None if text.is_empty() => bail!("The command did not finish"),
            None => bail!(end(&text)),
        }
        match pumped {
            Some(Err(why)) if !partial => bail!(why),
            _ => Ok(text),
        }
    }

    /// The same for a command that reads nothing.
    pub async fn quiet(&self, cancel: &Cancel, command: &str) -> anyhow::Result<String> {
        self.feed(cancel, command, Input::Nothing, None).await
    }

    async fn tell(&self, log: &Journal, ended: &Regex, lines: &[u8]) {
        let text = String::from_utf8_lossy(lines);
        let text = ended.replace_all(&text, "\n");
        let useful = |l: &&str| !l.trim().is_empty() && !l.contains("Using a password on the command line interface can be insecure");
        let text = self.mask(text.lines().filter(useful).collect::<Vec<_>>().join("\n").trim());
        if !text.is_empty() {
            log.line(&text).await;
        }
    }
}

/// The database's own reason in what a restore said: its ERROR line with the detail, without the hints after it.
fn reason(text: &str) -> Option<String> {
    static SQL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^A-Z]*((ERROR|FATAL)\b|Code: \d+\. DB::Exception:)").expect("the pattern is valid"));
    static MONGO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\S+\tFailed: ").expect("the pattern is valid"));
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.? Expected one of:.*$").expect("the pattern is valid"));
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let at = lines.iter().rposition(|l| SQL.is_match(l) || MONGO.is_match(l))?;
    let mut out = if MONGO.is_match(lines[at]) { lines[at].split_once('\t').map_or(lines[at], |(_, r)| r).to_owned() } else { lines[at].to_owned() };
    if let Some(detail) = lines.get(at + 1).filter(|l| l.contains("DETAIL")) {
        let _ = write!(out, " {detail}");
    }
    Some(TOKENS.replace(&out, ".").into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons() {
        let pg = "CREATE\npsql:<stdin>:3: ERROR:  duplicate key\nDETAIL:  Key (id)=(1)\nHINT: x\n";
        assert_eq!(reason(pg).unwrap(), "psql:<stdin>:3: ERROR:  duplicate key DETAIL:  Key (id)=(1)");
        assert_eq!(reason("2026-01-01T00:00\tFailed: no space\n2026\t3 documents restored").unwrap(), "Failed: no space");
        assert_eq!(reason("Code: 62. DB::Exception: Syntax error. Expected one of: a, b").unwrap(), "Code: 62. DB::Exception: Syntax error.");
        assert_eq!(reason("fine"), None);
    }
}
