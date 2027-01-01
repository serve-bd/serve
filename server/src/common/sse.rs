//! Answers that go on: server-sent events, and text as it comes.

use std::{convert::Infallible, time::Duration};

use axum::{
    body::{Body, Bytes},
    http::{HeaderName, HeaderValue, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::{Stream, StreamExt, stream};
use tokio::sync::mpsc;

/// No proxy on the way, and no compression here, holds such an answer back.
pub const NOW: HeaderName = HeaderName::from_static("x-accel-buffering");

fn live(mut res: Response) -> Response {
    res.headers_mut().insert(NOW, HeaderValue::from_static("no"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-transform"));
    res
}

/// Events as they come. It ends when the sender is dropped, and the sender's work ends with the answer.
pub fn events(all: impl Stream<Item = Event> + Send + 'static, ping: KeepAlive) -> Response {
    live(Sse::new(all.map(Ok::<_, Infallible>)).keep_alive(ping).into_response())
}

pub fn receiver<T: Send + 'static>(from: mpsc::Receiver<T>) -> impl Stream<Item = T> + Send + 'static {
    stream::unfold(from, async |mut r| r.recv().await.map(|v| (v, r)))
}

/// A comment now and then keeps proxies from closing a quiet connection.
pub fn quiet_ping() -> KeepAlive {
    KeepAlive::new().interval(Duration::from_secs(15)).text("ping")
}

/// For pages that count the time since they last heard something.
pub fn loud_ping() -> KeepAlive {
    KeepAlive::new().interval(Duration::from_secs(15)).event(Event::default().event("ping").data("{}"))
}

/// Why there is nothing, as an event: a browser cannot read what an answer with an error says.
pub fn problem(message: &str, retry: Duration) -> Response {
    let e = Event::default().retry(retry).event("problem").data(serde_json::json!({ "message": message }).to_string());
    events(stream::once(async { e }), KeepAlive::new())
}

/// Text or a file as it comes.
pub fn body(all: impl Stream<Item = std::io::Result<Bytes>> + Send + 'static) -> Body {
    Body::from_stream(all)
}

pub fn text(all: impl Stream<Item = std::io::Result<Bytes>> + Send + 'static) -> Response {
    live(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body(all)).into_response())
}
