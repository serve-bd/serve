//! Members, invites and roles.

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection};
use strum::IntoEnumIterator;

use super::{Call, Done, Result, account::is_email, sized, told};
use crate::{
    access::{
        permissions::{self, BUILTIN_ROLES, Permission},
        session::Member,
    },
    api::org::{Role, organization_roles},
    common::{
        activity::{self, Entry},
        ids::new_id,
        settings,
    },
    dashboard::prefer_https,
    notify::email::{self, Content},
};

/// What a member row keeps for a role: better-auth's own (owner, admin or member) and, for a member, the role's id.
fn kept(role_id: &str) -> (&str, Option<&str>) {
    if matches!(role_id, "owner" | "admin") { (role_id, None) } else { ("member", Some(role_id)) }
}

async fn role_in(call: &Call, organization_id: &str, role_id: &str, missing: &str) -> Result<Role> {
    organization_roles(call.db(), organization_id).await?.into_iter().find(|r| r.id == role_id).ok_or_else(|| told(missing))
}

/// The role someone wants to give, when they may: owners any, admins any but Owner, others with "manage
/// members" only roles that have no more permissions than their own.
async fn grantable(call: &Call, me: &Member, role_id: &str) -> Result<Role> {
    let role = role_in(call, &me.org.id, role_id, "That role does not exist.").await?;
    may_grant(me, &role)?;
    Ok(role)
}

fn may_grant(me: &Member, role: &Role) -> Result<()> {
    match (me.role_id.as_str(), role.id.as_str()) {
        ("owner", _) => Ok(()),
        (_, "owner") => Err(told("Only owners can make someone an owner.")),
        ("admin", _) => Ok(()),
        (_, "admin") => Err(told("Only admins can make someone an admin.")),
        _ if role.permissions.iter().all(|p| me.can(*p)) => Ok(()),
        _ => Err(told("You can only give roles that have no more permissions than your own.")),
    }
}

/// Owners are changed by owners, admins by admins.
fn may_change(me: &Member, target: &Target) -> Result<()> {
    match target.role.as_str() {
        "owner" if me.role_id != "owner" => Err(told("Only owners can change owners.")),
        "admin" if !me.is_admin => Err(told("Only admins can change admins.")),
        _ => Ok(()),
    }
}

#[derive(FromRow)]
struct Target {
    id: String,
    role: String,
    user_id: String,
    email: String,
}

async fn target(call: &Call, organization_id: &str, id: &str) -> Result<Target> {
    sqlx::query_as("select m.id, m.role, m.user_id, u.email from member m join \"user\" u on u.id = m.user_id where m.id = $1 and m.organization_id = $2")
        .bind(id)
        .bind(organization_id)
        .fetch_optional(call.db())
        .await?
        .ok_or_else(|| told("Member not found."))
}

/// Run inside a transaction before an owner goes: held until its end, so two owners cannot both leave.
async fn last_owner(tx: &mut PgConnection, organization_id: &str, member: &Target) -> Result<bool> {
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve-owners:' || $1))").bind(organization_id).execute(&mut *tx).await?;
    let others: bool = sqlx::query_scalar("select exists (select from member where organization_id = $1 and role = 'owner' and id <> $2)")
        .bind(organization_id)
        .bind(&member.id)
        .fetch_one(tx)
        .await?;
    Ok(member.role == "owner" && !others)
}

async fn give(call: &Call, organization_id: &str, member: &Target, role_id: &str, last: &str) -> Result<()> {
    let (role, own) = kept(role_id);
    let mut tx = call.db().begin().await?;
    if last_owner(&mut tx, organization_id, member).await? && role != "owner" {
        return Err(told(last));
    }
    sqlx::query("update member set role = $2, role_id = $3, project_ids = case when $2 = 'member' then project_ids end where id = $1")
        .bind(&member.id)
        .bind(role)
        .bind(own)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn take_out(call: &Call, organization_id: &str, member: &Target) -> Result<()> {
    let mut tx = call.db().begin().await?;
    if last_owner(&mut tx, organization_id, member).await? {
        return Err(told("An organization needs at least one owner. Make someone else owner first."));
    }
    sqlx::query("delete from member where id = $1").bind(&member.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// False when the person was in it already.
async fn put_in(call: &Call, organization_id: &str, user_id: &str, role_id: &str) -> Result<bool> {
    let (role, own) = kept(role_id);
    let made = sqlx::query("insert into member (id, organization_id, user_id, role, role_id) values ($1, $2, $3, $4, $5) on conflict do nothing")
        .bind(new_id())
        .bind(organization_id)
        .bind(user_id)
        .bind(role)
        .bind(own)
        .execute(call.db())
        .await?;
    Ok(made.rows_affected() > 0)
}

async fn cancel_invitations(call: &Call, organization_id: &str, email: &str) -> Result<()> {
    sqlx::query("update invitation set status = 'canceled' where organization_id = $1 and lower(email) = lower($2) and status = 'pending'")
        .bind(organization_id)
        .bind(email)
        .execute(call.db())
        .await?;
    Ok(())
}

/* The members of one's own organization */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Invite {
    email: String,
    role_id: Option<String>,
    role: Option<String>,
}

pub async fn invite(call: &Call) -> Done {
    let me = call.member_who_can(Permission::MembersManage).await?;
    // Someone who reaches only some projects cannot hand out all of them.
    if me.project_ids.is_some() {
        return Err(told("You can only give access to projects you can reach. Ask someone with access to every project to invite."));
    }
    let input: Invite = call.arg(0)?;
    let to = input.email.trim().to_lowercase();
    if !is_email(&to) {
        return Err(told("Enter a valid email"));
    }
    let role_id = input.role_id.or(input.role.map(|r| if r == "member" { "developer".into() } else { r })).unwrap_or_else(|| "developer".into());
    let role = grantable(call, &me, role_id.trim()).await?;
    let known: Option<(String, bool)> =
        sqlx::query_as("select u.id, exists (select from member m where m.user_id = u.id and m.organization_id = $2) from \"user\" u where u.email = $1")
            .bind(&to)
            .bind(&me.org.id)
            .fetch_optional(call.db())
            .await?;
    if known.as_ref().is_some_and(|(_, member)| *member) {
        return Err(told("That person is already a member."));
    }
    // A new invite replaces the one before.
    cancel_invitations(call, &me.org.id, &to).await?;
    // Instance admins add people who have an account at once.
    if let (true, Some((user_id, _))) = (me.is_instance_admin, &known) {
        put_in(call, &me.org.id, user_id, &role.id).await?;
        call.log(&me, Entry { action: "member.added", message: format!("Added {to} as {}", role.name), ..Entry::default() }).await;
        return Ok(json!({ "id": null, "added": true, "emailed": false, "emailError": null }));
    }
    let id = new_id();
    let (base, own) = kept(&role.id);
    sqlx::query(
        "insert into invitation (id, organization_id, email, role, role_id, status, inviter_id, expires_at) values ($1, $2, $3, $4, $5, 'pending', $6, now() + interval '7 days')",
    )
    .bind(&id)
    .bind(&me.org.id)
    .bind(&to)
    .bind(base)
    .bind(own)
    .bind(&me.user.id)
    .execute(call.db())
    .await?;
    call.log(&me, Entry { action: "member.invited", message: format!("Invited {to} as {}", role.name), ..Entry::default() }).await;
    let (mut emailed, mut error) = (false, None);
    if settings::email_configured(call.db()).await? {
        match send_invite(call, &me, &to, &role.name, &id).await {
            Ok(()) => emailed = true,
            Err(e) => error = Some(format!("{e:#}")),
        }
    }
    Ok(json!({ "id": id, "added": false, "emailed": emailed, "emailError": error }))
}

async fn send_invite(call: &Call, me: &Member, to: &str, role: &str, id: &str) -> anyhow::Result<()> {
    let url = format!("{}/invite/{id}", prefer_https(settings::public_base_url(call.db()).await?).await);
    let brand = email::brand(&call.app).await;
    let inviter = if me.user.name.is_empty() { &me.user.email } else { &me.user.name };
    let role = role.to_lowercase();
    let role = if role == "admin" { "an admin".into() } else { format!("a {role}") };
    let content = Content {
        brand: &brand,
        heading: &format!("Join {}", me.org.name),
        paragraphs: vec![format!("{inviter} invited you to the {} organization on {brand} as {role}.", me.org.name)],
        action: Some(("Accept the invitation", &url)),
        note: Some("The invitation expires in 7 days."),
        ..Content::default()
    };
    email::send(&call.app, to, &format!("{inviter} invited you to {}", me.org.name), &content, &[]).await
}

pub async fn revoke_invitation(call: &Call) -> Done {
    let me = call.member_who_can(Permission::MembersManage).await?;
    sqlx::query("update invitation set status = 'canceled' where id = $1 and organization_id = $2").bind(call.text(0)?).bind(&me.org.id).execute(call.db()).await?;
    Ok(Value::Null)
}

pub async fn set_role(call: &Call) -> Done {
    let me = call.member_who_can(Permission::MembersManage).await?;
    let member = target(call, &me.org.id, &call.text(0)?).await?;
    may_change(&me, &member)?;
    let role = grantable(call, &me, call.text(1)?.trim()).await?;
    let last = if member.user_id == me.user.id { "Make someone else owner first." } else { "An organization needs at least one owner." };
    give(call, &me.org.id, &member, &role.id, last).await?;
    call.log(&me, Entry { action: "member.role", message: format!("Changed a member's role to {}", role.name), ..Entry::default() }).await;
    Ok(Value::Null)
}

/// The projects a member reaches; null is every one.
pub async fn set_projects(call: &Call) -> Done {
    let me = call.member_who_can(Permission::MembersManage).await?;
    let member = target(call, &me.org.id, &call.text(0)?).await?;
    may_change(&me, &member)?;
    if member.role != "member" {
        return Err(told("Owners and admins always reach every project."));
    }
    let ids: Option<Vec<String>> = call.arg(1)?;
    let ids = match ids {
        Some(ids) if ids.is_empty() => return Err(told("Choose at least one project, or give access to all projects.")),
        Some(ids) => Some(own_projects(call, &me, ids, "You can only give access to projects you can reach.").await?),
        None if me.project_ids.is_some() => return Err(told("You can only give access to projects you can reach.")),
        None => None,
    };
    sqlx::query("update member set project_ids = $2 where id = $1").bind(&member.id).bind(&ids).execute(call.db()).await?;
    let message = match ids.map(|ids| ids.len()) {
        Some(n) => format!("Limited a member to {n} project{}", if n == 1 { "" } else { "s" }),
        None => "Gave a member access to every project".into(),
    };
    call.log(&me, Entry { action: "member.projects", message, ..Entry::default() }).await;
    Ok(Value::Null)
}

/// Each id once, all of the organization and within the person's reach.
pub async fn own_projects(call: &Call, me: &Member, ids: Vec<String>, out_of_reach: &str) -> Result<Vec<String>> {
    let mut unique: Vec<String> = Vec::new();
    for id in ids {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    let owned: i64 = sqlx::query_scalar("select count(*) from project where organization_id = $1 and id = any($2)").bind(&me.org.id).bind(&unique).fetch_one(call.db()).await?;
    if owned != i64::try_from(unique.len()).unwrap_or(i64::MAX) {
        return Err(told("One of the selected projects was not found."));
    }
    if unique.iter().any(|id| !me.can_access_project(id)) { Err(told(out_of_reach)) } else { Ok(unique) }
}

/// Removes a member; anyone may leave.
pub async fn remove(call: &Call) -> Done {
    let me = call.member().await?;
    let member = target(call, &me.org.id, &call.text(0)?).await?;
    let own = member.user_id == me.user.id;
    if !own {
        me.need(Permission::MembersManage)?;
        may_change(&me, &member)?;
    }
    take_out(call, &me.org.id, &member).await?;
    if own {
        sqlx::query("update session set active_organization_id = null where id = $1").bind(&me.session_id).execute(call.db()).await?;
    }
    Ok(json!({ "self": own }))
}

/* Roles */

#[derive(Deserialize)]
struct NewRole {
    name: String,
    description: Option<String>,
    permissions: Vec<String>,
}

fn permission_ids(wanted: &[String]) -> Vec<&'static str> {
    let wanted = permissions::normalize(wanted);
    Permission::iter().filter(|p| wanted.contains(p)).map(Permission::id).collect()
}

/// A role of the organization's own; null makes a new one.
pub async fn save_role(call: &Call) -> Done {
    let me = call.admin().await?;
    let (id, input): (Option<String>, NewRole) = (call.arg(0)?, call.arg(1)?);
    let name = sized(&input.name, "name", 1, 40, "Enter a name")?;
    let description = Some(sized(input.description.as_deref().unwrap_or_default(), "description", 0, 200, "")?).filter(|d| !d.is_empty());
    if BUILTIN_ROLES.iter().any(|r| r.id == name.to_lowercase()) {
        return Err(told(format!("\"{name}\" is the name of a built-in role.")));
    }
    let allowed = permission_ids(&input.permissions);
    let roles = organization_roles(call.db(), &me.org.id).await?;
    if let Some(other) = roles.iter().find(|r| r.name.to_lowercase() == name.to_lowercase() && Some(&r.id) != id.as_ref()) {
        return Err(told(format!("A role named {} already exists.", other.name)));
    }
    let id = match id {
        Some(id) => {
            let changed =
                sqlx::query("update org_role set name = $3, description = $4, permissions = $5, updated_at = now() where id = $1 and organization_id = $2 and builtin is null")
                    .bind(&id)
                    .bind(&me.org.id)
                    .bind(&name)
                    .bind(description)
                    .bind(allowed)
                    .execute(call.db())
                    .await?;
            if changed.rows_affected() == 0 {
                return Err(told("Role not found."));
            }
            id
        }
        None => {
            let id = new_id();
            sqlx::query("insert into org_role (id, organization_id, name, description, permissions) values ($1, $2, $3, $4, $5)")
                .bind(&id)
                .bind(&me.org.id)
                .bind(&name)
                .bind(description)
                .bind(allowed)
                .execute(call.db())
                .await?;
            id
        }
    };
    call.log(&me, Entry { action: "role.saved", message: format!("Saved the role {name}"), ..Entry::default() }).await;
    Ok(json!({ "id": id }))
}

/// Its members become viewers, unless that would let them do more.
pub async fn delete_role(call: &Call) -> Done {
    let me = call.admin().await?;
    let id = call.text(0)?;
    let roles = organization_roles(call.db(), &me.org.id).await?;
    let role = roles.iter().find(|r| r.id == id && r.builtin.is_none()).ok_or_else(|| told("Role not found."))?;
    let more = roles.iter().find(|r| r.id == "viewer").is_some_and(|v| v.permissions.iter().any(|p| !role.permissions.contains(p)));
    let members: i64 = sqlx::query_scalar("select count(*) from member where organization_id = $1 and role_id = $2").bind(&me.org.id).bind(&id).fetch_one(call.db()).await?;
    if more && members > 0 {
        let s = if members == 1 { "" } else { "s" };
        return Err(told(format!("Viewers here can do more than {}. Give its {members} member{s} another role first.", role.name)));
    }
    let mut tx = call.db().begin().await?;
    sqlx::query("delete from org_role where id = $1 and organization_id = $2").bind(&id).bind(&me.org.id).execute(&mut *tx).await?;
    sqlx::query("update member set role_id = 'viewer' where organization_id = $1 and role_id = $2").bind(&me.org.id).bind(&id).execute(&mut *tx).await?;
    tx.commit().await?;
    call.log(&me, Entry { action: "role.deleted", message: format!("Deleted the role {}", role.name), ..Entry::default() }).await;
    Ok(Value::Null)
}

/// What Developer or Viewer may do in this organization.
pub async fn save_builtin(call: &Call) -> Done {
    let me = call.admin().await?;
    let (id, wanted): (String, Vec<String>) = (call.text(0)?, call.arg(1)?);
    let role = BUILTIN_ROLES.iter().find(|r| r.id == id && r.editable).ok_or_else(|| told("This role cannot be changed."))?;
    sqlx::query(
        "insert into org_role (id, organization_id, builtin, name, permissions) values ($1, $2, $3, $4, $5)
         on conflict (organization_id, builtin) do update set permissions = excluded.permissions, updated_at = now()",
    )
    .bind(new_id())
    .bind(&me.org.id)
    .bind(role.id)
    .bind(role.name)
    .bind(permission_ids(&wanted))
    .execute(call.db())
    .await?;
    call.log(&me, Entry { action: "role.saved", message: format!("Changed the {} role", role.name), ..Entry::default() }).await;
    Ok(Value::Null)
}

/* The members of any organization, for admins of the instance */

/// Root's own members change only through its owners: an admin of the instance must not make themselves one.
async fn guard(call: &Call) -> Result<(Member, String, String)> {
    let me = call.instance_admin().await?;
    let found: Option<(String, String)> = sqlx::query_as("select id, name from organization where id = $1").bind(call.text(0)?).fetch_optional(call.db()).await?;
    let (id, name) = found.ok_or_else(|| told("Organization not found."))?;
    if settings::root_organization(call.db()).await?.as_ref() == Some(&id) && !is_root_owner(call, &me.user.id).await? {
        return Err(told("Only owners of the Root organization change its members here. Use Organization → Members instead."));
    }
    Ok((me, id, name))
}

pub async fn is_root_owner(call: &Call, user_id: &str) -> Result<bool> {
    let root = settings::root_organization(call.db()).await?;
    Ok(sqlx::query_scalar("select exists (select from member where organization_id = $1 and user_id = $2 and role = 'owner')")
        .bind(root)
        .bind(user_id)
        .fetch_one(call.db())
        .await?)
}

async fn log_in(call: &Call, me: &Member, organization_id: &str, action: &str, message: String) {
    activity::log(call.db(), Entry { user_id: Some(&me.user.id), organization_id: Some(organization_id), action, message, ..Entry::default() }).await;
}

const NO_SUCH_ROLE: &str = "That role does not exist in this organization.";

pub async fn add_to(call: &Call) -> Done {
    let (me, id, name) = guard(call).await?;
    let role = role_in(call, &id, &call.text(2)?, NO_SUCH_ROLE).await?;
    let user: Option<(String, String)> = sqlx::query_as("select id, email from \"user\" where id = $1").bind(call.text(1)?).fetch_optional(call.db()).await?;
    let (user_id, email) = user.ok_or_else(|| told("User not found."))?;
    if !put_in(call, &id, &user_id, &role.id).await? {
        return Err(told(format!("{email} is already a member of {name}.")));
    }
    cancel_invitations(call, &id, &email).await?;
    log_in(call, &me, &id, "member.added", format!("Added {email} to {name} as {}", role.name)).await;
    Ok(Value::Null)
}

pub async fn set_role_in(call: &Call) -> Done {
    let (me, id, name) = guard(call).await?;
    let member = target(call, &id, &call.text(1)?).await?;
    let role = role_in(call, &id, &call.text(2)?, NO_SUCH_ROLE).await?;
    give(call, &id, &member, &role.id, "An organization needs at least one owner.").await?;
    log_in(call, &me, &id, "member.role", format!("Changed the role of {} in {name} to {}", member.email, role.name)).await;
    Ok(Value::Null)
}

pub async fn remove_from(call: &Call) -> Done {
    let (me, id, name) = guard(call).await?;
    let member = target(call, &id, &call.text(1)?).await?;
    take_out(call, &id, &member).await?;
    log_in(call, &me, &id, "member.removed", format!("Removed {} from {name}", member.email)).await;
    Ok(Value::Null)
}
