//! Requests per minute per API token: the fixed one-minute window and headers that clients know. Crates such as governor count in another way (a leaking bucket),
//! which would change the X-RateLimit headers clients read.
//!
//! ponytail: Node keeps its own count for the routes it still answers, so until the port is done
//! a token that uses both gets up to twice the limit. Ends when the last /api/v1 route moves here.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::http::{HeaderMap, HeaderName, HeaderValue};

const WINDOW_MS: i64 = 60_000;

#[derive(Default)]
pub struct RateLimiter(Mutex<HashMap<String, (i64, i64)>>);

pub struct Taken {
    pub allowed: bool,
    pub headers: HeaderMap,
}

impl RateLimiter {
    /// Counts one request. A limit of 0 or less is no limit. Keys are ids of real tokens, so their number is bounded.
    pub fn take(&self, token_id: &str, limit: i64) -> Taken {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        self.take_at(token_id, limit, now)
    }

    fn take_at(&self, token_id: &str, limit: i64, now: i64) -> Taken {
        let mut headers = HeaderMap::new();
        if limit <= 0 {
            return Taken { allowed: true, headers };
        }
        let (start, count, allowed) = {
            let mut windows = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let window = windows.entry(token_id.to_owned()).or_insert((now, 0));
            if now - window.0 >= WINDOW_MS {
                *window = (now, 0);
            }
            let allowed = window.1 < limit;
            window.1 += i64::from(allowed);
            (window.0, window.1, allowed)
        };
        let ceil_secs = |ms: i64| (ms + 999) / 1000;
        let mut set = |name: &'static str, value: i64| headers.insert(HeaderName::from_static(name), HeaderValue::from(value));
        set("x-ratelimit-limit", limit);
        set("x-ratelimit-remaining", (limit - count).max(0));
        set("x-ratelimit-reset", ceil_secs(start + WINDOW_MS));
        if !allowed {
            set("retry-after", ceil_secs(start + WINDOW_MS - now).max(1));
        }
        Taken { allowed, headers }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_per_token_and_starts_again_after_a_minute() {
        let l = RateLimiter::default();
        assert!(l.take_at("a", 2, 1_000).allowed);
        assert_eq!(l.take_at("a", 2, 1_500).headers["x-ratelimit-remaining"], "0");
        let refused = l.take_at("a", 2, 31_000);
        assert!(!refused.allowed);
        assert_eq!(refused.headers["retry-after"], "30");
        assert_eq!(refused.headers["x-ratelimit-reset"], "61");
        assert!(l.take_at("b", 2, 31_000).allowed);
        assert!(l.take_at("a", 2, 61_000).allowed);
    }

    #[test]
    fn zero_is_no_limit() {
        let t = RateLimiter::default().take_at("a", 0, 0);
        assert!(t.allowed && t.headers.is_empty());
    }
}
