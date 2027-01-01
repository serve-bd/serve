//! A deployment's log: lines are written to its row in batches.

use std::{
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use regex::Regex;
use sqlx::PgPool;
use tokio::sync::mpsc;

const MOST: i32 = 4_000_000;

#[derive(Default)]
struct State {
    waiting: String,
    hidden: Vec<String>,
}

struct Inner {
    /// None: nobody reads it (a database started for something else).
    row: Option<(PgPool, String)>,
    state: Mutex<State>,
    /// Batches go in one after another.
    writing: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
pub struct Log {
    inner: Arc<Inner>,
    mark: Option<Arc<str>>,
}

impl Log {
    pub fn new(db: &PgPool, deployment_id: &str) -> Self {
        let log = Self::of(Some((db.clone(), deployment_id.to_owned())));
        let inner = Arc::downgrade(&log.inner);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(400)).await;
                let Some(inner) = inner.upgrade() else { break };
                inner.flush().await;
            }
        });
        log
    }

    pub fn nowhere() -> Self {
        Self::of(None)
    }

    fn of(row: Option<(PgPool, String)>) -> Self {
        Self { inner: Arc::new(Inner { row, state: Mutex::default(), writing: tokio::sync::Mutex::default() }), mark: None }
    }

    /// The same log with every line marked.
    pub fn marked(&self, mark: &str) -> Self {
        Self { inner: self.inner.clone(), mark: Some(mark.into()) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Hides these values in every line from now on.
    pub fn hide<'a>(&self, values: impl IntoIterator<Item = &'a String>) {
        self.state().hidden.extend(values.into_iter().filter(|v| v.chars().count() >= 4).cloned());
    }

    /// Text with every hidden value masked, for errors that go elsewhere.
    pub fn clean(&self, text: &str) -> String {
        clean(text, &self.state().hidden)
    }

    pub fn line(&self, text: impl AsRef<str>) {
        if self.inner.row.is_none() {
            return;
        }
        let mut state = self.state();
        for line in text.as_ref().split('\n') {
            let line = clean(line, &state.hidden);
            if let Some(mark) = &self.mark {
                state.waiting += &format!("[{mark}] ");
            }
            state.waiting += &line;
            state.waiting.push('\n');
        }
    }

    pub fn step(&self, title: impl AsRef<str>) {
        match &self.mark {
            Some(mark) => Self { inner: self.inner.clone(), mark: None }.line(format!("==> [{mark}] {}", title.as_ref())),
            None => self.line(format!("==> {}", title.as_ref())),
        }
    }

    /// Runs something that sends lines; each one is here before this returns.
    pub async fn lines<T, F: Future<Output = T>>(&self, work: impl FnOnce(mpsc::Sender<String>) -> F) -> T {
        let (send, mut lines) = mpsc::channel(256);
        let copy = async {
            while let Some(line) = lines.recv().await {
                self.line(line);
            }
        };
        tokio::join!(work(send), copy).0
    }

    pub async fn flush(&self) {
        self.inner.flush().await;
    }
}

impl Inner {
    async fn flush(&self) {
        let _one = self.writing.lock().await;
        let text = std::mem::take(&mut self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).waiting);
        let Some((db, id)) = self.row.as_ref().filter(|_| !text.is_empty()) else { return };
        // The end of a log that grew too long matters most.
        let done = sqlx::query("update deployment set logs = case when length(logs) > $2 then right(logs, $2 / 2) || $3 else logs || $3 end where id = $1")
            .bind(id)
            .bind(MOST)
            .bind(text.replace('\0', ""))
            .execute(db)
            .await;
        if let Err(e) = done {
            tracing::error!("The log of deployment {id} was not saved: {e}");
        }
    }
}

fn clean(text: &str, hidden: &[String]) -> String {
    static COLOR: LazyLock<Regex> = LazyLock::new(|| Regex::new("\x1b\\[[0-9;?]*[A-Za-z]").expect("the pattern is valid"));
    let mut out = COLOR.replace_all(text, "").replace('\r', "");
    for value in hidden {
        if out.contains(value.as_str()) {
            out = out.replace(value.as_str(), "********");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_values_and_colors() {
        assert_eq!(clean("\u{1b}[1;32mok\u{1b}[0m pass-word\r", &["pass-word".into()]), "ok ********");
    }
}
