use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;

use super::or_ok;
use crate::{
    access::permissions::Permission,
    api::router::{Done, Req, bad, status},
};

pub async fn change_member(c: &Req) -> Done {
    let id = c.param("memberId");
    if let Some(role) = c.body["roleId"].as_str().filter(|r| !r.is_empty()) {
        c.act("org/setMemberRole", vec![id.into(), role.into()]).await?;
    }
    if let Some(projects) = c.body.get("projectIds") {
        c.act("org/setMemberProjects", vec![id.into(), projects.clone()]).await?;
    }
    Ok(json!({ "ok": true }).into())
}

pub async fn save_role(c: &Req) -> Done {
    let (id, b) = (c.param("roleId"), &c.body);
    let done = if matches!(id, "developer" | "viewer") {
        c.act("org/saveBuiltinPermissions", vec![id.into(), b["permissions"].clone()]).await?
    } else {
        let mut role = json!({ "name": b["name"].as_str().unwrap_or_default(), "permissions": b["permissions"] });
        if let Some(d) = b.get("description") {
            role["description"] = d.clone();
        }
        c.act("org/saveRole", vec![id.into(), role]).await?
    };
    Ok(or_ok(done).into())
}

pub async fn create_token(c: &Req) -> Done {
    let (b, db) = (&c.body, &c.app.db);
    let ends: Option<Option<DateTime<Utc>>> = sqlx::query_scalar("select expires_at from api_token where id = $1").bind(&c.auth.token_id).fetch_optional(db).await?;
    let mut days = b["expiresInDays"].as_i64();
    // One that leaked must not live on in the tokens that it makes.
    if let Some(ends) = ends.flatten() {
        let left = (ends - Utc::now()).num_seconds().div_euclid(TimeDelta::days(1).num_seconds());
        if left < 1 {
            return Err(status(403, "This token expires within a day: make new tokens in the dashboard (Keys & tokens)."));
        }
        if b.get("expiresInDays").is_none() {
            days = Some(left);
        } else if days.is_none_or(|d| d > left) {
            let s = if left == 1 { "" } else { "s" };
            return Err(bad(format!("This token expires in {left} day{s}: a token it makes must expire within {left} day{s} too.")));
        }
    }
    let made = c.act("org/createApiToken", vec![json!({ "name": b["name"], "scopes": b["scopes"], "projectIds": b["projectIds"], "expiresInDays": days })]).await?;
    let token = made["token"].as_str().unwrap_or_default();
    let sql = "select id, name, scopes as granted, project_ids as \"projectIds\", expires_at as \"expiresAt\" from api_token where organization_id = $1 and prefix = $2 order by created_at desc limit 1";
    let mut out = json!({ "token": token });
    let row = c.row(sql, &[&c.auth.organization_id, token.get(..10).unwrap_or(token)], "Token").await?;
    out = super::over(out, &row);
    Ok(out.into())
}

/// A token may change itself; for others it needs more.
fn may_change(c: &Req, what: &str) -> crate::common::error::Result<()> {
    if c.param("tokenId") == c.auth.token_id || c.auth.can(Permission::MembersManage) { Ok(()) } else { Err(status(403, what)) }
}

pub async fn pause_token(c: &Req) -> Done {
    may_change(c, "This token can only pause itself. Changing other tokens needs members.manage.")?;
    Ok(or_ok(c.act("org/setApiTokenPaused", vec![c.param("tokenId").into(), c.body["paused"].clone()]).await?).into())
}

/// One that leaked must not turn off its owner's other tokens.
pub async fn revoke_token(c: &Req) -> Done {
    may_change(c, "This token can only revoke itself. Revoking other tokens needs members.manage.")?;
    Ok(or_ok(c.act("org/revokeApiToken", vec![c.param("tokenId").into()]).await?).into())
}

pub async fn rotate_token(c: &Req) -> Done {
    // Another may allow more: its secret would give this one more rights.
    if c.param("tokenId") != c.auth.token_id {
        return Err(status(403, "A token can only change its own secret. Change others in the dashboard (Keys & tokens)."));
    }
    Ok(c.act("org/rotateApiToken", vec![c.param("tokenId").into(), c.body.clone()]).await?.into())
}
