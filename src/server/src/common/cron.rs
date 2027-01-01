//! When a schedule fires.

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use croner::Cron;

/// The moment a schedule fired in the last minute, unless `last` is that moment or a later one. A schedule that
/// cannot be read never fires.
pub fn due(cron: &str, zone: &str, now: DateTime<Utc>, last: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    let (cron, zone) = (cron.parse::<Cron>().ok()?, zone.parse::<Tz>().unwrap_or(Tz::UTC));
    // From a minute ago on: it can fire once a second with six fields, and the last one counts.
    let at = cron.iter_from(now.with_timezone(&zone) - TimeDelta::seconds(59), croner::Direction::Forward).take_while(|t| *t <= now).last()?.with_timezone(&Utc);
    Some(at).filter(|at| last.is_none_or(|l| l < *at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_once() {
        let at = |t: &str| t.parse::<DateTime<Utc>>().unwrap();
        let three = at("2026-07-01T03:00:00Z");
        assert_eq!(due("0 3 * * *", "UTC", at("2026-07-01T03:00:30Z"), None), Some(three));
        assert_eq!(due("0 3 * * *", "UTC", at("2026-07-01T03:00:59Z"), None), Some(three));
        assert_eq!(due("0 3 * * *", "UTC", at("2026-07-01T03:01:00Z"), None), None);
        assert_eq!(due("0 3 * * *", "UTC", at("2026-07-01T03:00:30Z"), Some(three)), None);
        assert_eq!(due("0 5 * * *", "Europe/Berlin", at("2026-07-01T03:00:01Z"), None), Some(three));
        assert_eq!(due("*/10 * * * * *", "UTC", at("2026-07-01T03:00:25Z"), None), Some(at("2026-07-01T03:00:20Z")));
        assert_eq!(due("nope", "UTC", three, None), None);
    }
}
