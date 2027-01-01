//! Which chats are worked on now, and what an open page hears of it.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard},
};

use serde_json::{Value, json};
use tokio::sync::broadcast::{self, Receiver, Sender};
use tokio_util::sync::CancellationToken;

/// Text that was written since the last saved message: its kind (text or note) and the text.
type Live = Vec<(&'static str, String)>;

struct Run {
    stop: CancellationToken,
    live: Live,
}

// ponytail: one Serve process, like its other live parts. A second one would need Postgres for this.
#[derive(Default)]
struct Hub {
    runs: HashMap<String, Run>,
    pages: HashMap<String, Sender<Value>>,
}

fn hub() -> MutexGuard<'static, Hub> {
    static HUB: LazyLock<Mutex<Hub>> = LazyLock::new(Mutex::default);
    HUB.lock().expect("nothing panics while it is held")
}

/// Claims a chat for one run; None when it already has one.
pub fn begin(chat_id: &str) -> Option<CancellationToken> {
    let mut hub = hub();
    if hub.runs.contains_key(chat_id) {
        return None;
    }
    let stop = CancellationToken::new();
    hub.runs.insert(chat_id.into(), Run { stop: stop.clone(), live: Vec::new() });
    Some(stop)
}

pub fn end(chat_id: &str) {
    hub().runs.remove(chat_id);
}

pub fn is_running(chat_id: &str) -> bool {
    hub().runs.contains_key(chat_id)
}

pub fn stop(chat_id: &str) {
    if let Some(run) = hub().runs.get(chat_id) {
        run.stop.cancel();
    }
}

/// Text as it is written.
pub fn write(chat_id: &str, kind: &'static str, text: &str) {
    let mut hub = hub();
    if let Some(run) = hub.runs.get_mut(chat_id) {
        match run.live.last_mut().filter(|(k, _)| *k == kind) {
            Some((_, all)) => all.push_str(text),
            None => run.live.push((kind, text.into())),
        }
    }
    tell(&hub, chat_id, json!({ "type": "live", "kind": kind, "text": text }));
}

/// Something else that happened. A saved message ends the live text that it replaces.
pub fn emit(chat_id: &str, event: Value) {
    let mut hub = hub();
    if event["type"] == "message"
        && let Some(run) = hub.runs.get_mut(chat_id)
    {
        run.live.clear();
    }
    tell(&hub, chat_id, event);
}

fn tell(hub: &Hub, chat_id: &str, event: Value) {
    if let Some(pages) = hub.pages.get(chat_id) {
        let _ = pages.send(event);
    }
}

/// All that happens in a chat from now on.
pub fn listen(chat_id: &str) -> Receiver<Value> {
    let mut hub = hub();
    // Those that no page listens to any more.
    hub.pages.retain(|_, p| p.receiver_count() > 0);
    hub.pages.entry(chat_id.into()).or_insert_with(|| broadcast::channel(4096).0).subscribe()
}

/// For a page that opens in the middle: what it missed while it read the chat, without the text that `Live` has in it.
pub fn catch_up(chat_id: &str, from: &mut Receiver<Value>) -> (Vec<Value>, Live) {
    let hub = hub();
    let missed = std::iter::from_fn(|| from.try_recv().ok()).filter(|e| e["type"] != "live").collect();
    (missed, hub.runs.get(chat_id).map(|r| r.live.clone()).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_run_and_no_lost_text() {
        let stop = begin("c").unwrap();
        assert!(begin("c").is_none() && is_running("c"));
        write("c", "text", "a");
        let mut page = listen("c");
        write("c", "text", "b");
        write("c", "note", "n");
        emit("c", json!({ "type": "title" }));
        assert_eq!(catch_up("c", &mut page), (vec![json!({ "type": "title" })], vec![("text", "ab".into()), ("note", "n".into())]));
        emit("c", json!({ "type": "message" }));
        assert_eq!(catch_up("c", &mut page).1, vec![]);
        super::stop("c");
        assert!(stop.is_cancelled());
        end("c");
        assert!(!is_running("c"));
    }
}
