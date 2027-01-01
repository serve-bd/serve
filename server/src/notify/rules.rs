//! Which channel gets an event, and when.

use chrono::{DateTime, TimeDelta, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use super::{Channel, payloads::Message};

/// The channel follows the event, and it happened within its scope.
pub fn wants(channel: &Channel, m: &Message) -> bool {
    channel.events.contains(&m.event) && in_scope(channel.scope.as_ref(), m)
}

fn in_scope(scope: Option<&Value>, m: &Message) -> bool {
    let Some(scope) = scope.filter(|s| !s.is_null()) else { return true };
    let ids = |key: &str| scope[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(project) = &m.project else { return scope["includeGlobal"] == true };
    let lists = [("projectIds", Some(project)), ("environmentIds", m.environment.as_ref()), ("serviceIds", m.service.as_ref())];
    lists.iter().all(|(key, _)| ids(key).is_empty()) || lists.iter().any(|(key, about)| about.is_some_and(|a| ids(key).iter().any(|id| *id == *a.id)))
}

/// Minutes after midnight of a time like 22:00.
pub fn minutes(time: &str) -> Option<u32> {
    let (h, m) = time.split_once(':')?;
    let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Whether now is within the quiet hours. They may cross midnight.
pub fn is_quiet(q: Option<&Value>, now: DateTime<Utc>) -> bool {
    let Some(q) = q.filter(|q| q["enabled"] == true) else { return false };
    let at = |key: &str| q[key].as_str().and_then(minutes);
    let (Some(start), Some(end)) = (at("start"), at("end")) else { return false };
    let zone: Tz = q["timezone"].as_str().and_then(|z| z.parse().ok()).unwrap_or(Tz::UTC);
    let local = now.with_timezone(&zone);
    let now = local.hour() * 60 + local.minute();
    if start <= end { (start..end).contains(&now) } else { now >= start || now < end }
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Send,
    /// Kept for the summary after quiet hours.
    Hold,
    Suppress,
    /// A repeat, counted in the next message.
    Group,
}

pub fn decide(quiet: Option<&Value>, severity: &str, throttle_minutes: i64, last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Decision {
    let is = |key: &str| quiet.is_some_and(|q| q[key] == true);
    if is_quiet(quiet, now) && !(severity == "critical" && is("allowCritical")) {
        return if is("digest") { Decision::Hold } else { Decision::Suppress };
    }
    if last.is_some_and(|l| now - l < TimeDelta::minutes(throttle_minutes)) { Decision::Group } else { Decision::Send }
}

/// How long after a failed try the next one is; None: no more.
pub fn retry_delay(attempt: i32) -> Option<TimeDelta> {
    [1, 5, 30].get(usize::try_from(attempt - 1).ok()?).map(|m| TimeDelta::minutes(*m))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn at(time: &str) -> DateTime<Utc> {
        format!("2026-07-01T{time}:00Z").parse().unwrap()
    }

    #[test]
    fn quiet_hours() {
        // 22:00 to 07:00 in Berlin is 20:00 to 05:00 UTC in summer.
        let q = json!({ "enabled": true, "start": "22:00", "end": "07:00", "timezone": "Europe/Berlin", "allowCritical": true, "digest": true });
        for (time, quiet) in [("19:59", false), ("20:00", true), ("04:59", true), ("05:00", false)] {
            assert_eq!(is_quiet(Some(&q), at(time)), quiet, "{time}");
        }
        assert_eq!(decide(Some(&q), "warning", 0, None, at("21:00")), Decision::Hold);
        assert_eq!(decide(Some(&q), "critical", 0, None, at("21:00")), Decision::Send);
        assert_eq!(decide(None, "info", 10, Some(at("10:00")), at("10:09")), Decision::Group);
        assert_eq!(decide(None, "info", 10, Some(at("10:00")), at("10:10")), Decision::Send);
        assert!(!is_quiet(Some(&json!({ "enabled": true, "start": "08:00", "end": "08:00" })), at("08:00")));
    }

    #[test]
    fn scope() {
        let named = |id: &str| Some(super::super::Named { id: id.into(), ..Default::default() });
        let m = Message { project: named("p"), environment: named("e"), service: named("s"), ..Message::default() };
        let scope = |p: &[&str], s: &[&str], global: bool| json!({ "projectIds": p, "environmentIds": [], "serviceIds": s, "includeGlobal": global });
        assert!(in_scope(None, &m) && in_scope(Some(&scope(&[], &[], false)), &m) && in_scope(Some(&scope(&["x"], &["s"], false)), &m));
        assert!(!in_scope(Some(&scope(&["x"], &[], true)), &m));
        assert!(in_scope(Some(&scope(&["x"], &[], true)), &Message::default()) && !in_scope(Some(&scope(&["x"], &[], false)), &Message::default()));
    }
}
