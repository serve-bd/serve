//! What a status page shows, and nothing more: the names its owner chose, never a service's name, its address or what
//! a check said.

use std::collections::HashMap;

use chrono::{DateTime, Days, TimeDelta, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, types::Json};

use super::{Level, Page, Words, iso, phase, worst};
use crate::App;

type Time = DateTime<Utc>;

#[derive(Debug, Clone, FromRow)]
pub struct Component {
    pub id: String,
    pub service_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub group_name: Option<String>,
    created_at: Time,
}

impl Component {
    pub async fn of(app: &App, page_id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as("select id, service_id, name, description, group_name, created_at from status_component where page_id = $1 order by position, id")
            .bind(page_id)
            .fetch_all(&app.db)
            .await
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct Notice {
    pub id: String,
    pub page_id: String,
    pub kind: String,
    pub title: String,
    pub impact: String,
    pub state: String,
    pub component_ids: Json<Vec<String>>,
    pub starts_at: Option<Time>,
    pub ends_at: Option<Time>,
    pub resolved_at: Option<Time>,
    pub postmortem: Option<String>,
    pub created_at: Time,
}

pub const NOTICE: &str = "select id, page_id, kind, title, impact, state, component_ids, starts_at, ends_at, resolved_at, postmortem, created_at from status_notice";

impl Notice {
    fn is_maintenance(&self) -> bool {
        self.kind == "maintenance"
    }

    fn start(&self) -> Time {
        self.starts_at.unwrap_or(self.created_at)
    }

    pub fn phase(&self, now: Time) -> &'static str {
        phase(Some(self.start()), self.ends_at, self.resolved_at, now)
    }

    fn is_active(&self, now: Time) -> bool {
        if self.is_maintenance() { self.phase(now) == "in-progress" } else { self.resolved_at.is_none() }
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct Update {
    pub id: String,
    pub notice_id: String,
    pub state: String,
    pub body: String,
    pub created_at: Time,
}

impl Update {
    /// The newest first.
    pub async fn of(app: &App, notices: &[Notice]) -> sqlx::Result<Vec<Self>> {
        let ids: Vec<&String> = notices.iter().map(|n| &n.id).collect();
        sqlx::query_as("select id, notice_id, state, body, created_at from status_notice_update where notice_id = any($1) order by created_at desc, id")
            .bind(ids)
            .fetch_all(&app.db)
            .await
    }
}

#[derive(FromRow)]
struct Monitor {
    id: String,
    service_id: String,
    enabled: bool,
    status: String,
}

#[derive(FromRow)]
struct Outage {
    id: String,
    service_id: Option<String>,
    started_at: Time,
    resolved_at: Option<Time>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Said {
    pub state: String,
    pub body: String,
    pub at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticeView {
    pub id: String,
    /// An "outage" was found by a check.
    pub kind: &'static str,
    pub title: String,
    pub impact: String,
    /// In the page's words.
    pub state: String,
    pub state_key: String,
    pub done: bool,
    pub components: Vec<String>,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub resolved_at: Option<String>,
    pub updates: Vec<Said>,
    pub postmortem: Option<String>,
    #[serde(skip)]
    times: (Time, Option<Time>),
    #[serde(skip)]
    component_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Note {
    title: String,
    level: Level,
}

#[derive(Debug, Serialize)]
pub struct Bar {
    day: String,
    level: Level,
    uptime: Option<f64>,
    /// The incidents that touched the day.
    notes: Vec<Note>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentView {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub level: Level,
    /// Over the days of the bars.
    pub uptime: Option<f64>,
    /// Milliseconds, the average of the last day.
    pub latency: Option<i64>,
    /// The same for each half hour.
    pub latency_series: Vec<Option<i64>>,
    pub monitored: bool,
    pub bars: Vec<Bar>,
}

#[derive(Debug, Serialize)]
pub struct Group {
    pub name: Option<String>,
    pub components: Vec<ComponentView>,
}

#[derive(Debug, Serialize)]
pub struct Day {
    pub day: String,
    pub notices: Vec<NoticeView>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub name: String,
    pub slug: String,
    pub logo_url: Option<String>,
    pub logo_dark_url: Option<String>,
    pub icon_url: String,
    pub overall: Level,
    pub groups: Vec<Group>,
    pub active: Vec<NoticeView>,
    pub upcoming: Vec<NoticeView>,
    pub history: Vec<Day>,
    pub generated_at: String,
}

fn percent(checks: i64, failures: i64) -> Option<f64> {
    (checks > 0).then(|| (checks - failures) as f64 / checks as f64 * 100.0)
}

/// What a check says: None when there is none.
pub fn check(enabled: bool, status: &str) -> &str {
    if enabled { status } else { "paused" }
}

/// A component now. Maintenance wins over a check that fails: its owner said that it would be down. An incident counts
/// at least as bad as it was posted.
fn level_of(id: &str, check: Option<&str>, notices: &[Notice], now: Time) -> Level {
    let active: Vec<&Notice> = notices.iter().filter(|n| n.component_ids.iter().any(|c| c == id) && n.is_active(now)).collect();
    if active.iter().any(|n| n.is_maintenance()) {
        return Level::Maintenance;
    }
    let of_check = match check {
        // Nobody said anything else.
        None => Level::Operational,
        Some("down") => Level::Major,
        Some("up") => Level::Operational,
        Some(_) => Level::Unknown,
    };
    worst(active.iter().map(|n| Level::of_impact(&n.impact)).chain([of_check]))
}

/// `base`: what the page's own links start with.
pub async fn view(app: &App, page: &Page, base: &str, design: &Value) -> sqlx::Result<View> {
    let (now, words) = (Utc::now(), Words::of(design));
    let (db, number) = (&app.db, |key: &str| design[key].as_i64().unwrap_or_default());
    let components = Component::of(app, &page.id).await?;
    let services: Vec<&String> = components.iter().filter_map(|c| c.service_id.as_ref()).collect();
    let monitors: Vec<Monitor> = sqlx::query_as("select id, service_id, enabled, status from monitor where service_id = any($1)").bind(&services).fetch_all(db).await?;
    let monitor_ids: Vec<&String> = monitors.iter().map(|m| &m.id).collect();
    let days = u64::try_from(number("days")).unwrap_or(90).max(1);
    let first_day = now.date_naive() - Days::new(days - 1);
    let since = first_day.and_hms_opt(0, 0, 0).expect("midnight is a time").and_utc();
    let history_start = now - TimeDelta::days(number("historyDays").max(1));
    let from = since.min(history_start);
    let show_latency = design["showLatency"] == true;
    let daily: Vec<(String, String, i32, i32)> = sqlx::query_as("select monitor_id, day, checks, failures from monitor_daily where monitor_id = any($1) and day >= $2")
        .bind(&monitor_ids)
        .bind(first_day.to_string())
        .fetch_all(db)
        .await?;
    let latency: Vec<(String, i32, Time)> = if show_latency {
        sqlx::query_as("select monitor_id, latency_ms, created_at from monitor_check where monitor_id = any($1) and created_at >= $2 and ok and latency_ms is not null")
            .bind(&monitor_ids)
            .bind(now - TimeDelta::days(1))
            .fetch_all(db)
            .await?
    } else {
        Vec::new()
    };
    // The open ones, those newer than the bars and the history, and what is still to come.
    let notices: Vec<Notice> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{NOTICE} where page_id = $1 and (resolved_at is null or created_at >= $2 or ends_at >= $3) order by created_at desc, id")))
            .bind(&page.id)
            .bind(from)
            .bind(now)
            .fetch_all(db)
            .await?;
    let outages: Vec<Outage> = if design["autoIncidents"] == true {
        sqlx::query_as(
            "select id, service_id, started_at, resolved_at from incident where service_id = any($1) and kind = 'down' and (resolved_at is null or started_at >= $2) order by started_at desc, id",
        )
        .bind(&services)
        .bind(from)
        .fetch_all(db)
        .await?
    } else {
        Vec::new()
    };
    let updates = Update::of(app, &notices).await?;
    let name_of: HashMap<&str, &str> = components.iter().map(|c| (c.id.as_str(), c.name.as_str())).collect();

    let posted: Vec<NoticeView> = notices
        .iter()
        .map(|n| {
            let phase = n.is_maintenance().then(|| n.phase(now));
            let key = phase.unwrap_or(&n.state);
            let over = n.resolved_at.or(n.ends_at.filter(|_| phase == Some("completed")));
            NoticeView {
                id: n.id.clone(),
                kind: if n.is_maintenance() { "maintenance" } else { "incident" },
                title: n.title.clone(),
                impact: n.impact.clone(),
                state: words.state(key),
                state_key: key.into(),
                done: phase.map_or(n.resolved_at.is_some(), |p| p == "completed"),
                components: n.component_ids.iter().filter_map(|id| name_of.get(id.as_str()).map(|s| (*s).to_owned())).collect(),
                starts_at: Some(iso(n.start())),
                ends_at: n.ends_at.map(iso),
                resolved_at: over.map(iso),
                updates: updates.iter().filter(|u| u.notice_id == n.id).map(|u| Said { state: words.state(&u.state), body: u.body.clone(), at: iso(u.created_at) }).collect(),
                postmortem: n.postmortem.clone(),
                times: (n.start(), over),
                component_ids: n.component_ids.0.clone(),
            }
        })
        .collect();

    // One inside a maintenance window was planned, and is no news.
    let planned = |ids: &[String], at: Time| {
        notices.iter().any(|n| n.is_maintenance() && n.component_ids.iter().any(|c| ids.contains(c)) && n.start() <= at && n.ends_at.is_none_or(|e| e >= at))
    };
    let mut found = Vec::new();
    for o in outages {
        let of: Vec<&Component> = components.iter().filter(|c| c.service_id.is_some() && c.service_id == o.service_id).collect();
        let ids: Vec<String> = of.iter().map(|c| c.id.clone()).collect();
        if of.is_empty() || planned(&ids, o.started_at) {
            continue;
        }
        let names: Vec<String> = of.iter().map(|c| c.name.clone()).collect();
        let (title, state) = if o.resolved_at.is_some() { ("outageOnePast", "resolved") } else { ("outageOne", "investigating") };
        found.push(NoticeView {
            id: format!("outage-{}", o.id),
            kind: "outage",
            title: words.get(title).replace("{name}", &names.join(", ")),
            impact: "critical".into(),
            state: words.state(state),
            state_key: state.into(),
            done: o.resolved_at.is_some(),
            components: names,
            starts_at: Some(iso(o.started_at)),
            ends_at: None,
            resolved_at: o.resolved_at.map(iso),
            updates: Vec::new(),
            postmortem: None,
            times: (o.started_at, o.resolved_at),
            component_ids: ids,
        });
    }

    let series = |id: &str| {
        const PART: i64 = 30 * 60_000;
        let first = (now.timestamp_millis() - 86_400_000).div_euclid(PART) * PART;
        let mut sums = [(0_i64, 0_i64); 48];
        for (_, ms, at) in latency.iter().filter(|(m, ..)| m == id) {
            if let Ok(i) = usize::try_from((at.timestamp_millis() - first).div_euclid(PART)) {
                let part = &mut sums[i.min(47)];
                *part = (part.0 + i64::from(*ms), part.1 + 1);
            }
        }
        sums
    };
    let average = |(sum, n): (i64, i64)| (n > 0).then(|| (sum as f64 / n as f64).round() as i64);
    let mut groups: Vec<Group> = Vec::new();
    for c in &components {
        let m = monitors.iter().find(|m| Some(&m.service_id) == c.service_id.as_ref());
        let rows: HashMap<&str, (i64, i64)> = m.map_or_else(HashMap::new, |m| {
            daily.iter().filter(|(id, ..)| *id == m.id).map(|(_, day, checks, failures)| (day.as_str(), (i64::from(*checks), i64::from(*failures)))).collect()
        });
        let bars = (0..days)
            .map(|i| {
                let day = first_day + Days::new(i);
                let start = day.and_hms_opt(0, 0, 0).expect("midnight is a time").and_utc();
                let end = start + TimeDelta::days(1);
                let key = day.to_string();
                let touching: Vec<&NoticeView> = posted
                    .iter()
                    .filter(|n| n.kind == "incident")
                    .chain(&found)
                    .filter(|n| n.component_ids.contains(&c.id) && n.times.0 < end && n.times.1.unwrap_or(now) >= start)
                    .collect();
                // At least as bad as an incident that was posted for the day, also without a check.
                let said = touching.iter().filter(|n| n.kind == "incident").map(|n| Level::of_impact(&n.impact));
                let uptime = m.and_then(|_| rows.get(key.as_str())).and_then(|(checks, failures)| percent(*checks, *failures));
                let own = match (m, uptime) {
                    (Some(_), None) => Level::Unknown,
                    (Some(_), Some(u)) if u >= 99.9 => Level::Operational,
                    (Some(_), Some(u)) if u >= 95.0 => Level::Degraded,
                    (Some(_), Some(_)) => Level::Major,
                    // Fine since it was added.
                    (None, _) => Level::Operational,
                };
                let level = if m.is_none() && end <= c.created_at { Level::Unknown } else { worst(said.chain([own])) };
                let notes = touching.iter().map(|n| Note { title: n.title.clone(), level: if n.kind == "outage" { Level::Major } else { Level::of_impact(&n.impact) } }).collect();
                Bar { day: key, level, uptime, notes }
            })
            .collect();
        let parts = m.filter(|_| show_latency).map(|m| series(&m.id));
        let v = ComponentView {
            id: c.id.clone(),
            name: c.name.clone(),
            description: c.description.clone(),
            level: level_of(&c.id, m.map(|m| check(m.enabled, &m.status)), &notices, now),
            uptime: percent(rows.values().map(|r| r.0).sum(), rows.values().map(|r| r.1).sum()),
            latency: m.and_then(|m| average(latency.iter().filter(|(id, ..)| *id == m.id).fold((0, 0), |a, (_, ms, _)| (a.0 + i64::from(*ms), a.1 + 1)))),
            latency_series: parts.map(|p| p.into_iter().map(average).collect()).unwrap_or_default(),
            monitored: m.is_some(),
            bars,
        };
        // A group is where its first component is; those without one stand together only when they follow each other.
        let group = match c.group_name.as_ref().filter(|g| !g.is_empty()) {
            Some(name) => groups.iter_mut().find(|g| g.name.as_ref() == Some(name)),
            None => groups.last_mut().filter(|g| g.name.is_none()),
        };
        match group {
            Some(g) => g.components.push(v),
            None => groups.push(Group { name: c.group_name.clone(), components: vec![v] }),
        }
    }

    let all: Vec<&NoticeView> = posted.iter().chain(&found).collect();
    let active: Vec<NoticeView> = all.iter().filter(|n| if n.kind == "maintenance" { n.state_key == "in-progress" } else { !n.done }).map(|n| (*n).clone()).collect();
    let mut upcoming: Vec<NoticeView> = posted.iter().filter(|n| n.kind == "maintenance" && n.state_key == "scheduled").cloned().collect();
    upcoming.sort_by_key(|n| n.times.0);
    let mut past: Vec<&&NoticeView> = all.iter().filter(|n| n.done && n.times.1.unwrap_or(n.times.0) >= history_start).collect();
    past.sort_by_key(|n| std::cmp::Reverse(n.times.0));
    let mut history: Vec<Day> = Vec::new();
    if number("historyDays") > 0 {
        for n in past {
            let day = n.times.0.date_naive().to_string();
            match history.iter_mut().find(|d| d.day == day) {
                Some(d) => d.notices.push((**n).clone()),
                None => history.push(Day { day, notices: vec![(**n).clone()] }),
            }
        }
    }
    let levels: Vec<Level> = groups.iter().flat_map(|g| g.components.iter().map(|c| c.level)).collect();
    let works = active.iter().any(|n| n.kind == "maintenance").then_some(Level::Maintenance);
    Ok(View {
        name: page.name.clone(),
        slug: page.slug.clone(),
        logo_url: page.logo_url(base, false),
        logo_dark_url: page.logo_url(base, true),
        icon_url: page.icon_url(app, base).await?,
        overall: if levels.is_empty() { Level::Unknown } else { worst(levels.into_iter().chain(works)) },
        groups,
        active,
        upcoming,
        history,
        generated_at: iso(now),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        let now = Utc::now();
        let n = |kind: &str, impact: &str, hours: i64| Notice {
            id: String::new(),
            page_id: String::new(),
            kind: kind.into(),
            title: String::new(),
            impact: impact.into(),
            state: "investigating".into(),
            component_ids: Json(vec!["c".into()]),
            starts_at: Some(now + TimeDelta::hours(hours)),
            ends_at: Some(now + TimeDelta::hours(hours + 1)),
            resolved_at: None,
            postmortem: None,
            created_at: now,
        };
        let of = |check, notices: &[Notice]| level_of("c", check, notices, now);
        assert_eq!((of(None, &[]), of(Some("up"), &[]), of(Some("down"), &[]), of(Some("paused"), &[])), (Level::Operational, Level::Operational, Level::Major, Level::Unknown));
        assert_eq!(of(Some("up"), &[n("incident", "minor", 0)]), Level::Degraded);
        assert_eq!(of(Some("down"), &[n("maintenance", "minor", 0), n("incident", "critical", 0)]), Level::Maintenance);
        assert_eq!(of(Some("up"), &[n("maintenance", "minor", 2)]), Level::Operational);
        assert_eq!(level_of("other", Some("up"), &[n("incident", "critical", 0)], now), Level::Operational);
    }
}
