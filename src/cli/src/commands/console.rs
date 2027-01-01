//! A command or a shell in a service's container (`serve exec`) and on a server (`serve ssh`).

use std::{
    io::{BufRead, BufReader, IsTerminal, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};

use anyhow::{anyhow, bail};
use base64::{Engine, prelude::BASE64_STANDARD};
use clap::Args;
use crossterm::terminal;
use reqwest::Method;
use serde_json::{Value, json};

use super::servers;
use crate::{
    api::{Ask, Client, Json, is_passing, is_status, p},
    app::{App, Kind},
    complete,
    errors::{ERROR, Exit, Result, usage},
    ui,
};

/// Run a command, or open a shell, in the service's container
///
/// Run a command in a running container of the service (the linked one, or --service), or open an interactive shell there when no command is
/// given.
///
/// A command's output streams back and serve exits with its exit code. One argument is run as a shell line ("ls | wc -l"); several are passed
/// word by word. Use -t for a program that needs a terminal (psql, top). Database containers have their client set up: psql or mysql log in.
///
/// --replica picks a replica by its number (1 is the first), --container a compose service or a container name. You need the Console
/// permission; services with host-level access are for admins of the Root organization, as in the dashboard.
#[derive(Args)]
#[command(
    override_usage = "serve exec [OPTIONS] [-- COMMAND...]",
    after_help = "Examples:\n  serve exec                         # a shell in the linked service\n  serve exec -- ls -la /app\n  serve exec \"env | sort\"\n  serve exec -s postgres -t -- psql\n  serve exec --replica 2 -- hostname\n  serve exec -s stack --container worker -- php artisan queue:restart"
)]
pub struct Exec {
    /// The command to run
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<String>,
    /// The replica to use, by its number (1 is the first)
    #[arg(long, short, value_name = "NUMBER", value_parser = clap::value_parser!(u32).range(1..))]
    replica: Option<u32>,
    /// The compose service or container name to use
    #[arg(long, short, value_name = "NAME")]
    container: Option<String>,
    /// Run the command with a terminal (for psql, top, ...)
    #[arg(long, short)]
    tty: bool,
}

/// Open a shell on a server, or run a command there
///
/// Open a root shell on a server itself, like its Terminal page in the dashboard: on the dashboard's own machine through the host, on other
/// servers over SSH as the server's user. With a command, run it there with a terminal and exit with its exit code.
///
/// The server is a name or id (see serve servers). It needs a token with the admin and Console permissions, for admins who manage the server:
/// Root admins, or admins of the organization that owns it. For a shell in a service's container, use serve exec.
#[derive(Args)]
#[command(
    override_usage = "serve ssh [OPTIONS] <SERVER> [-- COMMAND...]",
    after_help = "Examples:\n  serve ssh web-1\n  serve ssh web-1 -- df -h\n  serve ssh local \"docker ps --format '{{.Names}}'\""
)]
pub struct Ssh {
    #[arg(add = complete::for_servers())]
    server: String,
    /// The command to run
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<String>,
}

/// One word is a line for the shell as it is ("ls | wc -l"). Of several each is quoted, so that they arrive as they were typed.
fn shell_line(words: &[String]) -> String {
    if let [line] = words {
        return line.clone();
    }
    let is_plain = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    words.iter().map(|w| if is_plain(w) { w.clone() } else { format!("'{}'", w.replace('\'', r"'\''")) }).collect::<Vec<_>>().join(" ")
}

/// What ended with a code ends this command with it too.
fn end(code: i64) -> Result {
    match u8::try_from(code) {
        Ok(0) => Ok(()),
        Ok(n) => Err(Exit(n, String::new()).into()),
        Err(_) => Err(Exit(ERROR, String::new()).into()),
    }
}

impl Exec {
    pub fn run(self, app: &App) -> Result {
        let s = app.target(Kind::Any)?;
        let (line, base) = (shell_line(&self.command), format!("/services/{}", p(s.s("id"))));
        let mut body = json!({});
        for (key, value) in [("command", Some(line.clone())), ("target", self.container)] {
            if let Some(v) = value.filter(|v| !v.is_empty()) {
                body[key] = v.into();
            }
        }
        if let Some(n) = self.replica {
            body["replica"] = n.into();
        }
        if line.is_empty() || self.tty {
            if !std::io::stdin().is_terminal() {
                return Err(usage(if line.is_empty() {
                    "a shell needs a terminal. Pass a command to run instead: serve exec -- <command>"
                } else {
                    "-t needs a terminal. Leave it out to run the command without one"
                }));
            }
            return shell(app, &base, body, s.s("name"));
        }
        let api = app.api()?;
        let answer = api.checked(api.send(Method::POST, &format!("{base}/exec"), Ask { json: Some(&body), ..Ask::default() })?)?;
        end(copy_output(answer, &mut std::io::stdout().lock())?)
    }
}

impl Ssh {
    pub fn run(self, app: &App) -> Result {
        let s = servers::find(app, &self.server)?;
        let line = shell_line(&self.command);
        if line.is_empty() && !std::io::stdin().is_terminal() {
            return Err(usage(format!("a shell needs a terminal. Pass a command to run instead: serve ssh {} -- <command>", self.server)));
        }
        let body = if line.is_empty() { json!({}) } else { json!({ "command": line }) };
        shell(app, &format!("/servers/{}", p(s.s("id"))), body, s.s("name"))
    }
}

/// Copies what a command prints, without the last line: a NUL and the exit code, which is the answer.
fn copy_output(mut from: impl Read, to: &mut impl Write) -> Result<i64> {
    const MARK: &[u8] = b"\n\0";
    let (mut held, mut buf) = (Vec::new(), [0; 32 * 1024]);
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        held.extend_from_slice(&buf[..n]);
        // What is in front of the mark is output. A line end at the end may be the start of it.
        let keep = held.windows(2).rposition(|w| w == MARK).unwrap_or_else(|| held.len() - usize::from(held.ends_with(b"\n")));
        to.write_all(&held[..keep])?;
        to.flush()?;
        held.drain(..keep);
    }
    if let Some(code) = held.strip_prefix(MARK).and_then(|c| std::str::from_utf8(c).ok()?.trim().parse().ok()) {
        return Ok(code);
    }
    to.write_all(&held)?;
    bail!("the connection ended before the command finished, so its exit code is unknown")
}

/* A shell: what it prints comes as events, and what is typed goes in requests of its own */

/// A terminal that hands on each key as it is pressed, until this is dropped.
struct Raw;

impl Raw {
    fn new() -> Result<Self> {
        terminal::enable_raw_mode().map_err(|e| anyhow!("could not set up the terminal: {e}"))?;
        #[cfg(windows)]
        windows::send_codes();
        Ok(Self)
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::System::Console::{ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode};

    /// Arrow keys and the like come as the codes that a shell knows. The mode goes back with that of the terminal.
    pub fn send_codes() {
        // SAFETY: the handle is that of this process, and the mode is a number on the stack.
        unsafe {
            let (handle, mut mode) = (GetStdHandle(STD_INPUT_HANDLE), 0);
            if GetConsoleMode(handle, &mut mode) != 0 {
                SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_INPUT);
            }
        }
    }
}

/// Output for a file or a pipe: a terminal ends its lines with \r\n, and a file with \n.
struct Lines<W> {
    to: W,
    is_plain: bool,
    held: bool,
}

impl<W: Write> Lines<W> {
    fn put(&mut self, data: &[u8]) -> std::io::Result<()> {
        if self.is_plain {
            let mut out = Vec::with_capacity(data.len() + 1);
            for &b in data {
                if self.held && b != b'\n' {
                    out.push(b'\r');
                }
                self.held = b == b'\r';
                if !self.held {
                    out.push(b);
                }
            }
            self.to.write_all(&out)?;
        } else {
            self.to.write_all(data)?;
        }
        self.to.flush()
    }

    fn end(&mut self) -> std::io::Result<()> {
        if std::mem::take(&mut self.held) { self.to.write_all(b"\r").and_then(|()| self.to.flush()) } else { Ok(()) }
    }
}

fn size() -> (u16, u16) {
    terminal::size().ok().filter(|(w, h)| *w > 0 && *h > 0 && std::io::stdout().is_terminal()).unwrap_or((80, 24))
}

/// Something for the shell. It is not sent again after "too many requests": a key must not come late.
fn tell(api: &Client, path: &str, body: &Value) -> Result {
    api.call(Method::POST, path, Ask { json: Some(body), no_retry: true, ..Ask::default() }).map(drop)
}

/// Opens a shell, or a command with a terminal, and joins it to this terminal until it ends.
fn shell(app: &App, base: &str, mut body: Value, name: &str) -> Result {
    let api = app.api()?;
    let (cols, rows) = size();
    (body["cols"], body["rows"]) = (cols.into(), rows.into());
    let r = api.post(&format!("{base}/terminal"), &body)?;
    let Some(id) = r.text("id") else { bail!("the server did not open a shell. Is the dashboard up to date?") };
    let path = format!("{base}/terminal/{}", p(id));
    let is_over = Arc::new(AtomicBool::new(false));
    let mut out = Lines { to: std::io::stdout(), is_plain: !std::io::stdout().is_terminal(), held: false };
    let code = std::thread::scope(|threads| {
        let raw = if std::io::stdin().is_terminal() { Some(Raw::new()?) } else { None };
        if raw.is_some() {
            let keys = keys();
            threads.spawn(|| type_keys(api, &path, keys, &is_over));
            threads.spawn(|| follow_size(api, &path, (cols, rows), &is_over));
        }
        let code = events(api, &path, &mut out, &is_over);
        is_over.store(true, Relaxed);
        drop(raw);
        code
    });
    out.end()?;
    let _ = api.delete(&path);
    match code {
        Ok(Some(code)) => end(code),
        Ok(None) => end(-1),
        Err(e) if is_status(&e, 404) => {
            ui::info(&format!("The shell in {name} ended."));
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// What is typed, as it comes. The thread waits for the next key when all else is over, and ends with the program.
fn keys() -> mpsc::Receiver<Vec<u8>> {
    let (send, keys) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = std::io::stdin().read(&mut buf) {
            if send.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    keys
}

/// Sends what is typed. What comes within a few milliseconds goes together, so that a paste is not a request per key.
fn type_keys(api: &Client, path: &str, keys: mpsc::Receiver<Vec<u8>>, is_over: &AtomicBool) {
    let mut left = Vec::new();
    while !is_over.load(Relaxed) {
        match keys.recv_timeout(Duration::from_millis(100)) {
            Ok(k) => left.extend(k),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        while left.len() < 32 * 1024
            && let Ok(more) = keys.recv_timeout(Duration::from_millis(8))
        {
            left.extend(more);
        }
        // A letter of several bytes may have come in part.
        let whole = match std::str::from_utf8(&left) {
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            _ => left.len(),
        };
        let rest = left.split_off(whole);
        let text = String::from_utf8_lossy(&std::mem::replace(&mut left, rest)).into_owned();
        if text.is_empty() {
            continue;
        }
        let body = json!({ "type": "input", "data": text });
        if let Err(e) = tell(api, path, &body) {
            if is_status(&e, 404) {
                return;
            }
            // Once more, so that a short trouble of the network eats no keys.
            std::thread::sleep(Duration::from_millis(300));
            let _ = tell(api, path, &body);
        }
    }
}

fn follow_size(api: &Client, path: &str, mut known: (u16, u16), is_over: &AtomicBool) {
    while !is_over.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        let now = size();
        if now != known {
            known = now;
            let _ = tell(api, path, &json!({ "type": "resize", "cols": now.0, "rows": now.1 }));
        }
    }
}

/// Copies what the shell prints until it ends, and gives its exit code. After a connection that broke it goes on where it was.
fn events(api: &Client, path: &str, out: &mut Lines<impl Write>, is_over: &AtomicBool) -> Result<Option<i64>> {
    let (mut since, mut failed) = (None, 0);
    loop {
        let before = since;
        let why = match stream(api, path, out, &mut since) {
            Ok(Some(code)) => return Ok(code),
            Ok(None) => anyhow!("the output stream kept ending"),
            Err(e) if !is_passing(&e) => return Err(e),
            Err(e) => e,
        };
        failed = if since == before { failed + 1 } else { 1 };
        if failed > 5 || is_over.load(Relaxed) {
            return Err(why);
        }
        std::thread::sleep(Duration::from_millis(500 * failed));
    }
}

/// One stream of events. Nothing: it broke before the end.
fn stream(api: &Client, path: &str, out: &mut Lines<impl Write>, since: &mut Option<i64>) -> Result<Option<Option<i64>>> {
    let query: Vec<(&str, String)> = since.map(|n| ("since", n.to_string())).into_iter().collect();
    let answer = api.checked(api.send(Method::GET, path, Ask { query: &query, ..Ask::default() })?)?;
    let (mut lines, mut line) = (BufReader::new(answer), String::new());
    let (mut kind, mut data, mut id) = (String::new(), String::new(), None);
    loop {
        line.clear();
        if !lines.read_line(&mut line).is_ok_and(|n| n > 0) {
            return Ok(None);
        }
        match line.trim_end_matches(['\r', '\n']).split_once(':').map(|(k, v)| (k, v.trim())) {
            Some(("event", v)) => v.clone_into(&mut kind),
            Some(("data", v)) => data += v,
            Some(("id", v)) => id = v.parse().ok(),
            None if line.trim().is_empty() => {
                if kind == "exit" {
                    let code = serde_json::from_str::<Value>(&data).unwrap_or_default()["code"].as_i64();
                    return Ok(Some(code));
                }
                if let Ok(text) = BASE64_STANDARD.decode(&data) {
                    out.put(&text)?;
                    *since = id.or(*since);
                }
                (kind, data, id) = (String::new(), String::new(), None);
            }
            // A ping.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives its parts one by one, as a network does.
    struct Parts(Vec<&'static [u8]>);
    impl Read for Parts {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let part = self.0.remove(0);
            buf[..part.len()].copy_from_slice(part);
            Ok(part.len())
        }
    }

    #[test]
    fn takes_the_exit_code_off_the_output() {
        let run = |parts: &[&'static [u8]]| {
            let mut out = Vec::new();
            let code = copy_output(Parts(parts.to_vec()), &mut out).ok();
            (code, String::from_utf8(out).unwrap())
        };
        assert_eq!(run(&[b"hi\n\n\x000"]), (Some(0), "hi\n".into()));
        assert_eq!(run(&[b"hi", b"\n", b"\x00", b"13", b"7"]), (Some(137), "hi".into()));
        assert_eq!(run(&[b"a\n", b"b\n", b"\n\x001"]), (Some(1), "a\nb\n".into()));
        assert_eq!(run(&[b"cut off\n"]), (None, "cut off\n".into()));
        assert_eq!(run(&[b"\n\x000"]), (Some(0), String::new()));
    }

    #[test]
    fn quotes_words_but_not_a_line() {
        let line = |words: &[&str]| shell_line(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        assert_eq!(line(&["ls | wc -l"]), "ls | wc -l");
        assert_eq!(line(&["sh", "-c", "echo $HOME 'x'"]), r"sh -c 'echo $HOME '\''x'\'''");
        assert_eq!((line(&["a", ""]), line(&[])), ("a ''".into(), String::new()));
    }

    #[test]
    fn ends_lines_as_a_file_does() {
        let mut l = Lines { to: Vec::new(), is_plain: true, held: false };
        for part in [&b"a\r"[..], b"\nb\rc\r\r\n", b"\r"] {
            l.put(part).unwrap();
        }
        l.end().unwrap();
        assert_eq!(l.to, b"a\nb\rc\r\n\r");
    }
}
