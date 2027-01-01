//! DNS accounts beside Cloudflare.

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{permissions::Permission, session::Member},
    common::{activity::Entry, ids::new_id},
    domains::dns::{Client, Kind, Zone},
    worker::queue::{Job, enqueue},
};

#[derive(Deserialize)]
struct Input {
    provider: Option<String>,
    name: Option<String>,
    token: Option<String>,
}

impl Input {
    fn name(&self) -> Result<Option<String>> {
        Ok(self.name.as_deref().map(|n| sized(n, "name", 0, 80, "")).transpose()?.filter(|n| !n.is_empty()))
    }

    fn token(&self) -> Result<Option<String>> {
        Ok(self.token.as_deref().map(|t| sized(t, "token", 0, 500, "")).transpose()?.filter(|t| !t.is_empty()))
    }
}

#[derive(FromRow)]
struct Account {
    id: String,
    provider: String,
    name: String,
    credential_id: String,
}

async fn account(call: &Call, me: &Member, id: &str) -> Result<(Account, Kind)> {
    let row: Option<Account> = sqlx::query_as("select id, provider, name, credential_id from cloudflare_account where id = $1 and organization_id = $2")
        .bind(id)
        .bind(&me.org.id)
        .fetch_optional(call.db())
        .await?;
    row.and_then(|r| Kind::read(&r.provider).filter(|k| *k != Kind::Cloudflare).map(|k| (r, k))).ok_or_else(|| told("DNS account not found."))
}

/// The token reaches at least one zone and may change its records.
async fn check(kind: Kind, token: String) -> Result<Vec<Zone>> {
    let label = kind.label();
    let client = Client::new(kind, token);
    let zones = client.zones().await.map_err(|e| told(format!("{label} did not accept the token: {e:#}")))?;
    let first = zones.first().ok_or_else(|| told(format!("The token works, but there is no domain in this {label} account yet. Add one there first.")))?;
    if !client.can_write(first).await {
        return Err(told("This token can only read. Create one that can also change DNS records."));
    }
    Ok(zones)
}

pub async fn add(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let input: Input = call.arg(0)?;
    let kind = input.provider.as_deref().and_then(Kind::read).filter(|k| *k != Kind::Cloudflare).ok_or_else(|| told("provider: Choose a DNS provider"))?;
    let name = input.name()?.unwrap_or_else(|| kind.label().into());
    let token = input.token()?.ok_or_else(|| told("Paste an API token."))?;
    let zones = check(kind, token.clone()).await?;
    let saved: Vec<(String, String)> =
        sqlx::query_as("select a.name, c.secret from cloudflare_account a join cloudflare_credential c on c.id = a.credential_id where a.organization_id = $1 and a.provider = $2")
            .bind(&me.org.id)
            .bind(input.provider.as_deref())
            .fetch_all(call.db())
            .await?;
    if let Some((same, _)) = saved.iter().find(|(_, secret)| call.app.cipher.decrypt(secret).as_ref() == Some(&token)) {
        return Err(told(format!("This token is already connected as {same}.")));
    }
    let (id, credential) = (new_id(), new_id());
    let mut tx = call.db().begin().await?;
    sqlx::query("insert into cloudflare_credential (id, organization_id, auth_type, secret) values ($1, $2, 'token', $3)")
        .bind(&credential)
        .bind(&me.org.id)
        .bind(call.app.cipher.encrypt(&token))
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into cloudflare_account (id, organization_id, provider, name, name_from_cloudflare, credential_id) values ($1, $2, $3, $4, false, $5)")
        .bind(&id)
        .bind(&me.org.id)
        .bind(input.provider.as_deref())
        .bind(&name)
        .bind(&credential)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    call.log(&me, Entry { action: "dns.connected", message: format!("Connected {} DNS {name}", kind.label()), ..Entry::default() }).await;
    Ok(json!({ "id": id, "zones": zones.len() }))
}

/// Another name or token. Its domains and certificates stay.
pub async fn update(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let (row, kind) = account(call, &me, &call.text(0)?).await?;
    let input: Input = call.arg(1)?;
    let (name, token) = (input.name()?, input.token()?);
    if let Some(token) = token {
        check(kind, token.clone()).await?;
        sqlx::query("update cloudflare_credential set secret = $2 where id = $1").bind(&row.credential_id).bind(call.app.cipher.encrypt(&token)).execute(call.db()).await?;
        // Traefik holds the token for its own certificates.
        enqueue(call.db(), Job { kind: "proxy.sync", payload: json!({}), ..Job::default() }).await?;
    }
    if let Some(name) = name {
        sqlx::query("update cloudflare_account set name = $2 where id = $1").bind(&row.id).bind(name).execute(call.db()).await?;
    }
    Ok(Value::Null)
}

pub async fn test(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let (row, kind) = account(call, &me, &call.text(0)?).await?;
    let secret: String = sqlx::query_scalar("select secret from cloudflare_credential where id = $1").bind(&row.credential_id).fetch_one(call.db()).await?;
    let token = call.app.cipher.decrypt(&secret).ok_or_else(|| told("The token was saved with another encryption key. Enter it again."))?;
    check(kind, token).await?;
    Ok(Value::Null)
}

/// Forgets an account. The records Serve made stay, so nothing that runs goes offline.
pub async fn delete(call: &Call) -> Done {
    let me = call.member_who_can(Permission::IntegrationsManage).await?;
    let (row, kind) = account(call, &me, &call.text(0)?).await?;
    let mut tx = call.db().begin().await?;
    sqlx::query("delete from cloudflare_account where id = $1").bind(&row.id).execute(&mut *tx).await?;
    sqlx::query("delete from cloudflare_credential c where c.id = $1 and not exists (select from cloudflare_account a where a.credential_id = c.id)")
        .bind(&row.credential_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    call.log(&me, Entry { action: "dns.disconnected", message: format!("Disconnected {} DNS {}", kind.label(), row.name), ..Entry::default() }).await;
    Ok(Value::Null)
}
