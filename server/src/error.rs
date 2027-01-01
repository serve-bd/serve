use std::borrow::Cow;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

/// Why a route did not answer with its data.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{1}")]
    Status(StatusCode, String),
    /// A token that lacks permissions: the names go in `missing`.
    #[error("{message}")]
    Missing { message: String, missing: Vec<&'static str> },
    #[error("too many requests")]
    RateLimited(i64),
    /// The browser has to open another page first (setup, no organization).
    #[error("go to {0}")]
    Go(Cow<'static, str>),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("{0:#}")]
    Internal(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// What a handler returns: its JSON.
pub type Answer = Result<Json<Value>>;

impl Error {
    pub fn go(page: impl Into<Cow<'static, str>>) -> Self {
        Self::Go(page.into())
    }
    pub fn not_found(what: &str) -> Self {
        Self::Status(StatusCode::NOT_FOUND, format!("{what} not found"))
    }
    pub fn unauthorized(message: &str) -> Self {
        Self::Status(StatusCode::UNAUTHORIZED, message.into())
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            Self::Status(status, message) => (status, json!({ "error": message })),
            Self::Missing { message, missing } => (StatusCode::FORBIDDEN, json!({ "error": message, "missing": missing })),
            Self::RateLimited(limit) => {
                (StatusCode::TOO_MANY_REQUESTS, json!({ "error": format!("Too many requests: this token may make {limit} per minute. Try again after the Retry-After seconds.") }))
            }
            Self::Go(page) => (StatusCode::CONFLICT, json!({ "error": "Open another page first.", "redirect": page })),
            Self::Database(e) => {
                tracing::error!("[api] {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "Something went wrong. Check the server logs for details." }))
            }
            Self::Internal(e) => {
                tracing::error!("[api] {e:#}");
                (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "Something went wrong. Check the server logs for details." }))
            }
        };
        (status, Json(body)).into_response()
    }
}
