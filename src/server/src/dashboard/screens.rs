//! Integrations, the account and some settings: pages that the web app reads from /api/app/page. The answer has the
//! properties of each part of the page, by its name.

use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::future::join_all;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgPool, types::Json as Jsonb};
use std::sync::LazyLock;

use super::{instance::InstanceAdmin, servers::for_organization};
use crate::{
    Shared,
    access::{permissions::Permission, session::Member, visitor},
    actions::settings::find_public_ip,
    ai,
    api::{iso_text, org::organization_roles},
    common::{
        error::{Answer, Error, Result},
        settings,
    },
    domains::dns::Client,
    git, instance,
    machine::LOCAL,
    mesh,
    notify::{self, Channel},
    proxy,
    servers::join::port as tunnel_port,
    sign_in, tailscale,
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/account", get(account))
        .route("/agent", get(agent))
        .route("/ai", get(ai_providers))
        .route("/cloudflare", get(cloudflare))
        .route("/cloudflare-account/{id}", get(cloudflare_account))
        .route("/cloudflare-zone/{account}/{zone}", get(cloudflare_zone))
        .route("/dns", get(dns))
        .route("/git", get(git_providers))
        .route("/log-drains", get(log_drains))
        .route("/channel/{id}", get(channel))
        .route("/new-channel/{kind}", get(new_channel))
        .route("/secrets", get(secrets))
        .route("/tailscale", get(tailnets))
        .route("/security", get(security))
        .route("/sign-in", get(sign_in_settings))
        .route("/updates", get(updates))
        .route("/targets", get(targets))
        .route("/onboarding", get(onboarding))
}

fn not_found() -> Error {
    Error::Status(StatusCode::NOT_FOUND, "Page not found".into())
}

fn manage(me: &Member) -> Result<()> {
    me.need(Permission::IntegrationsManage)
}

/* Account */

#[derive(Deserialize)]
struct Came {
    error: Option<String>,
    reauth: Option<String>,
}

async fn account(State(app): State<Shared>, me: Member, headers: HeaderMap, Query(came): Query<Came>) -> Answer {
    let db = &app.db;
    let (two_factor, has_password, public_ip): (bool, bool, Option<String>) = sqlx::query_as(
        "select u.two_factor_enabled, exists (select 1 from account where user_id = u.id and provider_id = 'credential'), (select public_ip from server where is_local limit 1)
         from \"user\" u where u.id = $1",
    )
    .bind(&me.user.id)
    .fetch_one(db)
    .await?;
    let passkeys: Vec<(String, Option<String>, Option<DateTime<Utc>>, bool)> =
        sqlx::query_as("select id, name, created_at, backed_up from passkey where user_id = $1 order by created_at, id").bind(&me.user.id).fetch_all(db).await?;
    let saved = settings::get(db, "signIn").await?.unwrap_or_default();
    let can_email = settings::email_configured(db).await?;
    // Passkeys belong to the address that they are made on: the one that this page was opened at.
    let host = ["x-forwarded-host", "host"].iter().find_map(|h| headers.get(*h)?.to_str().ok()).unwrap_or_default().split(',').next().unwrap_or_default().trim().to_owned();
    let own = url::Url::parse(&own_url()).ok();
    let port = own.as_ref().and_then(|u| Some(format!(":{}", u.port()?))).unwrap_or_default();
    let mut hosts: Vec<String> = own.and_then(|u| Some(format!("{}{port}", u.host_str()?))).into_iter().collect();
    hosts.extend(settings::text(db, "dashboardDomain").await?);
    hosts.extend(public_ip.map(|ip| format!("{ip}{port}")));
    hosts.sort();
    let host = if hosts.contains(&host) { host } else { hosts.first().cloned().unwrap_or(host) };
    let hostname = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host.as_str(), |(h, _)| h);
    let failed = came.reauth.as_deref() == Some("failed");
    Ok(Json(json!({
        "view": {
            "user": { "name": me.user.name, "email": me.user.email, "twoFactorEnabled": two_factor },
            "providers": sign_in::active_providers(&saved),
            // A failed "Confirm it's you" comes back with ?reauth=failed; other errors are from linking.
            "linkError": came.error.as_ref().filter(|_| !failed),
            "reauthError": failed.then(|| came.error.clone().unwrap_or_default()),
            "hasPassword": has_password,
            "canEmailPasswordLink": can_email && saved["passwordEnabled"] != false,
        },
        "passkeys": {
            "passkeys": passkeys.into_iter().map(|(id, name, at, backed_up)| json!({ "id": id, "name": name, "createdAt": at.map(iso_text), "backedUp": backed_up })).collect::<Vec<_>>(),
            "hostname": hostname,
            "allowed": sign_in::password_allowed(&app).await?,
            "email": me.user.email,
        },
    })))
}

/// Where Serve was installed to answer.
fn own_url() -> String {
    std::env::var("BETTER_AUTH_URL").unwrap_or_else(|_| "http://localhost:3000".into())
}

/* AI */

async fn agent(State(app): State<Shared>, me: Member) -> Answer {
    me.need(Permission::AgentUse)?;
    let (choices, first) = ai::chats::choices(&app.db, &me.org.id).await?;
    Ok(Json(json!({ "agent": { "choices": choices, "first": first, "isAdmin": me.is_admin } })))
}

async fn ai_providers(State(app): State<Shared>, me: Member) -> Answer {
    // The keys and the bill are the whole organization's.
    me.need_everywhere(Permission::IntegrationsManage)?;
    if !me.is_admin {
        return Err(Error::Missing { message: "Your role cannot open this page.".into(), missing: vec![Permission::IntegrationsManage.id()] });
    }
    Ok(Json(json!({ "view": ai::settings_page(&app, &me).await? })))
}

/* Cloudflare and other DNS */

#[derive(FromRow)]
struct Account {
    id: String,
    name: String,
    credential_id: String,
    cf_account_id: Option<String>,
    name_from_cloudflare: bool,
    oauth: bool,
}

impl Account {
    /// How it is connected, and who shares its login.
    fn summary(&self, all: &[Self]) -> Value {
        json!({
            "id": self.id, "name": self.name, "cfAccountId": self.cf_account_id, "oauth": self.oauth, "error": null,
            // The others on the same login: they renew, break and connect again together.
            "sharedWith": all.iter().filter(|o| o.credential_id == self.credential_id && o.id != self.id).map(|o| &o.name).collect::<Vec<_>>(),
        })
    }

    async fn all(app: &Shared, organization_id: &str) -> Result<Vec<Self>> {
        let mut all: Vec<Self> = sqlx::query_as(
            "select a.id, a.name, a.credential_id, a.cf_account_id, a.name_from_cloudflare, coalesce(c.auth_type = 'oauth', false) as oauth
             from cloudflare_account a left join cloudflare_credential c on c.id = a.credential_id where a.organization_id = $1 and a.provider = 'cloudflare' order by a.name",
        )
        .bind(organization_id)
        .fetch_all(&app.db)
        .await?;
        // An account that was renamed at Cloudflare has its new name here: each login is asked once.
        let mut logins: HashMap<String, String> = HashMap::new();
        for a in all.iter().filter(|a| a.name_from_cloudflare && a.cf_account_id.is_some()) {
            logins.entry(a.credential_id.clone()).or_insert_with(|| a.id.clone());
        }
        let found = join_all(logins.into_iter().map(async |(login, id)| {
            let listed = async { Client::of_account(app, &id).await?.ask(reqwest::Method::GET, "/accounts?per_page=50", None).await }.await.unwrap_or_default();
            (login, listed)
        }))
        .await;
        for (login, listed) in found {
            for a in all.iter_mut().filter(|a| a.credential_id == login && a.name_from_cloudflare) {
                let name = listed.as_array().into_iter().flatten().find(|l| l["id"].as_str() == a.cf_account_id.as_deref()).and_then(|l| l["name"].as_str());
                if let Some(name) = name.filter(|n| !n.is_empty() && *n != a.name) {
                    sqlx::query("update cloudflare_account set name = $2 where id = $1").bind(&a.id).bind(name).execute(&app.db).await?;
                    a.name = name.into();
                }
            }
        }
        Ok(all)
    }

    /// Its zones as Cloudflare tells them, or why not.
    async fn zones(&self, app: &Shared) -> std::result::Result<Vec<Value>, String> {
        async { Client::of_account(app, &self.id).await?.shown_zones().await }.await.map_err(|e| format!("{e:#}"))
    }

    /// Everything that its page shows: its domains, the servers and its tunnels.
    async fn page(&self, app: &Shared, organization_id: &str, all: &[Self]) -> Result<Map<String, Value>> {
        let db = &app.db;
        let mut account = self.summary(all);
        let zones = self.zones(app).await.unwrap_or_else(|why| {
            account["error"] = why.into();
            vec![]
        });
        // One for each server: apps' shared tunnels show in their app's settings.
        let mut tunnels: Vec<Value> = sqlx::query_scalar(
            "select json_build_object('id', id, 'accountId', cloudflare_account_id, 'serverId', server_id, 'name', name, 'cfTunnelId', cf_tunnel_id, 'status', status,
               'statusMessage', status_message, 'createdAt', created_at, 'updatedAt', updated_at, 'domains', array(
                 select json_build_object('hostname', d.hostname, 'service', json_build_object('name', s.name, 'href', '/projects/' || s.project_id || '/services/' || s.id || '/domains'))
                 from domain d join service s on s.id = d.service_id where d.tunnel_id = t.id order by d.hostname))
             from cloudflare_tunnel t where organization_id = $1 and cloudflare_account_id = $2 and service_id is null order by created_at, id",
        )
        .bind(organization_id)
        .bind(&self.id)
        .fetch_all(db)
        .await?;
        if let (Some(id), Some(domain)) = (settings::text(db, "dashboardTunnelId").await?, settings::text(db, "dashboardDomain").await?)
            && let Some(Value::Array(domains)) = tunnels.iter_mut().find(|t| t["id"] == *id).map(|t| &mut t["domains"])
        {
            domains.insert(0, json!({ "hostname": domain, "service": null }));
        }
        let zones: Vec<Value> = zones.iter().map(|z| json!({ "id": z["id"], "name": z["name"], "status": z["status"], "plan": z["plan"]["name"] })).collect();
        let servers: Vec<Value> =
            for_organization(db, organization_id).await?.into_iter().map(|s| json!({ "id": s.id, "name": s.name, "isLocal": s.is_local, "status": s.status })).collect();
        let page = json!({ "account": account, "zones": zones, "servers": servers, "tunnels": tunnels, "isAdmin": true, "oauth": crate::cloudflare::client_id().is_some() });
        Ok(page.as_object().cloned().unwrap_or_default())
    }
}

async fn cloudflare(State(app): State<Shared>, me: Member) -> Answer {
    manage(&me)?;
    let all = Account::all(&app, &me.org.id).await?;
    // Most organizations have one account: the page is that account's page, without a list to click through.
    if let [only] = &all[..] {
        let mut page = only.page(&app, &me.org.id, &all).await?;
        page.insert("single".into(), true.into());
        return Ok(Json(json!({ "account": page, "accounts": null })));
    }
    let tunnels: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>("select cloudflare_account_id, count(*) from cloudflare_tunnel where organization_id = $1 group by 1")
        .bind(&me.org.id)
        .fetch_all(&app.db)
        .await?
        .into_iter()
        .collect();
    // Each account is asked for its domains: the count, and whether Serve can still reach it.
    let accounts = join_all(all.iter().map(async |a| {
        let mut shown = a.summary(&all);
        match a.zones(&app).await {
            Ok(zones) => shown["zoneCount"] = zones.len().into(),
            Err(why) => {
                shown["error"] = why.into();
                shown["zoneCount"] = 0.into();
            }
        }
        shown["tunnelCount"] = tunnels.get(&a.id).copied().unwrap_or(0).into();
        shown
    }))
    .await;
    Ok(Json(json!({ "account": null, "accounts": { "accounts": accounts, "isAdmin": true, "oauth": crate::cloudflare::client_id().is_some() } })))
}

async fn cloudflare_account(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    manage(&me)?;
    let all = Account::all(&app, &me.org.id).await?;
    let found = all.iter().find(|a| a.id == id).ok_or_else(not_found)?;
    // With one account, the Cloudflare page itself is that account's page.
    if all.len() == 1 {
        return Err(Error::go("/integrations/cloudflare"));
    }
    Ok(Json(json!({ "account": found.page(&app, &me.org.id, &all).await? })))
}

async fn cloudflare_zone(State(app): State<Shared>, me: Member, Path((id, zone_id)): Path<(String, String)>) -> Answer {
    manage(&me)?;
    let account: Option<String> = sqlx::query_scalar("select name from cloudflare_account where id = $1 and organization_id = $2 and provider = 'cloudflare'")
        .bind(&id)
        .bind(&me.org.id)
        .fetch_optional(&app.db)
        .await?;
    let account = account.ok_or_else(not_found)?;
    let c = Client::of_account(&app, &id).await?;
    let path = format!("/zones/{}", crate::common::net::component(&zone_id));
    let shown = c.ask(reqwest::Method::GET, &path, None).await.map_err(|_| not_found())?;
    let zone = c.zone(&zone_id).await?.ok_or_else(not_found)?;
    let setting = async |name: &str| c.ask(reqwest::Method::GET, &format!("{path}/settings/{name}"), None).await.ok().map(|v| v["value"].clone());
    let (records, ssl, https) = tokio::join!(c.shown_records(&zone, None, None), setting("ssl"), setting("always_use_https"));
    let server_ip: Option<String> = sqlx::query_scalar("select public_ip from server where is_local limit 1").fetch_optional(&app.db).await?.flatten();
    let name = shown["name"].as_str().unwrap_or_default();
    let plan = shown["plan"]["name"].as_str().filter(|p| !p.is_empty()).map(|p| format!(" · {p}")).unwrap_or_default();
    Ok(Json(json!({
        "header": {
            "title": name,
            "description": format!("Cloudflare zone · {}{plan}", shown["status"].as_str().unwrap_or_default()),
            "breadcrumbs": [{ "label": "Cloudflare", "href": "/integrations/cloudflare" }, { "label": account, "href": format!("/integrations/cloudflare/{id}") }],
        },
        "zone": {
            "accountId": id, "zone": { "id": shown["id"], "name": name, "nameServers": shown["name_servers"] }, "records": records?,
            "sslMode": ssl, "alwaysHttps": https.map(|v| v == "on"), "serverIp": server_ip, "isAdmin": true,
        },
    })))
}

async fn dns(State(app): State<Shared>, me: Member) -> Answer {
    manage(&me)?;
    let rows: Vec<(String, String, String, DateTime<Utc>, i64)> = sqlx::query_as(
        "select id, name, provider, created_at, (select count(*) from domain d where d.cloudflare_account_id = a.id) from cloudflare_account a
         where organization_id = $1 and provider <> 'cloudflare' order by name",
    )
    .bind(&me.org.id)
    .fetch_all(&app.db)
    .await?;
    let accounts = join_all(rows.into_iter().map(async |(id, name, provider, at, used)| {
        let found = async { Client::of_account(&app, &id).await?.zones().await }.await;
        let (zones, error) = match found {
            Ok(zones) => (zones.iter().map(|z| json!({ "name": z.name, "active": z.active })).collect(), None),
            Err(e) => (vec![], Some(format!("{e:#}"))),
        };
        json!({ "id": id, "name": name, "provider": provider, "used": used, "createdAt": iso_text(at), "zones": zones, "error": error })
    }))
    .await;
    Ok(Json(json!({ "view": { "accounts": accounts } })))
}

/* Git */

async fn git_providers(State(app): State<Shared>, me: Member) -> Answer {
    #[derive(FromRow)]
    struct Login {
        id: String,
        name: String,
        provider: String,
        secret: String,
        public_info: Option<String>,
        oauth_app_id: Option<String>,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    }
    #[derive(FromRow)]
    struct OauthApp {
        id: String,
        provider: String,
        name: String,
        base_url: String,
        group_path: Option<String>,
        created_at: DateTime<Utc>,
    }
    manage(&me)?;
    let logins: Vec<Login> = sqlx::query_as(
        "select id, name, provider, secret, public_info, oauth_app_id, created_at, updated_at from git_credential where organization_id = $1 order by created_at desc",
    )
    .bind(&me.org.id)
    .fetch_all(&app.db)
    .await?;
    let apps: Vec<OauthApp> = sqlx::query_as("select id, provider, name, base_url, group_path, created_at from git_oauth_app where organization_id = $1 order by created_at desc")
        .bind(&me.org.id)
        .fetch_all(&app.db)
        .await?;
    let apps: Vec<Value> = apps
        .into_iter()
        .map(|a| {
            let login = logins.iter().find(|l| l.oauth_app_id.as_ref() == Some(&a.id));
            json!({
                "id": a.id, "provider": a.provider, "name": a.name, "baseUrl": a.base_url, "groupPath": a.group_path, "createdAt": iso_text(a.created_at),
                "connection": login.map(|l| json!({ "login": l.public_info, "connectedAt": iso_text(l.updated_at) })),
            })
        })
        .collect();
    // Logins through OAuth are shown with their app.
    let credentials: Vec<Value> = logins
        .iter()
        .filter(|l| l.oauth_app_id.is_none())
        .map(|l| {
            let is_app = l.provider == "github-app";
            let secret: Value = app.cipher.decrypt(&l.secret).filter(|_| is_app).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            let shown = is_app.then(|| {
                json!({
                    "slug": secret["slug"], "account": secret["account"], "installed": secret["installationId"].as_i64().is_some_and(|i| i > 0),
                    "settingsUrl": format!("https://github.com/settings/apps/{}", secret["slug"].as_str().unwrap_or_default()),
                })
            });
            json!({ "id": l.id, "name": l.name, "provider": l.provider, "publicInfo": l.public_info.as_ref().filter(|_| !is_app), "createdAt": iso_text(l.created_at), "app": shown })
        })
        .collect();
    let base = settings::public_base_url(&app.db).await?;
    let oauth = match git::oauth_base(&app).await? {
        Ok(url) => json!({ "url": url, "ok": true }),
        Err(why) => json!({ "url": base, "ok": false, "error": why }),
    };
    Ok(Json(json!({ "view": {
        "isAdmin": true, "isInstanceAdmin": me.is_instance_admin, "credentials": credentials, "baseUrl": base, "publicUrl": git::is_public(&base), "oauthApps": apps, "oauthBase": oauth,
    } })))
}

/* Logs, channels and secrets */

async fn log_drains(State(app): State<Shared>, me: Member) -> Answer {
    // Drains cover every project: members who see some do not manage them.
    me.need_everywhere(Permission::IntegrationsManage)?;
    let all = super::log_drains(&app.db, &app.cipher, &me.org.id, true).await?;
    Ok(Json(json!({ "view": { "drains": all["drains"], "projects": all["projects"] } })))
}

/// Projects with their environments, and those with their services when asked.
async fn projects(db: &PgPool, organization_id: &str, with_services: bool) -> Result<Value> {
    let services = if with_services {
        ", 'services', array(select json_build_object('id', s.id, 'name', s.name) from service s where s.environment_id = e.id and s.preview_pr is null order by s.name)"
    } else {
        ""
    };
    let sql = format!(
        "select coalesce(json_agg(json_build_object('id', p.id, 'name', p.name, 'environments',
           array(select json_build_object('id', e.id, 'name', e.name{services}) from environment e where e.project_id = p.id order by e.created_at, e.id)) order by p.name), '[]')
         from project p where p.organization_id = $1"
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(organization_id).fetch_one(db).await?)
}

/// What the editor of a channel needs beside the channel.
async fn editor(app: &Shared, me: &Member, kind: &str, mut own: Value) -> Answer {
    let has_servers: bool = sqlx::query_scalar("select exists (select 1 from server where owner_organization_id = $1)").bind(&me.org.id).fetch_one(&app.db).await?;
    own["kind"] = kind.into();
    own["isAdmin"] = true.into();
    own["isRoot"] = me.is_root.into();
    own["hasServers"] = has_servers.into();
    own["emailReady"] = (kind != "email" || settings::email_configured(&app.db).await?).into();
    own["tree"] = projects(&app.db, &me.org.id, true).await?;
    Ok(Json(json!({ "view": own })))
}

async fn channel(State(app): State<Shared>, me: Member, Path(id): Path<String>) -> Answer {
    manage(&me)?;
    let c = Channel::find(&app.db, &me.org.id, &id).await?.ok_or_else(not_found)?;
    let shown: (Value, String, i32, Option<Value>, Option<Value>, Option<Value>) =
        sqlx::query_as("select to_jsonb(events), min_severity, throttle_minutes, scope, quiet_hours, template from notification_channel where id = $1")
            .bind(&id)
            .fetch_one(&app.db)
            .await?;
    // Secrets never go back to the browser; the form shows that one is saved.
    let is_secret = |k: &str| notify::provider(&c.kind).is_some_and(|p| p.fields.iter().any(|f| f.secret && f.key == k));
    let stored = c.settings(&app).unwrap_or_default();
    let config: Map<String, Value> = stored.iter().filter(|(k, _)| !is_secret(k)).map(|(k, v)| (k.clone(), json!(v))).collect();
    let saved: Vec<&String> = stored.iter().filter(|(k, v)| is_secret(k) && v.as_str().is_some_and(|v| !v.is_empty())).map(|(k, _)| k).collect();
    let (events, min_severity, throttle, scope, quiet, template) = shown;
    let initial = json!({
        "name": c.name, "config": config, "events": events, "scope": scope, "minSeverity": min_severity, "quietHours": quiet, "throttleMinutes": throttle, "template": template,
    });
    editor(&app, &me, &c.kind, json!({ "channelId": c.id, "savedSecrets": saved, "initial": initial })).await
}

async fn new_channel(State(app): State<Shared>, me: Member, Path(kind): Path<String>) -> Answer {
    let p = notify::provider(&kind).ok_or_else(not_found)?;
    manage(&me)?;
    // It starts with the problems.
    let events: Vec<&String> = notify::catalog()
        .events
        .iter()
        .filter(|e| e.severity != "info" && (me.is_root || !(e.id.starts_with("instance.") || e.id.starts_with("server."))))
        .map(|e| &e.id)
        .collect();
    let config: Map<String, Value> = p.fields.iter().filter(|f| f.select).filter_map(|f| Some((f.key.clone(), json!(f.options.first()?)))).collect();
    let initial = json!({ "name": p.label, "config": config, "events": events, "scope": null, "minSeverity": "info", "quietHours": null, "throttleMinutes": 0, "template": null });
    editor(&app, &me, &p.id, json!({ "channelId": null, "savedSecrets": [], "initial": initial })).await
}

async fn secrets(State(app): State<Shared>, me: Member) -> Answer {
    static USES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\$\{\{\s*secrets\.([^.\s}]+)\.").expect("the pattern is valid"));
    manage(&me)?;
    let db = &app.db;
    let rows: Vec<(String, String, String, Option<Value>, Option<Value>, DateTime<Utc>)> =
        sqlx::query_as("select id, name, kind, to_jsonb(config), to_jsonb(access), created_at from secret_provider where organization_id = $1 order by name")
            .bind(&me.org.id)
            .fetch_all(db)
            .await?;
    // Which services name each provider, read from their (encrypted) variables.
    let mut used: HashMap<String, Vec<Value>> = HashMap::new();
    if !rows.is_empty() {
        let vars: Vec<(String, String, String, String)> = sqlx::query_as(
            "select v.value, s.id, s.name, s.project_id from env_var v join service s on s.id = v.service_id join project p on p.id = s.project_id where p.organization_id = $1 order by s.name, s.id",
        )
        .bind(&me.org.id)
        .fetch_all(db)
        .await?;
        for (value, id, name, project) in vars {
            for c in USES.captures_iter(&app.cipher.decrypt(&value).unwrap_or_default()) {
                let list = used.entry(c[1].to_lowercase()).or_default();
                if !list.iter().any(|s| s["id"] == *id) {
                    list.push(json!({ "id": id, "name": name, "projectId": project }));
                }
            }
        }
    }
    let providers: Vec<Value> = rows
        .into_iter()
        .map(|(id, name, kind, config, access, at)| {
            let by = used.remove(&name).unwrap_or_default();
            json!({ "id": id, "name": name, "kind": kind, "config": config, "access": access, "createdAt": iso_text(at), "usedBy": by })
        })
        .collect();
    Ok(Json(json!({ "view": { "providers": providers, "projects": projects(db, &me.org.id, false).await? } })))
}

/* Tailscale */

async fn tailnets(State(app): State<Shared>, me: Member) -> Answer {
    // Servers join the instance's tailnet: its connection belongs to the Root organization.
    manage(&me)?;
    if !me.is_instance_admin {
        return Ok(Json(json!({ "view": null })));
    }
    // The page shows the tailnet as it is now, not as of the worker's last check.
    let old: bool = sqlx::query_scalar("select exists (select 1 from tailscale_tailnet where checked_at is null or checked_at < $1)")
        .bind(Utc::now() - TimeDelta::seconds(10))
        .fetch_one(&app.db)
        .await?;
    if old && let Err(e) = tailscale::sync(&app, None).await {
        tracing::warn!("[tailscale] {e:#}");
    }
    let servers: Vec<(String, String, bool, Option<Value>)> = sqlx::query_as("select id, name, is_local, tailscale from server order by created_at, id").fetch_all(&app.db).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select json_build_object('id', id, 'name', name, 'tailnet', tailnet, 'authType', auth_type, 'clientId', client_id, 'tag', tag, 'dnsSuffix', dns_suffix, 'error', error,
           'checkedAt', checked_at, 'createdAt', created_at) from tailscale_tailnet order by created_at, id",
    )
    .fetch_all(&app.db)
    .await?;
    let tailnets: Vec<Value> = rows
        .into_iter()
        .map(|mut t| {
            let of = servers.iter().filter_map(|(id, name, local, ts)| Some((id, name, ts.as_ref().filter(|ts| !local && ts["tailnetId"] == t["id"])?)));
            // One with a public address or a tunnel goes back to that when the tailnet is removed; the others cannot be reached.
            let list: Vec<Value> =
                of.map(|(id, name, ts)| json!({ "id": id, "name": name, "address": ts["address"], "online": ts["online"], "fallback": ts["only"] != true })).collect();
            t["servers"] = list.into();
            t
        })
        .collect();
    let local = servers.iter().find(|s| s.2).map(|(id, name, _, ts)| {
        let ts = ts.clone().unwrap_or_default();
        json!({ "id": id, "name": name, "tailnetId": ts["tailnetId"], "address": ts["address"], "dnsName": ts["dnsName"], "error": ts["error"] })
    });
    Ok(Json(json!({ "view": { "tailnets": tailnets, "local": local, "root": me.is_root } })))
}

/* Settings */

async fn security(State(app): State<Shared>, _: InstanceAdmin, headers: HeaderMap) -> Answer {
    let db = &app.db;
    let keys = ["dashboardDomain", "dashboardTunnelId", "dashboardHttps", "acmeEmail", "acmeStaging", "rootOrganizationId", "dashboardAllowlist", "apiEnabled", "apiRateLimit"];
    let s = settings::many(db, &keys.map(str::to_owned)).await?;
    let at = |k: &str| s.get(k).cloned().unwrap_or_default();
    let named = |k: &str| at(k).as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    let (domain, allowed) = (named("dashboardDomain"), at("dashboardAllowlist").as_array().cloned().unwrap_or_default());
    let mut checks = Vec::new();
    let mut add = |id: &str, title: String, status: &str, detail: String, to: Option<(&str, &str)>| {
        let mut c = json!({ "id": id, "title": title, "status": status, "detail": detail });
        if let Some((href, action)) = to {
            c["href"] = href.into();
            c["action"] = action.into();
        }
        checks.push(c);
    };
    match &domain {
        None => add(
            "dashboard-domain",
            "Dashboard has no domain".into(),
            "warn",
            "The dashboard is reached over plain HTTP on its port. Give it a domain so sign-ins travel over HTTPS.".into(),
            Some(("/settings", "Set domain")),
        ),
        // Cloudflare ends TLS at its edge; the tunnel itself is encrypted.
        Some(d) if named("dashboardTunnelId").is_some() => {
            add("dashboard-https", "Dashboard uses HTTPS".into(), "ok", format!("Served at https://{d} through a Cloudflare Tunnel."), None);
        }
        Some(d) if at("dashboardHttps") == false => add(
            "dashboard-https",
            "Dashboard domain is not using HTTPS".into(),
            "warn",
            format!("{d} is served without TLS. Passwords and sessions can be read on the network."),
            Some(("/settings", "Turn on HTTPS")),
        ),
        Some(d) => add("dashboard-https", "Dashboard uses HTTPS".into(), "ok", format!("Served at https://{d}."), None),
    }
    match named("acmeEmail") {
        None => add(
            "acme",
            "Let's Encrypt is not set up".into(),
            "warn",
            "Without an account email, Serve cannot issue or renew certificates automatically.".into(),
            Some(("/settings", "Add email")),
        ),
        Some(_) if at("acmeStaging") == true => {
            add("acme", "Let's Encrypt staging is on".into(), "warn", "New certificates are test certificates that browsers do not trust.".into(), Some(("/settings", "Turn off")));
        }
        Some(email) => add("acme", "Certificates renew automatically".into(), "ok", format!("Let's Encrypt account: {email}."), None),
    }
    let many = |n: usize| if n == 1 { "" } else { "s" };
    if let Some(root) = named("rootOrganizationId") {
        let admins: Vec<(String, bool)> =
            sqlx::query_as("select u.name, u.two_factor_enabled from member m join \"user\" u on u.id = m.user_id where m.organization_id = $1 and m.role in ('owner', 'admin') order by m.created_at, u.id")
                .bind(root)
                .fetch_all(db)
                .await?;
        let without: Vec<&str> = admins.iter().filter(|a| !a.1).map(|a| a.0.as_str()).collect();
        let n = without.len();
        if n > 0 {
            let detail = format!("Root admins control every organization and the host. Missing: {}.", without.join(", "));
            add("two-factor", format!("{n} server admin{} without two-factor", many(n)), "warn", detail, Some(("/account", "Set up yours")));
        } else {
            add("two-factor", "All server admins use two-factor".into(), "ok", format!("{} Root admin{} protected.", admins.len(), many(admins.len())), None);
        }
    }
    let n = allowed.len();
    if n > 0 {
        add("allowlist", "Dashboard access is limited by IP".into(), "ok", format!("{n} allowed address{} or range{}.", if n == 1 { "" } else { "es" }, many(n)), None);
    } else {
        let detail = if domain.is_some() { "Limit the dashboard domain to office or VPN addresses below." } else { "Set a dashboard domain to limit access by IP." };
        add("allowlist", "Anyone can open the dashboard sign-in".into(), "info", detail.into(), None);
    }
    let own = own_url();
    let own = own.trim_start_matches("https://").trim_start_matches("http://");
    add(
        "port",
        "Close the dashboard port once the domain works".into(),
        "info",
        format!("The dashboard also listens on its own port ({own}). After the domain works, block that port in your firewall and keep 80 and 443 open."),
        None,
    );
    add(
        "docker",
        "The dashboard controls Docker on this host".into(),
        "info",
        "The worker uses the Docker socket, which equals root access. Run the dashboard on a server dedicated to it and give admin roles carefully.".into(),
        None,
    );
    // Loopback means that the page was opened on the dashboard's port, where the list does not apply.
    let viewer = visitor::address(&app, &headers).await.filter(|ip| !ip.is_loopback());
    let or = |k: &str, default: Value| if at(k).is_null() { default } else { at(k) };
    Ok(Json(json!({ "view": {
        "checks": checks, "allowlist": allowed, "dashboardDomain": domain, "viewerIp": viewer,
        "api": { "enabled": or("apiEnabled", true.into()), "rateLimit": or("apiRateLimit", 200.into()) },
    } })))
}

async fn sign_in_settings(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    let db = &app.db;
    let saved = settings::get(db, "signIn").await?.unwrap_or_default();
    // Behind a proxy that does TLS the dashboard may be set to HTTP only: the callback is still https.
    let base = super::prefer_https(settings::public_base_url(db).await?).await;
    // People of each way to sign in, for the choice to sign them out when it is turned off.
    let people: HashMap<String, i64> =
        sqlx::query_as::<_, (String, i64)>("select provider_id, count(distinct user_id) from account group by 1").fetch_all(db).await?.into_iter().collect();
    let count = |id: &str| people.get(id).copied().unwrap_or(0);
    let mut organizations = Vec::new();
    for (id, name) in sqlx::query_as::<_, (String, String)>("select id, name from organization order by name").fetch_all(db).await? {
        // Roles that new members can get (never Owner).
        let roles: Vec<Value> = organization_roles(db, &id).await?.into_iter().filter(|r| r.id != "owner").map(|r| json!({ "id": r.id, "name": r.name })).collect();
        organizations.push(json!({ "id": id, "name": name, "roles": roles }));
    }
    let providers: Vec<Value> = sign_in::PROVIDERS
        .iter()
        .map(|id| {
            let config = saved["providers"][*id].as_object().cloned().map(|mut c| {
                let secret = c.remove("clientSecret").unwrap_or_default();
                c.insert("hasSecret".into(), secret.as_str().is_some_and(|s| !s.is_empty()).into());
                c
            });
            json!({ "id": id, "callbackUrl": format!("{}/api/auth/callback/{id}", base.trim_end_matches('/')), "config": config, "people": count(id) })
        })
        .collect();
    Ok(Json(json!({ "view": {
        "passwordEnabled": saved["passwordEnabled"] != false, "forcedPassword": std::env::var("SERVE_ALLOW_PASSWORD_LOGIN").is_ok_and(|v| v == "1"), "passwordPeople": count("credential"),
        "providers": providers, "organizations": organizations, "httpsWarning": !base.starts_with("https://"),
    } })))
}

/// What an update moves, with the version that each part runs now.
async fn components(app: &Shared, worker: Option<&str>) -> Result<Vec<Value>> {
    let version = instance::version();
    let database: Option<String> = sqlx::query_scalar("select current_setting('server_version')").fetch_optional(&app.db).await?;
    let servers: Vec<(String, String, Option<Jsonb<Value>>, bool)> =
        sqlx::query_as("select name, proxy_kind, proxy_config, mesh is not null from server order by is_local desc, created_at, id").fetch_all(&app.db).await?;
    let mut proxies: indexmap::IndexMap<String, Vec<&str>> = indexmap::IndexMap::new();
    for (name, kind, config, _) in servers.iter().filter(|s| s.1 != "none") {
        let own = config.as_ref().and_then(|c| c[kind.as_str()]["container"]["image"].as_str()).filter(|i| !i.is_empty());
        let kind = proxy::Kind::read(kind);
        let label = format!("{} · {}", kind.label(), own.map_or_else(|| proxy::image(kind), |i| format!("{i} (set by you)")));
        proxies.entry(label).or_default().push(name);
    }
    let in_mesh = servers.iter().filter(|s| s.3).count();
    let mut out = vec![
        json!({ "name": "Dashboard", "value": format!("v{version}"), "note": "The web app and its database migrations.", "ok": true }),
        json!({
            "name": "Worker", "value": worker.map_or_else(|| "Not running".into(), |v| format!("v{v}")), "note": "Deploys, backups and checks. Restarted with the dashboard.",
            "ok": worker == Some(version.as_str()),
        }),
        json!({
            "name": "Database", "value": database.as_deref().and_then(|v| v.split(' ').next()).map_or_else(|| "Unknown".into(), |v| format!("PostgreSQL {v}")),
            "note": "Patch releases arrive with updates. Data is kept.", "ok": true,
        }),
    ];
    out.extend(proxies.into_iter().map(|(value, names)| {
        json!({ "name": "Proxy", "value": value, "note": format!("On {}. Recreated on every server when an update moves its version.", names.join(", ")), "ok": true })
    }));
    let note = if in_mesh > 0 {
        format!(
            "WireGuard tools, rebuilt on {in_mesh} server{} when an update changes it. The WireGuard module comes with each server's kernel.",
            if in_mesh == 1 { "" } else { "s" }
        )
    } else {
        "Built on servers when they join a private network.".into()
    };
    let (agent, base) = mesh::sync::agent_version();
    out.push(json!({ "name": "Private network agent", "value": format!("{agent} · {base}"), "note": note, "ok": true }));
    Ok(out)
}

async fn updates(State(app): State<Shared>, _: InstanceAdmin) -> Answer {
    let defaults = [
        ("updateCheckEnabled", json!(true)),
        ("updateCheckSchedule", json!("0 * * * *")),
        ("autoUpdateEnabled", json!(false)),
        ("autoUpdateSchedule", json!("0 3 * * *")),
        ("timezone", json!("UTC")),
        ("updateChannel", json!("stable")),
        ("updateCheck", Value::Null),
        ("updateRun", Value::Null),
        ("workerVersion", Value::Null),
    ];
    let s = super::instance::with_defaults(&app, &defaults).await?;
    Ok(Json(json!({ "view": {
        "version": instance::version(),
        "commit": std::env::var("SERVE_COMMIT").ok().filter(|c| !c.is_empty()),
        "repository": instance::update_repository(),
        "mode": if instance::is_compose_install() { "compose" } else { "manual" },
        "schedule": {
            "checkEnabled": s["updateCheckEnabled"], "checkSchedule": s["updateCheckSchedule"], "autoUpdate": s["autoUpdateEnabled"], "autoSchedule": s["autoUpdateSchedule"],
            "timezone": s["timezone"], "channel": s["updateChannel"],
        },
        "check": s["updateCheck"],
        "available": instance::updates::is_available(&s["updateCheck"]),
        "run": s["updateRun"],
        "components": components(&app, s["workerVersion"].as_str()).await?,
    } })))
}

/// Servers that this member manages, and services whose console it may open: what Terminal and Files offer.
async fn targets(State(app): State<Shared>, me: Member) -> Answer {
    let servers: Vec<(Option<String>, Value)> = sqlx::query_as(
        "select owner_organization_id, json_build_object('id', id, 'name', name, 'isLocal', is_local, 'username', username, 'status', status) from server order by name",
    )
    .fetch_all(&app.db)
    .await?;
    let servers: Vec<Value> = servers.into_iter().filter(|(owner, _)| me.is_instance_admin || (me.is_admin && owner.as_ref() == Some(&me.org.id))).map(|s| s.1).collect();
    let can_console = me.can(Permission::ConsoleAccess);
    let mut services: Vec<Value> = Vec::new();
    if can_console {
        services = sqlx::query_scalar(
            "select json_build_object('id', s.id, 'name', s.name, 'type', s.type, 'icon', s.icon, 'status', s.status, 'projectId', p.id, 'projectName', p.name, 'environmentName', e.name,
               'engine', s.database->>'engine', 'serverName', coalesce(r.name, ''))
             from service s join project p on p.id = s.project_id join environment e on e.id = s.environment_id left join server r on r.id = s.server_id
             where p.organization_id = $1 and ($2::text[] is null or p.id = any($2)) order by p.name, e.name, s.name",
        )
        .bind(&me.org.id)
        .bind(&me.project_ids)
        .fetch_all(&app.db)
        .await?;
    }
    Ok(Json(json!({ "view": { "servers": servers, "services": services, "canConsole": can_console } })))
}

/* The first visit */

async fn onboarding(State(app): State<Shared>, InstanceAdmin(me): InstanceAdmin) -> Answer {
    let db = &app.db;
    let public_ip: Option<String> = sqlx::query_scalar("select public_ip from server where is_local limit 1").fetch_optional(db).await?.flatten();
    let server_ip = match &public_ip {
        Some(ip) => Some(ip.clone()),
        None => find_public_ip().await,
    };
    // Keys that another server can use belong to the same owner as the servers that are added here.
    let owner = (!me.is_root).then_some(&me.org.id);
    let keys: Value = sqlx::query_scalar(
        "select coalesce(json_agg(json_build_object('id', id, 'name', name, 'publicKey', public_key, 'fingerprint', fingerprint) order by created_at desc), '[]')
         from private_key where organization_id is not distinct from $1",
    )
    .bind(owner)
    .fetch_one(db)
    .await?;
    let has_project: bool = sqlx::query_scalar("select exists (select 1 from project where organization_id = $1)").bind(&me.org.id).fetch_one(db).await?;
    // Where a server without a public address connects to: never a loopback address.
    let own = url::Url::parse(&own_url()).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
    let is_here = own == "localhost" || own.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    let address = public_ip.unwrap_or_else(|| if is_here { String::new() } else { own });
    let asked = async {
        let local = app.machine(LOCAL).await?;
        let (version, container) = tokio::join!(local.docker.version(), proxy::container(&local));
        anyhow::Ok((version?.version, container.ok().flatten().and_then(|c| c.state).is_some_and(|s| s.running == Some(true))))
    };
    // Without Docker the page says so.
    let (docker, docker_error, proxy_runs) = match asked.await {
        Ok((version, runs)) => (version, None, runs),
        Err(e) => (None, Some(format!("{e:#}")), false),
    };
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let kernel = |name: &str| read(&format!("/proc/sys/kernel/{name}")).trim().to_owned();
    let memory = read("/proc/meminfo").lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0) * 1024;
    Ok(Json(json!({ "view": {
        "userName": me.user.name,
        "initial": { "instanceName": settings::text(db, "instanceName").await?.unwrap_or_else(|| "Serve".into()), "serverIp": server_ip.unwrap_or_default() },
        "keys": keys,
        "tunnel": { "address": address, "port": tunnel_port() },
        "status": {
            "docker": docker, "dockerError": docker_error, "proxyRunning": proxy_runs, "nixpacks": crate::deploy::has_nixpacks(), "hostname": kernel("hostname"),
            "cpus": read("/proc/cpuinfo").lines().filter(|l| l.starts_with("processor")).count(), "memory": memory, "platform": format!("{} {}", kernel("ostype"), kernel("osrelease")),
        },
        "hasProject": has_project,
    } })))
}
