//! The first account, invites, proof that it is really you, and a member's own overview.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{Call, Done, Failure, Result, sized, told};
use crate::{
    access::session,
    common::{
        activity::{self, Entry},
        ids::{new_id, token},
        settings,
    },
    dashboard::Layout,
    sign_in::{self, Ctx, Refused},
};

impl From<Refused> for Failure {
    fn from(e: Refused) -> Self {
        Self::Told(e.message().into())
    }
}

pub async fn context(call: &Call) -> Result<Ctx> {
    Ok(sign_in::context(call.app.clone(), call.headers.clone()).await?)
}

fn checked_password(password: &str) -> Result<()> {
    match password.encode_utf16().count() {
        n if n < 8 => Err(told("password: Use at least 8 characters")),
        n if n > 128 => Err(told("password: Use at most 128 characters")),
        _ => Ok(()),
    }
}

/// An account with a password. `verified`: the email is known to be theirs.
async fn new_account(tx: &mut sqlx::PgConnection, name: &str, email: &str, password: &str, verified: bool) -> Result<String> {
    let id = token(32);
    let made = sqlx::query("insert into \"user\" (id, name, email, email_verified) values ($1, $2, $3, $4) on conflict (email) do nothing")
        .bind(&id)
        .bind(name)
        .bind(email.to_lowercase())
        .bind(verified)
        .execute(&mut *tx)
        .await?;
    if made.rows_affected() == 0 {
        return Err(told("An account with this email already exists. Sign in instead."));
    }
    sqlx::query("insert into account (id, account_id, provider_id, user_id, password) values ($1, $2, 'credential', $2, $3)")
        .bind(token(32))
        .bind(&id)
        .bind(sign_in::hash_password(password).await?)
        .execute(tx)
        .await?;
    Ok(id)
}

#[derive(Deserialize)]
struct SetUp {
    name: String,
    email: String,
    password: String,
}

/// The first account of the instance, with its Root organization.
pub async fn set_up(call: &Call) -> Done {
    let input: SetUp = call.arg(0)?;
    let name = sized(&input.name, "name", 1, 80, "Enter your name")?;
    let email = input.email.trim();
    if !is_email(email) {
        return Err(told("email: Enter a valid email"));
    }
    checked_password(&input.password)?;
    // Locked and checked inside, so two setups sent at once cannot both make an owner.
    let mut tx = call.db().begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve:setup'))").execute(&mut *tx).await?;
    if sqlx::query_scalar::<_, bool>("select exists (select from \"user\")").fetch_one(&mut *tx).await? {
        return Err(told("This instance is already set up. Sign in instead."));
    }
    let user = new_account(&mut tx, &name, email, &input.password, true).await?;
    let organization = new_id();
    sqlx::query("insert into organization (id, name, slug) values ($1, 'Root', 'root')").bind(&organization).execute(&mut *tx).await?;
    sqlx::query("insert into member (id, organization_id, user_id, role) values ($1, $2, $3, 'owner')").bind(new_id()).bind(&organization).bind(&user).execute(&mut *tx).await?;
    settings::save(&mut *tx, "rootOrganizationId", Some(&json!(organization))).await?;
    // The instance's servers (this one, on a fresh install) start shared with Root only.
    sqlx::query(
        "update server set organization_ids = array_append(coalesce(organization_ids, '{}'), $1) where owner_organization_id is null and not ($1 = any(coalesce(organization_ids, '{}')))",
    )
    .bind(&organization)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let entry = Entry { user_id: Some(&user), organization_id: Some(&organization), action: "instance.setup", message: "Set up this instance".into(), ..Entry::default() };
    activity::log(call.db(), entry).await;
    let mut ctx = context(call).await?;
    sign_in::start_session(&mut ctx, &user).await?;
    call.set_cookies(ctx);
    Ok(Value::Null)
}

/// Close enough to an address to send a mail to: something, an @ and a name with a dot.
pub fn is_email(email: &str) -> bool {
    let Some((name, host)) = email.rsplit_once('@') else { return false };
    let good = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    let hosts: Vec<&str> = host.split('.').collect();
    !name.is_empty()
        && email.len() <= 254
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_'+-.".contains(&b))
        && hosts.len() > 1
        && hosts.iter().all(|h| !h.is_empty() && h.bytes().all(good) && !h.starts_with('-') && !h.ends_with('-'))
        && hosts.last().is_some_and(|h| h.len() >= 2 && h.bytes().all(|b| b.is_ascii_alphabetic()))
}

#[derive(FromRow)]
struct Invitation {
    id: String,
    email: String,
    role: Option<String>,
    role_id: Option<String>,
    organization_id: String,
    organization_name: String,
}

const NOT_VALID: &str = "This invite link is invalid or has expired. Ask for a new one.";

async fn invitation(call: &Call, id: &str) -> Result<Invitation> {
    sqlx::query_as(
        "select i.id, i.email, i.role, i.role_id, o.id as organization_id, o.name as organization_name from invitation i join organization o on o.id = i.organization_id
         where i.id = $1 and i.status = 'pending' and i.expires_at > now()",
    )
    .bind(id)
    .fetch_optional(call.db())
    .await?
    .ok_or_else(|| told(NOT_VALID))
}

async fn use_invitation(tx: &mut sqlx::PgConnection, i: &Invitation, user_id: &str) -> Result<()> {
    // Marked used first, only while still pending: a link that was revoked or used meanwhile does not join.
    let used = sqlx::query("update invitation set status = 'accepted' where id = $1 and status = 'pending' and expires_at > now()").bind(&i.id).execute(&mut *tx).await?;
    if used.rows_affected() == 0 {
        return Err(told(NOT_VALID));
    }
    sqlx::query("insert into member (id, organization_id, user_id, role, role_id) values ($1, $2, $3, $4, $5) on conflict do nothing")
        .bind(new_id())
        .bind(&i.organization_id)
        .bind(user_id)
        .bind(i.role.as_deref().unwrap_or("member"))
        .bind(&i.role_id)
        .execute(tx)
        .await?;
    Ok(())
}

async fn joined(call: &Call, i: &Invitation, user_id: &str) {
    let message = format!("Joined {}", i.organization_name);
    activity::log(call.db(), Entry { user_id: Some(user_id), organization_id: Some(&i.organization_id), action: "member.joined", message, ..Entry::default() }).await;
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignUp {
    invitation_id: String,
    name: String,
    password: String,
}

/// Someone new who accepts an invite: an account, the organization, and signed in.
pub async fn join_with_account(call: &Call) -> Done {
    let input: SignUp = call.arg(0)?;
    let name = sized(&input.name, "name", 1, 80, "Enter your name")?;
    checked_password(&input.password)?;
    let i = invitation(call, &input.invitation_id).await?;
    if !sign_in::password_allowed(&call.app).await? {
        return Err(told("Password sign-in is turned off here. Sign in with single sign-on, then accept the invite."));
    }
    let mut tx = call.db().begin().await?;
    // Holding the link does not prove the email is theirs: the account stays unverified.
    let user = new_account(&mut tx, &name, &i.email, &input.password, false).await?;
    use_invitation(&mut tx, &i, &user).await?;
    tx.commit().await?;
    joined(call, &i, &user).await;
    let mut ctx = context(call).await?;
    sign_in::start_session(&mut ctx, &user).await?;
    call.set_cookies(ctx);
    Ok(json!({ "organizationId": i.organization_id }))
}

/// Someone signed in who accepts an invite.
pub async fn join(call: &Call) -> Done {
    let mut ctx = context(call).await?;
    let (session, user) = ctx.signed_in().await?.ok_or_else(|| told("Sign in first."))?;
    let i = invitation(call, &call.text(0)?).await?;
    if !i.email.eq_ignore_ascii_case(&user.email) {
        return Err(told(format!("This invite was sent to {}.", i.email)));
    }
    let mut tx = call.db().begin().await?;
    use_invitation(&mut tx, &i, &user.id).await?;
    sqlx::query("update session set active_organization_id = $2 where id = $1").bind(&session.id).bind(&i.organization_id).execute(&mut *tx).await?;
    tx.commit().await?;
    joined(call, &i, &user.id).await;
    Ok(json!({ "organizationId": i.organization_id }))
}

/* Proof that it is really you */

const SIGNED_OUT: &str = "You were signed out. Sign in again to continue.";

/// How someone can confirm it is them: their password, and the providers they are linked with that are on.
async fn methods(call: &Call, user_id: &str) -> Result<(bool, Vec<Value>)> {
    let linked: Vec<String> = sqlx::query_scalar("select provider_id from account where user_id = $1").bind(user_id).fetch_all(call.db()).await?;
    let saved = settings::get(call.db(), "signIn").await?.unwrap_or_default();
    let password = linked.iter().any(|p| p == "credential") && sign_in::password_allowed(&call.app).await?;
    let providers = sign_in::active_providers(&saved);
    Ok((password, providers.into_iter().filter(|p| linked.iter().any(|l| p["id"] == l.as_str())).collect()))
}

pub async fn identity_methods(call: &Call) -> Done {
    let mut ctx = context(call).await?;
    let (_, user) = ctx.signed_in().await?.ok_or_else(|| told(SIGNED_OUT))?;
    let (password, providers) = methods(call, &user.id).await?;
    Ok(json!({ "userId": user.id, "email": user.email, "password": password, "providers": providers }))
}

/// Checks the password and counts this sign-in as recent again.
pub async fn confirm_password(call: &Call) -> Done {
    let password = call.text(0)?;
    if password.is_empty() {
        return Err(told("Enter your password"));
    }
    let mut ctx = context(call).await?;
    let (session, user) = ctx.signed_in().await?.ok_or_else(|| told(SIGNED_OUT))?;
    if !methods(call, &user.id).await?.0 {
        return Err(told("This account confirms with its sign-in provider, not a password."));
    }
    if call.app.attempts.too_many(format!("reauth:{}", user.id), 10, Duration::from_secs(15 * 60)) {
        return Err(told("Too many tries. Wait 15 minutes and try again."));
    }
    if sign_in::confirm_password(call.db(), &user.id, &password).await.is_err() {
        return Err(told("That password is not right."));
    }
    // How recent is counted from the session's start.
    sqlx::query("update session set created_at = now() where id = $1 and user_id = $2").bind(&session.id).bind(&user.id).execute(call.db()).await?;
    ctx.jar.forget_copy();
    call.set_cookies(ctx);
    Ok(Value::Null)
}

/// Deleting something with data in it needs proof: the password typed in the confirmation or, for accounts
/// that only sign in with a provider, a sign-in in the last ten minutes.
pub async fn prove(call: &Call, user_id: &str, password: Option<&str>) -> Result<()> {
    match session::ACTING.try_with(|m| m.session_id.clone()) {
        // It works for a person, whose own click needs the same.
        Ok(id) if id == session::AGENT => return Err(told("Deleting this needs the person's password: they do it in the dashboard.")),
        // A token is its own proof.
        Ok(_) => return Ok(()),
        Err(_) => {}
    }
    if methods(call, user_id).await?.0 {
        let password = password.filter(|p| !p.is_empty()).ok_or_else(|| told("Enter your password to delete."))?;
        if call.app.attempts.too_many(format!("reauth:{user_id}"), 10, Duration::from_secs(15 * 60)) {
            return Err(told("Too many tries. Wait 15 minutes and try again."));
        }
        return sign_in::confirm_password(call.db(), user_id, password).await.map_err(|_| told("That password is not right. Nothing was deleted."));
    }
    let mut ctx = context(call).await?;
    let recent = ctx.signed_in().await?.is_some_and(|(s, u)| u.id == user_id && chrono::Utc::now() - s.created_at < chrono::Duration::minutes(10));
    if recent { Ok(()) } else { Err(told("Confirm it's you to delete this: sign in again.")) }
}

/* Overview */

pub async fn save_dashboard(call: &Call) -> Done {
    let me = call.member().await?;
    let layout = Layout::checked(call.arg(0)?).ok_or_else(|| told("That layout is not valid. Reload the page and try again."))?;
    sqlx::query(
        "insert into dashboard_layout (user_id, organization_id, layout) values ($1, $2, $3)
         on conflict (user_id, organization_id) do update set layout = excluded.layout, updated_at = now()",
    )
    .bind(&me.user.id)
    .bind(&me.org.id)
    .bind(json!(layout))
    .execute(call.db())
    .await?;
    Ok(Value::Null)
}

pub async fn reset_dashboard(call: &Call) -> Done {
    let me = call.member().await?;
    sqlx::query("delete from dashboard_layout where user_id = $1 and organization_id = $2").bind(&me.user.id).bind(&me.org.id).execute(call.db()).await?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails() {
        assert!(["a@b.co", "a.b+c'd@x-y.example.com"].iter().all(|e| is_email(e)));
        assert!(["", "a", "a@b", "@b.co", "a@.co", "a@b..co", "a b@c.co", "a@b.c1", ".a@b.co", "a@b.co\n", "ü@b.co"].iter().all(|e| !is_email(e)));
    }
}
