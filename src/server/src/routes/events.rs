//! What changed, for pages that are open. Triggers of the database say it with NOTIFY.

use std::{collections::HashSet, convert::Infallible, sync::Arc, time::Duration};

use axum::{
    extract::State,
    response::{
        Response,
        sse::{Event, KeepAlive},
    },
};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use sqlx::postgres::PgListener;
use tokio::sync::{OnceCell, broadcast};

use crate::{Shared, access::session::Member, common::sse};

#[derive(Debug, Clone, Deserialize)]
struct Change {
    t: String,
    org: Option<String>,
    project: Option<String>,
    service: Option<String>,
}

/// One connection to the database listens for all open pages.
async fn changes(app: &Shared) -> broadcast::Receiver<Change> {
    static ALL: OnceCell<broadcast::Sender<Change>> = OnceCell::const_new();
    let all = ALL
        .get_or_init(async || {
            let (send, _) = broadcast::channel(1024);
            let (to, db) = (send.clone(), app.db.clone());
            tokio::spawn(async move {
                let listen = async || -> Result<Infallible, sqlx::Error> {
                    let mut from = PgListener::connect_with(&db).await?;
                    from.listen("serve_events").await?;
                    loop {
                        if let Ok(c) = serde_json::from_str::<Change>(from.recv().await?.payload()) {
                            let _ = to.send(c);
                        }
                    }
                };
                loop {
                    let Err(e) = listen().await;
                    tracing::warn!("Live changes stopped, and start again: {e}");
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            });
            send
        })
        .await;
    all.subscribe()
}

/// Whether someone is told of a change.
fn concerns(me: &Member, reach: Option<&HashSet<String>>, c: &Change) -> bool {
    // Servers and settings are of no organization: everyone hears of them.
    let is_wide = c.org.is_none() && matches!(c.t.as_str(), "server" | "setting");
    if c.org.as_deref() != Some(&me.org.id) && !is_wide {
        return false;
    }
    match (reach, &c.project) {
        (None, _) => true,
        (Some(reach), Some(p)) => reach.contains(p),
        // These name no project, and say only that something changed.
        (Some(_), None) => matches!(c.t.as_str(), "tunnel" | "certificate" | "server" | "setting"),
    }
}

pub async fn stream(State(app): State<Shared>, me: Member) -> Response {
    let reach: Option<HashSet<String>> = me.project_ids.clone().map(|p| p.into_iter().collect());
    let who = Arc::new((me, reach));
    let first = Event::default().retry(Duration::from_secs(3)).comment("open");
    let all = stream::unfold((changes(&app).await, Some(first)), move |(mut from, mut first)| {
        let who = who.clone();
        async move {
            if let Some(e) = first.take() {
                return Some((e, (from, None)));
            }
            loop {
                let c = match from.recv().await {
                    Ok(c) if concerns(&who.0, who.1.as_ref(), &c) => json!({ "t": c.t, "project": c.project, "service": c.service }),
                    Ok(_) => continue,
                    // Too many at once to tell them all: the page loads everything again.
                    Err(broadcast::error::RecvError::Lagged(_)) => json!({ "t": "service", "project": null, "service": null }),
                    Err(broadcast::error::RecvError::Closed) => return None,
                };
                return Some((Event::default().event("change").data(c.to_string()), (from, None)));
            }
        }
    });
    sse::events(all, KeepAlive::new().interval(Duration::from_secs(25)).text("ping"))
}
