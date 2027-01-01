//! What a removal could not take with it. The removal goes on; what stays is told and written to the activity log,
//! never hidden.

use sqlx::PgPool;

use crate::common::activity::{self, Entry};

#[derive(Default)]
pub struct Leftovers(Vec<String>);

impl Leftovers {
    /// Notes what failed. `what` it was about, for the person who removes it by hand.
    pub fn note<T>(&mut self, what: impl std::fmt::Display, done: anyhow::Result<T>) {
        if let Err(e) = done {
            self.0.push(format!("{what}: {}", crate::proxy::explain(&e)));
        }
    }

    /// Writes them down. The text is the warning for whoever waits.
    pub async fn record(self, db: &PgPool, at: Entry<'_>) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        let text: String = format!("Not everything could be removed; remove these by hand: {}", self.0.join("; ")).chars().take(2000).collect();
        activity::log(db, Entry { action: "cleanup.leftover", message: text.clone(), ..at }).await;
        Some(text)
    }
}
