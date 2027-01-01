//! What people do in the dashboard. The web app posts a list of arguments to
//! /api/app/actions/{module}/{name}; the answer is `{ result: { ok, data } | { ok: false, error } }`.

mod account;
pub mod ai;
mod backups;
mod certificates;
pub mod connect;
mod containers;
mod database_users;
mod databases;
pub mod deployments;
mod dns;
pub mod domains;
mod environments;
mod explorer;
pub mod http_options;
mod instance;
mod integrations;
mod log_drains;
mod members;
mod mesh;
mod monitoring;
mod notifications;
mod organizations;
mod projects;
mod proxy;
mod registries;
mod secret_providers;
mod serve_config;
mod servers;
pub mod services;
pub mod settings;
mod shared_vars;
mod sign_in;
mod stacks;
mod status;
mod tags;
mod tailscale;
mod tasks;
mod templates;
pub mod tokens;
pub mod variables;

pub use self::{
    account::{is_email, prove},
    deployments::restart_policy,
};
use std::{pin::Pin, sync::Mutex};

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::{
    Shared,
    access::{
        permissions::Permission,
        session::{self, Member},
    },
    common::{
        activity::{self, Entry},
        error::Error,
    },
    dashboard::Service,
    sign_in::{Ctx, check_origin},
};

/// Why an action did not happen.
#[derive(Debug)]
pub enum Failure {
    /// Said to the person as it is.
    Told(String),
    /// The browser opens another page.
    Go(String),
    /// Written to the log; the person reads that something went wrong.
    Internal(anyhow::Error),
}

pub type Done = std::result::Result<Value, Failure>;
type Result<T> = std::result::Result<T, Failure>;

pub fn told(message: impl Into<String>) -> Failure {
    Failure::Told(message.into())
}

/// What a person is told, as an error outside of an action. It is a refusal, and no fault.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Said(pub String);

/// The same outside an action: a deploy tells it in its log.
impl From<Failure> for anyhow::Error {
    fn from(f: Failure) -> Self {
        match f {
            Failure::Told(said) => Said(said).into(),
            Failure::Go(page) => anyhow::anyhow!("Open {page} first."),
            Failure::Internal(e) => e,
        }
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        match e {
            Error::Status(status, _) if status == StatusCode::UNAUTHORIZED => Self::Go("/login".into()),
            // A sentence here; the answers of the API have none.
            Error::Status(_, message) => Self::Told(if message.ends_with(['.', '!', '?']) { message } else { message + "." }),
            Error::Missing { message, .. } => Self::Told(message),
            Error::Go(page) => Self::Go(page.into()),
            Error::Database(e) => Self::Internal(e.into()),
            Error::Internal(e) => Self::Internal(e),
            e @ Error::RateLimited(_) => Self::Internal(e.into()),
        }
    }
}

impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        Self::Internal(e.into())
    }
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        Self::Internal(e)
    }
}

/// One call: who asks and with what.
pub struct Call {
    pub app: Shared,
    pub headers: HeaderMap,
    args: Vec<Value>,
    /// The cookies the answer sets.
    cookies: Mutex<HeaderMap>,
}

impl Call {
    pub fn new(app: Shared, headers: HeaderMap, args: Vec<Value>) -> Self {
        Self { app, headers, args, cookies: Mutex::default() }
    }

    /// The same person asks for something else.
    pub fn with(&self, args: Vec<Value>) -> Self {
        Self { app: self.app.clone(), headers: self.headers.clone(), args, cookies: Mutex::default() }
    }

    /// Sends the cookies of a sign-in with the answer.
    fn set_cookies(&self, ctx: Ctx) {
        ctx.jar.write(&mut self.cookies.lock().expect("nothing panics while it is held"));
    }

    fn db(&self) -> &PgPool {
        &self.app.db
    }

    /// An argument in its shape. One that is missing counts as null.
    fn arg<T: DeserializeOwned>(&self, i: usize) -> Result<T> {
        serde_json::from_value(self.args.get(i).cloned().unwrap_or_default()).map_err(|e| told(format!("Invalid input: {e}")))
    }

    fn text(&self, i: usize) -> Result<String> {
        self.arg(i)
    }

    /// The signed-in person in their open organization.
    async fn member(&self) -> Result<Member> {
        Ok(session::member(&self.app, &self.headers).await?)
    }

    async fn member_who_can(&self, permission: Permission) -> Result<Member> {
        let me = self.member().await?;
        me.need(permission)?;
        Ok(me)
    }

    async fn instance_admin(&self) -> Result<Member> {
        let me = self.member().await?;
        if me.is_instance_admin { Ok(me) } else { Err(told("Only admins of the Root organization can change server settings.")) }
    }

    async fn admin(&self) -> Result<Member> {
        let me = self.member().await?;
        if me.is_admin { Ok(me) } else { Err(told("You need to be an admin of this organization to do this.")) }
    }

    async fn log(&self, me: &Member, entry: Entry<'_>) {
        activity::log(self.db(), Entry { user_id: Some(&me.user.id), organization_id: Some(&me.org.id), ..entry }).await;
    }
}

impl Call {
    /// Notes what was done to a service.
    async fn log_on(&self, me: &Member, service: &Service, action: &str, message: String) {
        self.log(me, Entry { project_id: Some(&service.project_id), target: Some(("service", &service.id)), action, message, ..Entry::default() }).await;
    }
}

/// Text between two lengths, without the spaces around it. An empty field name is left out of the message.
fn sized(value: &str, field: &str, min: usize, max: usize, missing: &str) -> Result<String> {
    let value = value.trim();
    let colon = if field.is_empty() { "" } else { ": " };
    match value.encode_utf16().count() {
        n if n < min => Err(told(format!("{field}{colon}{missing}"))),
        n if n > max => Err(told(format!("{field}{colon}Use at most {max} characters"))),
        _ => Ok(value.to_owned()),
    }
}

/// A whole number between two others.
fn whole(value: i64, field: &str, min: i64, max: i64) -> Result<i64> {
    if (min..=max).contains(&value) { Ok(value) } else { Err(told(format!("{field}{}Use a number from {min} to {max}", if field.is_empty() { "" } else { ": " }))) }
}

/// A value's text; empty when it is none.
fn given_text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// A secret for webhooks.
fn create_secret() -> String {
    services::random_secret(24)
}

/// Tells "left out" (None) from null (Some(None)).
pub fn given<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(d: D) -> std::result::Result<Option<Option<T>>, D::Error> {
    serde::Deserialize::deserialize(d).map(Some)
}

/// Whether this is a cron expression with so many fields.
fn is_cron(value: &str, fields: std::ops::RangeInclusive<usize>) -> bool {
    fields.contains(&value.split_whitespace().count()) && value.parse::<croner::Cron>().is_ok()
}

macro_rules! actions {
    ($($name:literal => $action:path,)*) => {
        #[cfg(test)]
        pub const NAMES: &[&str] = &[$($name),*];

        /// Runs the action of a name.
        pub async fn run(name: &str, call: &Call) -> Option<Done> {
            Some(match name {
                // Boxed: the largest of them would set the size of every call.
                $($name => {
                    let work: Pin<Box<dyn Future<Output = Done> + Send + '_>> = Box::pin($action(call));
                    work.await
                })*
                _ => return None,
            })
        }
    };
}

actions! {
    "ai/addAiProvider" => ai::add,
    "ai/updateAiProvider" => ai::update,
    "ai/setAiProviderEnabled" => ai::set_enabled,
    "ai/deleteAiProvider" => ai::delete,
    "ai/availableAiModels" => ai::available,
    "ai/setAiModels" => ai::set_models,
    "ai/saveAiSettings" => ai::save_settings,
    "ai/myAiChats" => ai::my_chats,
    "ai/renameAiChat" => ai::rename_chat,
    "ai/deleteAiChat" => ai::delete_chat,
    "status-pages/createStatusPage" => status::create,
    "status-pages/deleteStatusPage" => status::delete,
    "status-pages/saveStatusPage" => status::save,
    "status-pages/uploadStatusLogo" => status::upload,
    "status-pages/removeStatusLogo" => status::remove_picture,
    "status-pages/setStatusVisibility" => status::set_visibility,
    "status-pages/setStatusDomain" => status::set_domain,
    "status-pages/checkStatusDomain" => status::check_domain,
    "status-pages/createStatusRecord" => status::create_record,
    "status-pages/addStatusComponent" => status::add_component,
    "status-pages/updateStatusComponent" => status::update_component,
    "status-pages/removeStatusComponent" => status::remove_component,
    "status-pages/reorderStatusComponents" => status::order_components,
    "status-pages/createStatusNotice" => status::create_notice,
    "status-pages/addStatusUpdate" => status::add_update,
    "status-pages/editStatusNotice" => status::edit_notice,
    "status-pages/deleteStatusNotice" => status::delete_notice,
    "status-pages/saveStatusTemplate" => status::save_template,
    "status-pages/deleteStatusTemplate" => status::delete_template,
    "status-pages/saveStatusSubscriptions" => status::save_subscriptions,
    "status-pages/removeStatusSubscriber" => status::remove_subscriber,
    "status-pages/listStatusSubscribers" => status::list_subscribers,
    "mesh/saveMesh" => mesh::save,
    "mesh/joinIntoNetwork" => mesh::join,
    "mesh/resyncMesh" => mesh::write_again,
    "mesh/meshAddressOptions" => mesh::addresses,
    "mesh/createNetwork" => mesh::create,
    "mesh/renameNetwork" => mesh::rename,
    "mesh/deleteNetwork" => mesh::delete,
    "mesh/setNetworkMember" => mesh::set_member,
    "mesh/meshChangeImpact" => mesh::impact,
    "mesh/saveNetworkCanvas" => mesh::save_canvas,
    "mesh/resetNetworkCanvas" => mesh::reset_canvas,
    "servers/createPrivateKey" => servers::create_key,
    "servers/deletePrivateKey" => servers::delete_key,
    "servers/rotatePrivateKey" => servers::rotate_key,
    "servers/createServer" => servers::create,
    "servers/updateServer" => servers::update,
    "servers/validateServer" => servers::validate,
    "servers/resetHostKey" => servers::reset_host_key,
    "servers/deleteServer" => servers::delete,
    "servers/checkOsUpdatesAction" => servers::check_packages,
    "servers/installOsUpdatesAction" => servers::install_packages,
    "servers/makeDefaultServer" => servers::make_default,
    "tunnel/createTunnelServer" => servers::create_tunnel,
    "tunnel/newJoinCommand" => servers::new_join_command,
    "server/runCleanup" => servers::clean_up,
    "server/saveServerSettings" => settings::save,
    "server/detectIp" => settings::detect_ip,
    "server/checkDns" => settings::check_dns,
    "server/finishOnboarding" => settings::finish_onboarding,
    "tailscale/connectTailnet" => tailscale::connect,
    "tailscale/updateTailnet" => tailscale::update,
    "tailscale/testTailnet" => tailscale::test,
    "tailscale/removeTailnet" => tailscale::remove,
    "tailscale/createTailscaleServer" => tailscale::create_server,
    "tailscale/tailscaleJoinCommand" => tailscale::command,
    "tailscale/connectThroughTailscale" => tailscale::join_now,
    "tailscale/stopUsingTailscale" => tailscale::stop,
    "services/createAppService" => services::create_app,
    "services/createDatabaseService" => services::create_database,
    "services/createComposeService" => services::create_stack,
    "services/updateService" => services::update,
    "services/deleteService" => services::whole::delete,
    "services/removePreviewService" => services::whole::remove_preview,
    "services/listOpenPullRequests" => services::whole::list_pulls,
    "services/deployPullRequestPreview" => services::whole::deploy_pull,
    "services/deployImagePreview" => services::whole::deploy_image,
    "services/cloneTargets" => services::whole::clone_targets,
    "services/cloneServiceAction" => services::whole::clone,
    "services/moveService" => services::whole::move_to,
    "services/applyDatabaseChanges" => services::whole::apply_database,
    "services/checkImageUpdatesNow" => services::whole::check_images,
    "services/updateServiceImages" => services::whole::update_images,
    "services/scanImagesNow" => services::whole::scan_images,
    "tags/deployTagAction" => services::whole::deploy_tag,
    "services/createBackup" => backups::create,
    "services/backupDatabaseChoices" => backups::database_choices,
    "services/restoreChoices" => backups::restore_choices,
    "services/restoreFromBackup" => backups::restore,
    "services/testBackup" => backups::test,
    "services/deleteBackup" => backups::delete,
    "compose-backups/addComposeBackup" => backups::add_part,
    "compose-backups/saveComposeBackup" => backups::save_part,
    "compose-backups/removeComposeBackup" => backups::remove_part,
    "projects/deleteProject" => environments::delete_project,
    "projects/deleteEnvironment" => environments::delete_environment,
    "projects/saveSharedVars" => environments::save_vars,
    "projects/redeployEnvironment" => environments::redeploy,
    "projects/controlEnvironment" => environments::control,
    "environments/cloneEnvironmentAction" => environments::clone,
    "environments/deployEnvironment" => environments::deploy,
    "environments/savePreviewDatabase" => environments::save_preview_database,
    "move/planServiceMove" => environments::plan_move,
    "move/moveServicesTo" => environments::move_services,
    "move/moveTargets" => environments::move_targets,
    "kept-data/deleteKeptData" => environments::delete_kept,
    "databases/updateDatabaseSettings" => databases::update_settings,
    "databases/databaseDependents" => databases::list_dependents,
    "databases/changeDatabasePassword" => databases::change_password,
    "databases/mainDatabaseChoices" => databases::main_choices,
    "databases/setMainDatabase" => databases::set_main,
    "databases/redeployServices" => databases::redeploy_services,
    "databases/deleteVolumeData" => databases::delete_volume,
    "databases/importBackupFromRemote" => databases::import_remote,
    "databases/setDatabasePooler" => databases::set_pooler,
    "databases/setDatabaseReplicas" => databases::set_replicas,
    "databases/databaseAddonStatus" => databases::addon_status,
    "databases/startDatabaseReplica" => databases::start_replica,
    "databases/promoteDatabaseReplica" => databases::promote_replica,
    "database-access/setAddonAccess" => databases::set_addon_access,
    "database-domains/saveDatabaseDomain" => databases::save_domain,
    "database-domains/retryDatabaseCertificate" => databases::retry_certificate,
    "compose-storage/saveComposeMounts" => services::save_mounts,
    "compose-storage/composeVolumeUsage" => databases::volume_usage,
    "database-users/listDatabaseUsers" => database_users::list,
    "database-users/createDatabaseUser" => database_users::create,
    "database-users/changeDatabaseUserPassword" => database_users::change_password,
    "database-users/setDatabaseUserAccess" => database_users::set_access,
    "database-users/deleteDatabaseUser" => database_users::delete,
    "database-users/databaseUserUrls" => database_users::show_addresses,
    "database-branches/saveBranchCleanupSql" => database_users::save_cleaning,
    "database-branches/createDatabaseBranch" => database_users::create_branch,
    "database-branches/resetDatabaseBranch" => database_users::reset_branch,
    "database-branches/deleteDatabaseBranch" => database_users::delete_branch,
    "registries/saveDistribution" => services::servers::save,
    "main-server/setMainServer" => services::servers::set_main,
    "closest-server/enableClosestServer" => services::servers::enable_closest,
    "closest-server/disableClosestServer" => services::servers::disable_closest,
    "deploy-rules/approveDeployment" => projects::approve,
    "deploy-rules/rejectDeployment" => projects::reject,
    "serve-config/resetToServeConfig" => serve_config::reset,
    "serve-config/restoreServeConfigValue" => serve_config::restore,
    "serve-config/exportServeConfig" => serve_config::export,
    "adopt/adoptionPreview" => containers::preview,
    "adopt/moveContainerIntoProject" => containers::take,
    "server-resources/controlUnmanagedContainer" => containers::control,
    "servers-ui/getServerProgress" => containers::progress,
    "gate/guestSignIn" => sign_in::guest,
    "dashboard-domain/checkDashboardConnection" => instance::check_connection,
    "dashboard-domain/fixDashboardConnection" => instance::fix_connection,
    "instance/removeInstanceBackup" => instance::remove_backup,
    "instance/updateStatus" => instance::update_status,
    "stacks/planStackAction" => stacks::show_plan,
    "stacks/upStack" => stacks::up,
    "stacks/stackStatus" => stacks::status,
    "stacks/stackRun" => stacks::show_run,
    "stacks/downStack" => stacks::down,
    "stacks/exportStackAction" => stacks::export,
    "monitoring/saveMonitor" => monitoring::save,
    "monitoring/checkMonitorNow" => monitoring::check,
    "monitoring/saveServerAlerts" => monitoring::save_alerts,
    "monitoring/saveRequestLog" => monitoring::save_requests,
    "monitoring/deleteRequestLog" => monitoring::delete_requests,
    "database-explorer/explorerOverview" => explorer::overview,
    "database-explorer/explorerStructure" => explorer::structure,
    "database-explorer/explorerRows" => explorer::rows,
    "database-explorer/explorerKeys" => explorer::keys,
    "database-explorer/explorerKey" => explorer::key,
    "database-explorer/explorerQuery" => explorer::query,
    "database-explorer/explorerEditCell" => explorer::edit_cell,
    "database-explorer/explorerSaveChanges" => explorer::save_changes,
    "database-explorer/explorerEditDocument" => explorer::edit_document,
    "services/regenerateWebhookSecret" => services::new_webhook_secret,
    "services/addDomain" => domains::add,
    "services/setDomainRoute" => domains::set_route,
    "services/reconnectDomainTunnel" => domains::reconnect,
    "services/setPrimaryDomain" => domains::set_primary,
    "services/updateDomain" => domains::update,
    "services/domainRecordState" => domains::record_state,
    "services/replaceDomain" => domains::replace,
    "services/removeDomain" => domains::remove,
    "services/generateDomain" => domains::generate,
    "services/checkDomainDns" => domains::check_dns,
    "services/pointDomainAtMain" => domains::point_at_main,
    "services/retryCertificate" => domains::retry_certificate,
    "services/deployService" => deployments::deploy,
    "services/deployWithoutCache" => deployments::deploy_clean,
    "services/redeployDeployment" => deployments::redeploy,
    "services/rollbackTo" => deployments::roll_back,
    "services/cancelDeployment" => deployments::cancel,
    "services/forceStartDeployment" => deployments::force_start,
    "services/serviceControl" => deployments::control,
    "services/deployedCompose" => deployments::deployed_compose,
    "services/restartContainer" => deployments::restart_container,
    "services/saveEnvVars" => variables::save,
    "services/saveReplicaVars" => variables::save_replica,
    "services/savePreviewVars" => variables::save_preview,
    "integrations/connectCloudflare" => integrations::connect_cloudflare,
    "integrations/startCloudflareOauth" => integrations::start_cloudflare_oauth,
    "integrations/cloudflareDisconnectImpact" => integrations::disconnect_impact,
    "integrations/disconnectCloudflare" => integrations::disconnect_cloudflare,
    "integrations/upsertDnsRecord" => integrations::save_record,
    "integrations/deleteDnsRecord" => integrations::delete_record,
    "integrations/setZoneSsl" => integrations::set_ssl,
    "integrations/setZoneAlwaysHttps" => integrations::set_always_https,
    "integrations/purgeZoneCache" => integrations::purge_cache,
    "integrations/findCloudflareZone" => integrations::find_zone,
    "integrations/addGitToken" => integrations::add_token,
    "integrations/createGitOAuthApp" => integrations::add_oauth_app,
    "integrations/deleteGitOAuthApp" => integrations::delete_oauth_app,
    "integrations/startGitOAuth" => integrations::start_git_oauth,
    "integrations/registerServiceWebhook" => integrations::register_webhook,
    "integrations/removeServiceWebhook" => integrations::remove_webhook,
    "integrations/createDeployKey" => integrations::add_deploy_key,
    "integrations/deleteGitCredential" => integrations::delete_login,
    "integrations/fetchRepositories" => integrations::repositories,
    "integrations/fetchBranches" => integrations::branches,
    "integrations/addS3Destination" => integrations::add_storage,
    "integrations/updateS3Destination" => integrations::update_storage,
    "integrations/deleteS3Destination" => integrations::delete_storage,
    "integrations/testS3Destination" => integrations::test_storage,
    "integrations/startGithubApp" => integrations::start_github_app,
    "integrations/githubAppInstallUrl" => integrations::github_install_url,
    "integrations/enableTunnel" => integrations::enable_tunnel,
    "integrations/disableTunnel" => integrations::disable_tunnel,
    "integrations/tunnelImpact" => integrations::tunnel_impact,
    "integrations/tunnelDetails" => integrations::tunnel_details,
    "integrations/restartTunnelConnector" => integrations::restart_connector,
    "integrations/updateTunnelConnector" => integrations::update_connector,
    "integrations/refreshTunnels" => integrations::refresh_tunnels,
    "certificates/requestCertificate" => certificates::request,
    "certificates/uploadCertificate" => certificates::upload,
    "certificates/replaceCertificate" => certificates::replace,
    "certificates/renewCertificate" => certificates::renew,
    "certificates/setCertificateAutoRenew" => certificates::set_auto_renew,
    "certificates/deleteCertificate" => certificates::delete,
    "certificates/certificateFiles" => certificates::files,
    "certificates/certificateLogs" => certificates::logs,
    "verified-domains/checkDomainOwnership" => certificates::check_ownership,
    "verified-domains/removeVerifiedDomain" => certificates::forget_ownership,
    "server-proxy/saveProxyCustomConfig" => proxy::save_shared,
    "server-proxy/reloadProxyNow" => proxy::reload,
    "server-proxy/restartProxyNow" => proxy::restart,
    "server-proxy/rebuildProxyNow" => proxy::rebuild,
    "server-proxy/testProxy" => proxy::test,
    "server-proxy/getSiteFile" => proxy::site_file,
    "server-proxy/getProxyLogs" => proxy::logs,
    "server-proxy/stopProxyNow" => proxy::stop,
    "server-proxy/startProxyNow" => proxy::start,
    "server-proxy/saveTrustedProxies" => proxy::save_trusted,
    "proxy-kind/setProxyKind" => proxy::set_kind,
    "proxy-kind/getProxySwitch" => proxy::switch_state,
    "proxy-kind/saveProxySettings" => proxy::save_settings,
    "proxy-kind/saveProxyDefaults" => proxy::save_defaults,
    "proxy-kind/saveProxyFile" => proxy::save_file,
    "proxy-kind/deleteProxyFile" => proxy::delete_file,
    "proxy-kind/saveProxyContainer" => proxy::save_container,
    "proxy-kind/restoreProxySettings" => proxy::restore,
    "service-proxy/updateServiceProxy" => http_options::update,
    "service-proxy/saveServiceProxyCustom" => http_options::save_custom,
    "maintenance/setMaintenance" => http_options::set_maintenance,
    "log-drains/addLogDrain" => log_drains::add,
    "log-drains/updateLogDrain" => log_drains::update,
    "log-drains/setLogDrainEnabled" => log_drains::enable,
    "log-drains/setServiceLogDrain" => log_drains::set_service,
    "log-drains/deleteLogDrain" => log_drains::delete,
    "log-drains/testLogDrain" => log_drains::test,
    "registries/addRegistry" => registries::add,
    "registries/updateRegistry" => registries::update,
    "registries/deleteRegistry" => registries::delete,
    "registries/testRegistry" => registries::test,
    "registries/browseRegistryImages" => registries::browse,
    "registries/browseImageTags" => registries::tags,
    "registries/templateVersions" => registries::template_versions,
    "dns-accounts/addDnsAccount" => dns::add,
    "dns-accounts/updateDnsAccount" => dns::update,
    "dns-accounts/testDnsAccount" => dns::test,
    "dns-accounts/deleteDnsAccount" => dns::delete,
    "sign-in/testOidcIssuer" => sign_in::test_issuer,
    "sign-in/saveSsoProvider" => sign_in::save_provider,
    "sign-in/removeSsoProvider" => sign_in::remove_provider,
    "sign-in/setSsoProviderEnabled" => sign_in::enable_provider,
    "sign-in/setPasswordLogin" => sign_in::enable_password,
    "secret-providers/createSecretProvider" => secret_providers::create,
    "secret-providers/updateSecretProvider" => secret_providers::update,
    "secret-providers/deleteSecretProvider" => secret_providers::delete,
    "secret-providers/testSecretProvider" => secret_providers::test,
    "templates/saveCustomTemplate" => templates::save,
    "templates/deleteCustomTemplate" => templates::delete,
    "templates/fetchComposeFromUrl" => templates::import,
    "templates/reloadTemplateCatalog" => templates::reload,
    "tasks/saveTask" => tasks::save,
    "tasks/toggleTask" => tasks::toggle,
    "tasks/deleteTask" => tasks::delete,
    "tasks/runTaskNow" => tasks::run_now,
    "shared-vars/saveOrgSharedVars" => shared_vars::save_organization,
    "shared-vars/saveProjectSharedVars" => shared_vars::save_project,
    "shared-vars/saveServerVars" => shared_vars::save_server,
    "shared-vars/redeployReferencing" => shared_vars::redeploy_users,
    "notifications/saveNotificationChannel" => notifications::save,
    "notifications/toggleNotificationChannel" => notifications::toggle,
    "notifications/deleteNotificationChannel" => notifications::delete,
    "notifications/testNotificationChannel" => notifications::test,
    "notifications/retryNotificationDelivery" => notifications::retry,
    "oauth/approveOAuth" => connect::approve_app,
    "oauth/denyOAuth" => connect::deny_app,
    "cli-login/approveCliSignIn" => connect::approve_cli,
    "cli-login/denyCliSignIn" => connect::deny_cli,
    "auth/setupInstance" => account::set_up,
    "auth/acceptInviteWithSignup" => account::join_with_account,
    "auth/acceptInvite" => account::join,
    "reauth/confirmPassword" => account::confirm_password,
    "reauth/identityMethods" => account::identity_methods,
    "dashboard/saveDashboard" => account::save_dashboard,
    "dashboard/resetDashboard" => account::reset_dashboard,
    "org/switchOrganization" => organizations::switch,
    "org/createOrg" => organizations::create,
    "org/updateOrg" => organizations::update,
    "org/deleteOrg" => organizations::delete,
    "org/inviteMember" => members::invite,
    "org/revokeInvitation" => members::revoke_invitation,
    "org/setMemberRole" => members::set_role,
    "org/setMemberProjects" => members::set_projects,
    "org/removeMember" => members::remove,
    "org/saveRole" => members::save_role,
    "org/deleteRole" => members::delete_role,
    "org/saveBuiltinPermissions" => members::save_builtin,
    "org/createApiToken" => tokens::create,
    "org/setApiTokenPaused" => tokens::pause,
    "org/rotateApiToken" => tokens::rotate,
    "org/revokeApiToken" => tokens::revoke,
    "org/createCiTrust" => tokens::trust_ci,
    "org/deleteCiTrust" => tokens::distrust_ci,
    "instance-members/addUserToOrganization" => members::add_to,
    "instance-members/setOrganizationMemberRole" => members::set_role_in,
    "instance-members/removeOrganizationMember" => members::remove_from,
    "email/saveEmailSettings" => instance::save_email,
    "email/removeEmailSettings" => instance::remove_email,
    "email/sendTestEmail" => instance::test_email,
    "email/createPasswordResetLink" => instance::reset_link,
    "branding/saveBranding" => instance::save_branding,
    "branding/uploadBrandImage" => instance::upload_brand_image,
    "branding/removeBrandImage" => instance::remove_brand_image,
    "branding/resetBranding" => instance::reset_branding,
    "instance/saveInstanceBackupSettings" => instance::save_backup_settings,
    "instance/startInstanceBackup" => instance::start_backup,
    "instance/revealEncryptionKey" => instance::reveal_key,
    "instance/checkUpdatesNow" => instance::check_updates,
    "instance/saveUpdateSettings" => instance::save_updates,
    "instance/startSelfUpdate" => instance::start_update,
    "tags/createTag" => tags::create,
    "tags/updateTag" => tags::update,
    "tags/deleteTag" => tags::delete,
    "tags/rotateTagHook" => tags::rotate_hook,
    "tags/saveServiceTags" => tags::save_of_service,
    "projects/createProject" => projects::create,
    "projects/updateProject" => projects::update,
    "projects/createEnvironment" => projects::create_environment,
    "projects/saveCanvasPositions" => projects::save_canvas,
    "projects/resetCanvasLayout" => projects::reset_canvas,
    "deploy-rules/saveDeployRules" => projects::save_deploy_rules,
    "deploy-rules/setServiceApproval" => projects::set_service_approval,
    "limits/saveOrgLimits" => organizations::save_limits,
    "limits/saveDefaultOrgLimits" => organizations::save_default_limits,
}

/// Whether this server runs the action a path names.
/// POST /api/app/actions/{module}/{name}.
pub async fn answer(State(app): State<Shared>, Path((module, name)): Path<(String, String)>, headers: HeaderMap, body: Bytes) -> Response {
    let name = format!("{module}/{name}");
    let error = |status: StatusCode, message: &str| (status, Json(json!({ "error": message }))).into_response();
    // JSON only, and from this site: another one can neither send this kind nor name itself us.
    if !headers.get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("application/json")) {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Send JSON.");
    }
    if let Err(refused) = check_origin(&app, &headers).await {
        return refused.into_response();
    }
    let Ok(args) = serde_json::from_slice::<Vec<Value>>(&body) else { return error(StatusCode::BAD_REQUEST, "The arguments are not a JSON list.") };
    let call = Call { app, headers, args, cookies: Mutex::default() };
    let Some(done) = run(&name, &call).await else { return error(StatusCode::NOT_FOUND, "Not found") };
    let result = match done {
        // The wall's page reads the answer itself.
        Ok(data) if name == "gate/guestSignIn" => data,
        Ok(data) => json!({ "ok": true, "data": data }),
        Err(Failure::Told(message)) => json!({ "ok": false, "error": message }),
        Err(Failure::Go(page)) => return Json(json!({ "redirect": page })).into_response(),
        Err(Failure::Internal(e)) => {
            tracing::error!("[action] {name}: {e:#}");
            json!({ "ok": false, "error": "Something went wrong while saving. Check the server logs for details." })
        }
    };
    let mut res = Json(json!({ "result": result })).into_response();
    res.headers_mut().extend(call.cookies.into_inner().unwrap_or_default());
    res
}
