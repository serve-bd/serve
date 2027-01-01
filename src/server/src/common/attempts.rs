//! Slows down guessing: counts tries per key in memory, as the dashboard is one process.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Attempts(Mutex<HashMap<String, Vec<Instant>>>);

impl Attempts {
    /// Counts a try; true once more than `max` fall within the window.
    pub fn too_many(&self, key: String, max: usize, window: Duration) -> bool {
        let now = Instant::now();
        let mut all = self.0.lock().expect("nothing panics while it is held");
        if all.len() > 10_000 {
            all.retain(|_, tries| tries.last().is_some_and(|t| now - *t < Duration::from_secs(3600)));
        }
        let tries = all.entry(key).or_default();
        tries.retain(|t| now - *t < window);
        // More are not kept: someone who sends thousands does not fill the memory.
        if tries.len() <= max {
            tries.push(now);
        }
        tries.len() > max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lets_a_few_through() {
        let a = Attempts::default();
        let tries: Vec<bool> = (0..4).map(|_| a.too_many("x".into(), 2, Duration::from_secs(60))).collect();
        assert_eq!(tries, [false, false, true, true]);
        assert!(!a.too_many("y".into(), 2, Duration::from_secs(60)));
    }
}
