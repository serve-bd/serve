//! What a person sees. Messages and progress go to stderr and data to stdout. Colours and animations are only for a
//! terminal, and never with NO_COLOR.

use std::{
    io::{self, IsTerminal, Read, Write},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use chrono::{DateTime, Local, Utc};
use inquire::InquireError;

use crate::{
    errors::{Cancelled, NotInteractive, Result},
    text::{Cleaner, clean_line},
};

static IS_SILENT: AtomicBool = AtomicBool::new(false);
static NO_COLOR: AtomicBool = AtomicBool::new(false);
static ERR_TTY: LazyLock<bool> = LazyLock::new(|| io::stderr().is_terminal());
static OUT_TTY: LazyLock<bool> = LazyLock::new(|| io::stdout().is_terminal());

/// Nothing is said on stderr and nobody is asked: a shell wants words to fill in, and nothing else.
pub fn silence() {
    IS_SILENT.store(true, Relaxed);
}

pub fn disable_color() {
    NO_COLOR.store(true, Relaxed);
}

fn is_plain() -> bool {
    static ENV: LazyLock<bool> = LazyLock::new(|| std::env::var("NO_COLOR").is_ok_and(|v| !v.is_empty()) || std::env::var("TERM").is_ok_and(|t| t == "dumb"));
    NO_COLOR.load(Relaxed) || *ENV
}

/// Whether someone can be asked: prompts, spinners and progress bars are only for a terminal.
pub fn is_interactive() -> bool {
    !IS_SILENT.load(Relaxed) && *ERR_TTY && io::stdin().is_terminal()
}

pub fn err_is_terminal() -> bool {
    *ERR_TTY
}

/// Whether stdout shows colours.
pub fn has_color() -> bool {
    *OUT_TTY && !is_plain()
}

fn paint(on: bool, code: &str, text: &str) -> String {
    if on && !text.is_empty() { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_owned() }
}

fn has_err_color() -> bool {
    *ERR_TTY && !is_plain()
}

fn err(code: &str, text: &str) -> String {
    paint(has_err_color(), code, text)
}

/* For messages */

pub fn bold(s: &str) -> String {
    err("1", s)
}
pub fn dim(s: &str) -> String {
    err("2", s)
}
pub fn green(s: &str) -> String {
    err("32", s)
}
pub fn red(s: &str) -> String {
    err("31", s)
}
pub fn yellow(s: &str) -> String {
    err("33", s)
}
pub fn cyan(s: &str) -> String {
    err("36", s)
}

/* For data */

pub fn out_bold(s: &str) -> String {
    paint(has_color(), "1", s)
}
pub fn out_dim(s: &str) -> String {
    paint(has_color(), "2", s)
}

/// The status of a service or a deployment in its colour.
pub fn status(s: &str) -> String {
    let code = match s {
        "running" | "success" | "ready" => "32",
        "failed" | "crashed" | "unreachable" | "error" => "31",
        "building" | "deploying" | "queued" | "waiting" | "restarting" => "33",
        "cancelled" | "superseded" | "stopped" | "idle" => "2",
        _ => return s.to_owned(),
    };
    paint(has_color(), code, s)
}

/// A line on stderr as it is. A closed pipe is nobody's problem.
/// Names and errors come from a server, so they are cleaned. So are the cells of tables.
pub fn line(s: &str) {
    if IS_SILENT.load(Relaxed) {
        return;
    }
    let _ = writeln!(io::stderr(), "{}", Cleaner::new(has_err_color()).clean(s));
}
pub fn info(s: &str) {
    line(s);
}
pub fn success(s: &str) {
    line(&format!("{} {s}", green("✓")));
}
pub fn warn(s: &str) {
    line(&format!("{} {s}", yellow("!")));
}
pub fn error(s: &str) {
    line(&format!("{} {s}", red("Error:")));
}

/// A line of data on stdout. When nobody reads it any more (`serve logs | head`) the program ends.
pub fn out(s: &str) {
    // A terminal must not do what is in someone's data. A file and a pipe get all of it.
    if *OUT_TTY { out_raw(&format!("{}\n", Cleaner::new(has_color()).clean(s))) } else { out_raw(&format!("{s}\n")) }
}
pub fn out_raw(s: &str) {
    let mut o = io::stdout().lock();
    if o.write_all(s.as_bytes()).and_then(|()| o.flush()).is_err() {
        std::process::exit(0);
    }
}

pub fn json(v: &serde_json::Value) -> Result {
    out(&serde_json::to_string_pretty(v)?);
    Ok(())
}

/// How wide a text is on a terminal, without its colours.
fn width(s: &str) -> usize {
    let mut n = 0;
    let mut in_code = false;
    for c in s.chars() {
        match c {
            '\x1b' => in_code = true,
            'm' if in_code => in_code = false,
            _ if in_code => {}
            _ => n += 1,
        }
    }
    n
}

/// Columns two spaces apart. The last one is not filled up.
fn columns(rows: &[Vec<String>]) {
    let count = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..count).map(|i| rows.iter().filter(|r| r.len() > i + 1).map(|r| width(&r[i])).max().unwrap_or(0)).collect();
    let mut text = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            text += &clean_line(cell, has_color());
            if i + 1 < row.len() {
                text += &" ".repeat(widths[i] - width(cell) + 2);
            }
        }
        text.push('\n');
    }
    out_raw(&text);
}

pub fn table(headers: &[&str], rows: Vec<Vec<String>>) {
    let mut all = vec![headers.iter().map(|h| out_bold(h)).collect()];
    all.extend(rows);
    columns(&all);
}

/// Lines of "label  value". One without a value is left out.
pub fn pairs<'a>(all: impl IntoIterator<Item = (&'a str, String)>) {
    columns(&all.into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| vec![out_dim(k), v]).collect::<Vec<_>>());
}

/// A size, like 1.2 MB.
pub fn bytes(n: i64) -> String {
    if n < 1000 {
        return format!("{n} B");
    }
    let (mut value, mut unit) = (n as f64 / 1000.0, 0);
    while value >= 1000.0 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}B", ["k", "M", "G", "T", "P", "E"][unit])
}

pub fn time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|t| t.to_utc())
}

/// A time as "5m ago".
pub fn ago(text: &str) -> String {
    let Some(t) = time(text) else { return text.to_owned() };
    let minutes = (Utc::now() - t).num_minutes();
    match minutes {
        ..1 => "just now".into(),
        1..60 => format!("{minutes}m ago"),
        60..1440 => format!("{}h ago", minutes / 60),
        1440..43200 => format!("{}d ago", minutes / 1440),
        _ => t.with_timezone(&Local).format("%Y-%m-%d").to_string(),
    }
}

/// How long something took, like 1m12s.
pub fn duration(d: Duration) -> String {
    let s = (d.as_secs_f64()).round() as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    match (h, m, s) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m{s}s"),
        (h, m, 0) => format!("{h}h{m}m"),
        (h, m, s) => format!("{h}h{m}m{s}s"),
    }
}

/* Waiting */

/// A message with a turning wheel, on a terminal. It goes when it is dropped.
pub struct Spinner(Option<(Arc<(AtomicBool, Mutex<String>)>, JoinHandle<()>)>);

impl Spinner {
    pub fn new(text: &str) -> Self {
        if !*ERR_TTY {
            return Self(None);
        }
        let state = Arc::new((AtomicBool::new(false), Mutex::new(text.to_owned())));
        let shared = state.clone();
        Self(Some((
            state,
            std::thread::spawn(move || {
                for frame in "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏".chars().cycle() {
                    if shared.0.load(Relaxed) {
                        break;
                    }
                    let _ = write!(io::stderr(), "\r\x1b[K{} {}", cyan(&frame.to_string()), shared.1.lock().map_or_else(|_| String::new(), |t| t.clone()));
                    std::thread::sleep(Duration::from_millis(80));
                }
                let _ = write!(io::stderr(), "\r\x1b[K");
            }),
        )))
    }

    pub fn say(&self, text: &str) {
        if let Some((state, _)) = &self.0
            && let Ok(mut t) = state.1.lock()
        {
            text.clone_into(&mut t);
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        if let Some((state, thread)) = self.0.take() {
            state.0.store(true, Relaxed);
            let _ = thread.join();
        }
    }
}

/// A bar of how much is done, on a terminal. It can be given to each of several readers.
#[derive(Clone)]
pub struct Progress(Arc<Mutex<Bar>>);

struct Bar {
    label: String,
    total: i64,
    done: i64,
    start: Instant,
    drawn: Option<Instant>,
}

impl Progress {
    pub fn new(label: &str, total: i64) -> Self {
        Self(Arc::new(Mutex::new(Bar { label: label.into(), total, done: 0, start: Instant::now(), drawn: None })))
    }

    pub fn add(&self, n: usize) {
        let Ok(mut b) = self.0.lock() else { return };
        b.done += i64::try_from(n).unwrap_or(0);
        if *ERR_TTY && b.drawn.is_none_or(|t| t.elapsed() > Duration::from_millis(100)) {
            b.drawn = Some(Instant::now());
            b.draw();
        }
    }

    pub fn done(&self) -> i64 {
        self.0.lock().map_or(0, |b| b.done)
    }

    pub fn wrap<R: Read>(&self, inner: R) -> Counted<R> {
        Counted { inner, bar: self.clone() }
    }

    /// Takes the bar away.
    pub fn end(&self) {
        if *ERR_TTY {
            let _ = write!(io::stderr(), "\r\x1b[K");
        }
    }
}

impl Bar {
    fn draw(&self) {
        const WIDTH: usize = 28;
        let seconds = self.start.elapsed().as_secs_f64();
        let rate = if seconds > 0.3 { format!("  {}/s", bytes((self.done as f64 / seconds) as i64)) } else { String::new() };
        // A download does not always say how much there is.
        if self.total <= 0 {
            let _ = write!(io::stderr(), "\r\x1b[K{} {}{rate}", self.label, bytes(self.done));
            return;
        }
        let part = (self.done as f64 / self.total as f64).min(1.0);
        let full = (part * WIDTH as f64) as usize;
        let bar = green(&"█".repeat(full)) + &dim(&"░".repeat(WIDTH - full));
        let _ = write!(io::stderr(), "\r\x1b[K{} {bar} {:3.0}%  {} / {}{rate}", self.label, part * 100.0, bytes(self.done), bytes(self.total));
    }
}

/// A reader that tells a bar how much was read.
pub struct Counted<R> {
    inner: R,
    bar: Progress,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bar.add(n);
        Ok(n)
    }
}

/* Questions. They are on stderr, so that stdout has only data */

fn asked<T>(r: std::result::Result<T, InquireError>) -> Result<T> {
    r.map_err(|e| match e {
        InquireError::OperationCanceled | InquireError::OperationInterrupted => Cancelled.into(),
        InquireError::NotTTY => NotInteractive.into(),
        other => other.into(),
    })
}

fn can_ask() -> Result {
    if is_interactive() { Ok(()) } else { Err(NotInteractive.into()) }
}

/// One of the options: its value.
pub fn select<T>(title: &str, options: Vec<(String, T)>) -> Result<T> {
    can_ask()?;
    let (labels, mut values): (Vec<String>, Vec<Option<T>>) = options.into_iter().map(|(l, v)| (l, Some(v))).unzip();
    let picked = asked(inquire::Select::new(title, labels).with_page_size(12).raw_prompt())?;
    values[picked.index].take().ok_or_else(|| Cancelled.into())
}

pub fn input(title: &str, placeholder: &str, value: &str) -> Result<String> {
    can_ask()?;
    let mut ask = inquire::Text::new(title).with_initial_value(value);
    if !placeholder.is_empty() {
        ask = ask.with_placeholder(placeholder);
    }
    Ok(asked(ask.prompt())?.trim().to_owned())
}

pub fn password(title: &str) -> Result<String> {
    can_ask()?;
    Ok(asked(inquire::Password::new(title).without_confirmation().with_display_mode(inquire::PasswordDisplayMode::Masked).prompt())?.trim().to_owned())
}

pub fn confirm(title: &str, default: bool) -> Result<bool> {
    can_ask()?;
    asked(inquire::Confirm::new(title).with_default(default).prompt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_sizes_and_times() {
        assert_eq!([0, 999, 1000, 1_250_000, 3_000_000_000].map(bytes), ["0 B", "999 B", "1.0 kB", "1.2 MB", "3.0 GB"]);
        assert_eq!([5, 60, 72, 3600, 3661].map(|s| duration(Duration::from_secs(s))), ["5s", "1m", "1m12s", "1h0m", "1h1m1s"]);
        let before = |minutes| ago(&(Utc::now() - chrono::TimeDelta::minutes(minutes)).to_rfc3339());
        assert_eq!([0, 5, 130, 3000].map(before), ["just now", "5m ago", "2h ago", "2d ago"]);
        assert_eq!(ago("soon"), "soon");
        assert_eq!(width("\x1b[1mName\x1b[0m ✓"), 6);
    }
}
