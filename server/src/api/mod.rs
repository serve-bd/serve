//! The routes of /api/v1.

pub mod custom;
mod deployments;
pub mod mcp;
pub mod org;
mod projects;
pub mod router;
mod servers;
mod services;
mod table;
mod variables;

use axum::{Router, routing::get};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serializer;

use crate::{
    Shared,
    common::error::{Error, Result},
};

/// Routes that are handlers of their own; `router` checks who asks and runs them.
fn older() -> Router<Shared> {
    Router::new()
        .route("/me", get(org::me))
        .route("/permissions", get(org::permissions))
        .route("/organization", get(org::organization))
        .route("/members", get(org::members))
        .route("/invitations", get(org::invitations))
        .route("/roles", get(org::roles))
        .route("/tokens", get(org::tokens))
        .route("/activity", get(org::activity))
        .route("/projects", get(projects::list))
        .route("/projects/{id}", get(projects::one))
        .route("/projects/{id}/environments", get(projects::environments))
        .route("/projects/{id}/variables", get(variables::of_project))
        .route("/environments/{id}", get(projects::environment))
        .route("/environments/{id}/variables", get(variables::of_environment))
        .route("/variables", get(variables::of_organization))
        .route("/services", get(services::list))
        .route("/services/{id}", get(services::one))
        .route("/services/{id}/deployments", get(deployments::of_service))
        .route("/services/{id}/variables", get(variables::of_service))
        .route("/services/{id}/domains", get(services::domains))
        .route("/tags", get(services::tags))
        .route("/deployments", get(deployments::recent))
        .route("/deployments/{id}", get(deployments::one))
        .route("/deployments/{id}/logs", get(deployments::logs))
        .route("/servers", get(servers::list))
        .route("/servers/{id}", get(servers::one))
        .route("/servers/{id}/variables", get(variables::of_server))
}

/// Those routes, for the test that none is missing.
#[cfg(test)]
const OLDER: &[&str] = &[
    "GET /me",
    "GET /permissions",
    "GET /organization",
    "GET /members",
    "GET /invitations",
    "GET /roles",
    "GET /tokens",
    "GET /activity",
    "GET /projects",
    "GET /projects/{projectId}",
    "GET /projects/{projectId}/environments",
    "GET /projects/{projectId}/variables",
    "GET /environments/{environmentId}",
    "GET /environments/{environmentId}/variables",
    "GET /variables",
    "GET /services",
    "GET /services/{serviceId}",
    "GET /services/{serviceId}/deployments",
    "GET /services/{serviceId}/variables",
    "GET /services/{serviceId}/domains",
    "GET /tags",
    "GET /deployments",
    "GET /deployments/{deploymentId}",
    "GET /deployments/{deploymentId}/logs",
    "GET /servers",
    "GET /servers/{serverId}",
    "GET /servers/{serverId}/variables",
];

/// A date as JavaScript writes it: UTC with milliseconds.
pub fn iso_text(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn iso<S: Serializer>(at: &DateTime<Utc>, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(&at.to_rfc3339_opts(SecondsFormat::Millis, true))
}

pub fn iso_opt<S: Serializer>(at: &Option<DateTime<Utc>>, s: S) -> std::result::Result<S::Ok, S::Error> {
    match at {
        Some(at) => iso(at, s),
        None => s.serialize_none(),
    }
}

/// ?limit (1-200, default 50) and ?offset.
#[derive(serde::Deserialize)]
pub struct Page {
    limit: Option<String>,
    offset: Option<String>,
}

impl Page {
    pub fn limit(&self) -> Result<i64> {
        Ok(whole_number(self.limit.as_deref())?.unwrap_or(50).clamp(1, 200))
    }
    pub fn offset(&self) -> Result<i64> {
        Ok(whole_number(self.offset.as_deref())?.unwrap_or(0).max(0))
    }
}

/// A query parameter that must be a whole number.
pub fn whole_number(raw: Option<&str>) -> Result<Option<i64>> {
    raw.map(|v| v.parse::<i32>().map(i64::from).map_err(|_| router::bad("query: Use a whole number"))).transpose()
}

/// Query parameters.
pub struct Query<T>(pub T);

impl<S: Send + Sync, T: serde::de::DeserializeOwned> axum::extract::FromRequestParts<S> for Query<T> {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self> {
        axum::extract::Query::try_from_uri(&parts.uri).map(|q| Self(q.0)).map_err(|_| router::bad("The query cannot be read."))
    }
}
