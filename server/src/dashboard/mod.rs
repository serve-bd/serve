//! The dashboard: its pages (built by Vite from web/) and the data they load, under /api/app.

mod cards;
pub mod connection;
mod data;
pub mod distribution;
mod instance;
mod integrations;
mod issues;
mod jobs;
mod layout;
mod log_drains;
mod metrics;
mod monitoring;
mod network;
pub mod organization;
mod overview;
pub mod pages;
mod project;
mod screens;
mod secrets;
mod server_pages;
pub mod servers;
mod service;
mod service_domains;
mod service_overview;
mod service_settings;
mod service_tabs;
mod templates;
mod volumes;
mod widgets;

pub use self::service::run_on as service_servers;
pub use self::{
    cards::kept as kept_data,
    data::shown_status,
    layout::Layout,
    log_drains::view as log_drains,
    metrics::series as metric_series,
    network::mesh_view,
    organization::{effective_limits, number},
    project::Project,
    service::{Service, request_log_config},
    service_domains::proxy_form,
    service_settings::prefer_https,
    service_tabs::scan,
    templates::is_installed,
};

use axum::{Router, middleware, routing::get};

use crate::{Shared, access::session};

/// Data of the dashboard's pages. Shaped for the pages and free to change with them: other clients use /api/v1.
pub fn routes(app: Shared) -> Router<Shared> {
    Router::new()
        .route("/shell", get(data::shell))
        .route("/me", get(data::me))
        .route("/projects", get(data::projects))
        .route("/overview", get(overview::overview))
        .route("/projects/{project}/services/{id}/frame", get(service::frame))
        .route("/projects/{project}/services/{id}/deployments/{deployment}", get(service::deployment))
        .route("/projects/{project}/services/{id}/previews", get(service::previews))
        .route("/projects/{project}/services/{id}/metrics", get(service::metrics))
        .route("/projects/{project}/services/{id}/logs", get(service::logs))
        .route("/projects/{project}/services/{id}/domains", get(service_domains::domains))
        .route("/projects/{project}/services/{id}/settings/{section}", get(service_settings::section))
        .route("/projects/{project}/services/{id}/overview", get(service_overview::overview))
        .route("/projects/{project}/services/{id}/security", get(service_tabs::security))
        .route("/projects/{project}/services/{id}/branches", get(service_tabs::branches))
        .route("/projects/{project}/services/{id}/variables", get(service_tabs::variables))
        .route("/projects/{project}/services/{id}/backups", get(service_tabs::backups))
        .route("/projects/{project}/services/{id}/users", get(service_tabs::users))
        .route("/projects/{project}/services/{id}/data", get(service_tabs::data))
        .route("/projects/{project}/new-service", get(templates::new_service))
        .route("/servers", get(server_pages::list))
        .route("/servers/new", get(server_pages::new))
        .route("/servers/{id}/frame", get(server_pages::frame))
        .route("/servers/{id}/general", get(server_pages::general))
        .route("/servers/{id}/metrics", get(server_pages::metrics))
        .route("/servers/{id}/domains", get(server_pages::domains))
        .route("/servers/{id}/alerts", get(server_pages::alerts))
        .route("/servers/{id}/network", get(server_pages::network))
        .route("/servers/{id}/services", get(server_pages::services))
        .route("/servers/{id}/danger", get(server_pages::danger))
        .route("/servers/{id}/updates", get(server_pages::updates))
        .route("/servers/{id}/builds", get(server_pages::builds))
        .route("/servers/{id}/scans", get(server_pages::scans))
        .route("/servers/{id}/sharing", get(server_pages::sharing))
        .route("/servers/{id}/access", get(server_pages::access))
        .route("/servers/{id}/cleanup", get(server_pages::cleanup))
        .route("/templates", get(templates::list))
        .route("/templates/new", get(templates::new))
        .route("/templates/{id}", get(templates::one))
        .route("/template-brands", get(templates::brands))
        .route("/projects/{project}/view", get(cards::view))
        .route("/projects/{project}/widgets/{page}", get(overview::project_widgets))
        .route("/projects/{project}/activity", get(project::activity))
        .route("/projects/{project}/domains", get(project::domains))
        .route("/projects/{project}/uptime", get(project::uptime))
        .route("/projects/{project}/deployments", get(project::deployments))
        .route("/projects/{project}/settings", get(project::settings))
        .route("/projects/{project}/deploy-rules", get(project::deploy_rules))
        .route("/monitoring", get(monitoring::monitoring))
        .route("/activity", get(organization::activity))
        .route("/tags", get(organization::tags))
        .route("/organization", get(organization::settings))
        .route("/members", get(organization::members))
        .route("/roles", get(organization::roles))
        .route("/usage", get(organization::usage))
        .route("/domains", get(network::domains))
        .route("/certificates", get(network::certificates))
        .route("/private-networks", get(network::private_networks))
        .route("/api-tokens", get(secrets::api_tokens))
        .route("/ssh-keys", get(secrets::ssh_keys))
        .route("/registries", get(integrations::registries))
        .route("/storage", get(integrations::storage))
        .route("/notifications", get(integrations::notifications))
        .route("/metrics-export", get(integrations::metrics_export))
        .route("/ai-tools", get(secrets::ai_tools))
        .route("/settings/general", get(instance::general))
        .route("/settings/warnings", get(instance::warnings))
        .route("/settings/jobs", get(jobs::jobs))
        .route("/settings/organizations/{id}", get(instance::organization))
        .route("/settings/branding", get(instance::branding))
        .route("/settings/email", get(instance::email))
        .route("/settings/backups", get(instance::backups))
        .route("/settings/advanced", get(instance::advanced))
        .route("/settings/users", get(instance::users))
        .route("/settings/organizations", get(instance::organizations))
        .route("/shared-variables", get(secrets::shared_variables))
        .nest("/page", screens::routes())
        .route("/page/status-pages", get(crate::status::editor::list))
        .route("/page/status-page/{id}", get(crate::status::editor::editor))
        .route_layer(middleware::from_fn_with_state(app, session::require_member))
        // Before anyone signed in.
        .route("/login", get(data::login))
}

/// Two that stand apart from the pages' data.
pub fn other_routes(app: Shared) -> Router<Shared> {
    Router::new()
        .route("/projects/{project}/services", get(cards::refresh))
        .route("/templates/{id}/logo", get(templates::logo))
        .route_layer(middleware::from_fn_with_state(app, session::require_member))
}
