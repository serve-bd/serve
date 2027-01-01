//! The routes of /api/v1 that do more than run one action (see `table` for those).

mod backups;
mod console;
mod databases;
mod deploys;
mod infra;
mod networks;
mod org;
mod projects;
mod services;
mod status;

pub use self::backups::file as backup_file;

use serde_json::Value;

use super::router::{Done, Req};

macro_rules! routes {
    ($($key:literal => $to:path,)*) => {
        #[cfg(test)]
        pub const KEYS: &[&str] = &[$($key),*];

        pub async fn run(key: &str, c: &Req) -> Option<Done> {
            Some(match key {
                $($key => Box::pin($to(c)).await,)*
                _ => return None,
            })
        }
    };
}

/// An object with the fields of another over its own.
fn over(mut base: Value, more: &Value) -> Value {
    if let (Some(base), Some(more)) = (base.as_object_mut(), more.as_object()) {
        base.extend(more.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    base
}

/// The answer of an action that says nothing.
fn or_ok(v: Value) -> Value {
    if v.is_null() { serde_json::json!({ "ok": true }) } else { v }
}

routes! {
    "PATCH /members/{memberId}" => org::change_member,
    "PUT /roles/{roleId}" => org::save_role,
    "POST /tokens" => org::create_token,
    "PATCH /tokens/{tokenId}" => org::pause_token,
    "DELETE /tokens/{tokenId}" => org::revoke_token,
    "POST /tokens/{tokenId}/rotate" => org::rotate_token,
    "POST /projects" => projects::create,
    "PATCH /projects/{projectId}" => projects::update,
    "PUT /projects/{projectId}/variables" => projects::save_variables,
    "GET /projects/{projectId}/deploy-rules" => projects::rules,
    "PATCH /projects/{projectId}/deploy-rules" => projects::save_rules,
    "POST /projects/{projectId}/environments" => projects::create_environment,
    "PUT /environments/{environmentId}/variables" => projects::save_environment_variables,
    "GET /environments/{environmentId}/kept-data" => projects::kept_data,
    "DELETE /kept-data/{kind}/{keptId}" => projects::delete_kept,
    "POST /services/move" => projects::move_services,
    "PUT /variables" => projects::save_organization_variables,
    "PUT /servers/{serverId}/variables" => projects::save_server_variables,
    "POST /deployments/{deploymentId}/approve" => projects::approve,
    "POST /deployments/{deploymentId}/reject" => projects::reject,
    "POST /environments/{environmentId}/stacks/plan" => projects::plan_stack,
    "POST /environments/{environmentId}/stacks/up" => projects::stack_up,
    "GET /environments/{environmentId}/stacks/export" => projects::export_stack,
    "POST /services" => services::create,
    "PATCH /services/{serviceId}" => services::update,
    "POST /services/{serviceId}/deploy" => deploys::deploy,
    "POST /services/{serviceId}/deploy/upload" => deploys::upload,
    "POST /serve-json/validate" => services::validate,
    "GET /services/{serviceId}/proxy" => services::proxy,
    "PATCH /services/{serviceId}/proxy" => services::save_proxy,
    "PUT /services/{serviceId}/preview-database" => services::preview_database,
    "GET /services/{serviceId}/approval" => services::approval,
    "PUT /services/{serviceId}/approval" => services::set_approval,
    "POST /services/redeploy" => services::redeploy,
    "POST /services/{serviceId}/move" => services::move_to,
    "POST /services/{serviceId}/webhook-secret" => services::webhook_secret,
    "GET /services/{serviceId}/compose/mounts" => services::mounts,
    "PUT /services/{serviceId}/compose/mounts/{name}" => services::save_mounts,
    "DELETE /previews/{previewId}" => services::remove_preview,
    "PUT /services/{serviceId}/variables" => services::save_variables,
    "PATCH /services/{serviceId}/variables" => services::change_variables,
    "PUT /services/{serviceId}/replicas/{replica}/variables" => services::save_replica_variables,
    "GET /services/{serviceId}/env" => services::env,
    "PATCH /services/{serviceId}/env" => services::change_variables,
    "PATCH /domains/{domainId}" => services::change_domain,
    "GET /services/{serviceId}/backups" => backups::list,
    "GET /backups/{backupId}/contents" => backups::contents,
    "GET /backups/{backupId}/download" => backups::download,
    "POST /services/{serviceId}/backups/import" => backups::import,
    "GET /services/{serviceId}/backups/settings" => backups::settings,
    "PATCH /services/{serviceId}/backups/settings" => backups::save_settings,
    "GET /services/{serviceId}/compose-backups" => backups::of_stack,
    "PUT /services/{serviceId}/compose-backups/{key}" => backups::save_of_stack,
    "GET /services/{serviceId}/request-log" => services::request_log,
    "GET /services/{serviceId}/request-log/settings" => services::request_log_settings,
    "PATCH /services/{serviceId}/request-log/settings" => services::save_request_log,
    "GET /services/{serviceId}/scan" => services::scan,
    "GET /services/{serviceId}/logs" => console::logs,
    "GET /services/{serviceId}/logs/removed" => console::removed_logs,
    "GET /services/{serviceId}/containers" => console::containers,
    "GET /services/{serviceId}/exec" => console::targets,
    "POST /services/{serviceId}/exec" => console::exec,
    "POST /services/{serviceId}/terminal" => console::open,
    "GET /services/{serviceId}/terminal/{sessionId}" => console::output,
    "POST /services/{serviceId}/terminal/{sessionId}" => console::input,
    "DELETE /services/{serviceId}/terminal/{sessionId}" => console::close,
    "POST /servers/{serverId}/terminal" => console::open_on_server,
    "GET /servers/{serverId}/terminal/{sessionId}" => console::output,
    "POST /servers/{serverId}/terminal/{sessionId}" => console::input,
    "DELETE /servers/{serverId}/terminal/{sessionId}" => console::close,
    "GET /servers/{serverId}/files" => console::files,
    "POST /servers/{serverId}/files" => console::change_files,
    "GET /servers/{serverId}/files/content" => console::download,
    "PUT /servers/{serverId}/files/content" => console::upload,
    "GET /services/{serviceId}/files" => console::files,
    "POST /services/{serviceId}/files" => console::change_files,
    "GET /services/{serviceId}/files/content" => console::download,
    "PUT /services/{serviceId}/files/content" => console::upload,
    "GET /services/{serviceId}/connection" => databases::connection,
    "PATCH /services/{serviceId}/database" => databases::update,
    "GET /services/{serviceId}/database/replicas" => databases::replicas,
    "PUT /services/{serviceId}/database/pooler" => databases::pooler,
    "GET /services/{serviceId}/branches" => databases::branches,
    "DELETE /branches/{branchId}" => databases::delete_branch,
    "POST /services/{serviceId}/data/query" => databases::query,
    "GET /services/{serviceId}/tasks" => databases::tasks,
    "PATCH /tasks/{taskId}" => databases::change_task,
    "GET /tasks/{taskId}/runs" => databases::runs,
    "GET /services/{serviceId}/monitor" => databases::monitor,
    "GET /metrics" => infra::metrics,
    "DELETE /servers/{serverId}" => infra::delete_server,
    "GET /servers/{serverId}/os-updates" => infra::os_updates,
    "GET /proxy/custom-config" => infra::proxy_config,
    "GET /servers/{serverId}/proxy/files" => infra::proxy_files,
    "PUT /servers/{serverId}/proxy/files/{name}" => infra::save_proxy_file,
    "DELETE /servers/{serverId}/proxy/files/{name}" => infra::delete_proxy_file,
    "GET /servers/{serverId}/proxy/history" => infra::proxy_history,
    "GET /ssh-keys" => infra::ssh_keys,
    "GET /certificates" => infra::certificates,
    "GET /registries" => infra::registries,
    "GET /s3-destinations" => infra::storages,
    "GET /notification-channels" => infra::channels,
    "POST /notification-channels" => infra::create_channel,
    "GET /notification-channels/types" => infra::channel_types,
    "PUT /notification-channels/{channelId}" => infra::update_channel,
    "GET /secret-providers" => infra::secret_providers,
    "GET /cloudflare/accounts" => infra::dns_accounts,
    "GET /cloudflare/accounts/{accountId}/zones" => infra::zones,
    "GET /cloudflare/accounts/{accountId}/zones/{zoneId}/dns" => infra::records,
    "PUT /cloudflare/accounts/{accountId}/zones/{zoneId}/dns" => infra::save_record,
    "PATCH /cloudflare/accounts/{accountId}/zones/{zoneId}/settings" => infra::zone_settings,
    "GET /git/credentials" => infra::git_credentials,
    "GET /templates" => infra::templates,
    "GET /templates/{templateId}" => infra::template,
    "DELETE /templates/{templateId}" => infra::delete_template,
    "GET /instance/updates" => infra::updates,
    "GET /instance/backups" => infra::instance_backups,
    "GET /tailscale/tailnets" => networks::tailnets,
    "PATCH /tailscale/tailnets/{tailnetId}" => networks::change_tailnet,
    "DELETE /tailscale/tailnets/{tailnetId}" => networks::remove_tailnet,
    "GET /servers/{serverId}/tailscale" => networks::server_tailscale,
    "POST /servers/{serverId}/tailscale/join-command" => networks::join_command,
    "POST /servers/{serverId}/tailscale/connect" => networks::connect,
    "GET /cloudflare/accounts/{accountId}/tunnels" => networks::tunnels,
    "DELETE /cloudflare/accounts/{accountId}/tunnels/{tunnelId}" => networks::delete_tunnel,
    "GET /private-networks" => networks::list,
    "POST /private-networks" => networks::create,
    "PATCH /private-networks/{networkId}" => networks::rename,
    "DELETE /private-networks/{networkId}" => networks::delete,
    "PUT /private-networks/{networkId}/members" => networks::set_member,
    "GET /log-drains" => infra::drains,
    "POST /log-drains" => infra::create_drain,
    "PUT /log-drains/{drainId}" => infra::update_drain,
    "GET /status-pages" => status::list,
    "POST /status-pages" => status::create,
    "GET /status-pages/{pageId}" => status::one,
    "PATCH /status-pages/{pageId}" => status::update,
    "DELETE /status-pages/{pageId}" => status::delete,
    "PUT /status-pages/{pageId}/domain" => status::set_domain,
    "PUT /status-pages/{pageId}/visibility" => status::set_visibility,
    "PUT /status-pages/{pageId}/subscriptions" => status::set_subscriptions,
    "GET /status-pages/{pageId}/components" => status::components,
    "POST /status-pages/{pageId}/components" => status::add_component,
    "PUT /status-pages/{pageId}/components/order" => status::order_components,
    "PATCH /status-pages/{pageId}/components/{componentId}" => status::change_component,
    "DELETE /status-pages/{pageId}/components/{componentId}" => status::remove_component,
    "GET /status-pages/{pageId}/incidents" => status::notices,
    "POST /status-pages/{pageId}/incidents" => status::create_notice,
    "POST /status-pages/{pageId}/incidents/{incidentId}/updates" => status::add_update,
    "PATCH /status-pages/{pageId}/incidents/{incidentId}" => status::change_notice,
    "DELETE /status-pages/{pageId}/incidents/{incidentId}" => status::delete_notice,
    "GET /status-pages/{pageId}/subscribers" => status::subscribers,
    "DELETE /status-pages/{pageId}/subscribers/{subscriberId}" => status::remove_subscriber,
}
