//! Logins and branches of databases.

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use super::{
    Call, Done, Failure, Result,
    databases::within,
    services::{create::is_password, random_password},
    told,
};
use crate::{
    access::{permissions::Permission, session::Member},
    common::ids::new_id,
    dashboard::Service,
    databases::{
        branch_scripts::can_clean,
        branches::{self, BadName, Branch, Make},
        container,
        engines::engine,
        names,
        users::{Access, Listing, Users, has_users, is_name, is_system, parsed},
    },
    variables::vars::{Login, Reach, database_url},
};

async fn database(call: &Call, me: &Member) -> Result<Service> {
    let s = Service::find(call.db(), me, &call.text(0)?).await?;
    if !s.is_database() || s.database.is_none() {
        return Err(told("Not a database."));
    }
    if !has_users(s.database()["engine"].as_str().unwrap_or_default()) {
        return Err(told("Users are available for PostgreSQL, MySQL, MariaDB, MongoDB and ClickHouse."));
    }
    Ok(s)
}

/// These hand out a login to the data: as good as seeing its password.
async fn trusted(call: &Call, permission: Permission) -> Result<Member> {
    let me = call.member_who_can(permission).await?;
    me.need(Permission::VariablesViewSecrets)?;
    Ok(me)
}

fn username(text: &str) -> Result<String> {
    let name = text.trim().to_lowercase();
    if is_name(&name) { Ok(name) } else { Err(told("Use lowercase letters, digits and underscores, starting with a letter, up to 32 characters, like app_reader")) }
}

/// The one that was typed, or a new one.
fn password(text: Option<String>) -> Result<String> {
    match text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()) {
        Some(p) if is_password(&p) => Ok(p),
        Some(_) => Err(told("Use 12 to 128 letters, numbers, dots, dashes, underscores or tildes.")),
        None => Ok(random_password(32)),
    }
}

/// A server's logins and databases, and what is not changed here.
struct Known {
    service: Service,
    listing: Listing,
    branches: Vec<Branch>,
}

impl Known {
    async fn load(call: &Call, service: Service) -> Result<Self> {
        if service.status != "running" {
            return Err(told(format!("{} is not running. Start it to manage its users.", service.name)));
        }
        let c = container::creds(&call.app, &service);
        let mut listing = parsed(&c.engine, &within(call, &service, &Users(&c).list(), &[&c.password]).await?);
        let branches = Branch::all_of(&call.app, &service.id).await?;
        // Copies belong to their branches, which replace them.
        let copies: Vec<String> = branches.iter().flat_map(Branch::copies).collect();
        listing.databases.retain(|d| !copies.contains(d));
        // MongoDB lists one only once it has data.
        if !listing.databases.contains(&c.database) {
            listing.databases.insert(0, c.database);
        }
        Ok(Self { service, listing, branches })
    }

    fn reason(&self, name: &str) -> Option<String> {
        let cfg = self.service.database();
        if cfg["username"] == *name {
            return Some("Serve's own login".into());
        }
        if let Some(b) = self.branches.iter().find(|b| b.username == name) {
            return Some(format!("Login of branch {}", b.name));
        }
        is_system(cfg["engine"].as_str().unwrap_or_default(), name).then(|| "Built into the database".into())
    }

    /// A login that may be changed here.
    fn changeable(&self, text: &str) -> Result<String> {
        let name = username(text)?;
        if let Some(reason) = self.reason(&name) {
            return Err(told(format!("{name} is not changed here ({reason}).")));
        }
        if self.listing.users.contains(&name) { Ok(name) } else { Err(told(format!("There is no user named {name} in {}.", self.service.name))) }
    }

    fn chosen(&self, databases: Vec<String>) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for d in databases {
            if !self.listing.databases.contains(&d) {
                return Err(told(format!("There is no database named {d}.")));
            }
            if !out.contains(&d) {
                out.push(d);
            }
        }
        if out.is_empty() { Err(told("Choose at least one database.")) } else { Ok(out) }
    }
}

fn access(text: &str) -> Result<(Access, &'static str)> {
    let known = Access::of(text).ok_or_else(|| told("Choose what the user may do"))?;
    Ok((
        known,
        match known {
            Access::Read => "read only",
            Access::Write => "read and write",
            Access::Owner => "full access",
        },
    ))
}

/// The addresses of a login, with its password.
async fn addresses(call: &Call, s: &Service, name: &str, password: &str, database: &str) -> Result<Value> {
    let mut cfg = s.database().clone();
    cfg["username"] = json!(name);
    cfg["database"] = json!(database);
    let login = Login { username: name, password, database };
    let port = engine(cfg["engine"].as_str().unwrap_or_default()).map_or(0, |e| e.port);
    let public = names::outside(&call.app, s).await?.map(|o| database_url(&cfg, login, &o.host, o.port, Reach { public: true, verified: o.verified, ..Reach::default() }));
    Ok(json!({ "username": name, "password": password, "privateUrl": database_url(&cfg, login, s.private_host(), port, Reach::default()), "publicUrl": public }))
}

pub async fn list(call: &Call) -> Done {
    #[derive(FromRow)]
    struct Row {
        username: String,
        password: Option<String>,
        access: Option<String>,
        databases: sqlx::types::Json<Vec<String>>,
        created_at: chrono::DateTime<chrono::Utc>,
    }
    let me = call.member_who_can(Permission::ProjectsView).await?;
    let known = Known::load(call, database(call, &me).await?).await?;
    let rows: Vec<Row> =
        sqlx::query_as("select username, password, access, databases, created_at from database_user where service_id = $1").bind(&known.service.id).fetch_all(call.db()).await?;
    let mut out: Vec<(u8, String, Value)> = known
        .listing
        .users
        .iter()
        .map(|name| {
            let row = rows.iter().find(|r| r.username == *name);
            let reason = known.reason(name);
            // Those of this page first, then those it only shows.
            let rank = if reason.is_some() { 2 } else { u8::from(row.is_none()) };
            let shown = json!({
                "username": name, "managed": row.is_some(), "knowsPassword": row.is_some_and(|r| r.password.as_ref().is_some_and(|p| !p.is_empty())), "protectedReason": reason,
                "access": row.and_then(|r| r.access.as_ref()), "databases": row.map(|r| r.databases.0.clone()).unwrap_or_default(),
                "createdAt": row.map(|r| r.created_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
            });
            (rank, name.clone(), shown)
        })
        .collect();
    out.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let users: Vec<Value> = out.into_iter().map(|(.., u)| u).collect();
    Ok(json!({ "users": users, "databases": known.listing.databases, "mainDatabase": known.service.database()["database"] }))
}

pub async fn create(call: &Call) -> Done {
    #[derive(Deserialize)]
    struct Input {
        username: String,
        password: Option<String>,
        access: String,
        databases: Vec<String>,
    }
    let me = trusted(call, Permission::ServicesManage).await?;
    let s = database(call, &me).await?;
    let i: Input = call.arg(1)?;
    let (name, (right, label), password) = (username(&i.username)?, access(&i.access)?, password(i.password)?);
    let known = Known::load(call, s).await?;
    if let Some(reason) = known.reason(&name) {
        return Err(told(format!("The name {name} is taken ({reason}).")));
    }
    if known.listing.users.contains(&name) {
        return Err(told(format!("A user named {name} exists already.")));
    }
    let databases = known.chosen(i.databases)?;
    let c = container::creds(&call.app, &known.service);
    within(call, &known.service, &Users(&c).create(&name, &password, right, &databases), &[&c.password, &password]).await?;
    // The row of one that was removed outside Serve is replaced.
    sqlx::query(
        "insert into database_user (id, service_id, username, password, access, databases, created_by) values ($1, $2, $3, $4, $5, $6, $7)
         on conflict (service_id, username) do update set password = excluded.password, access = excluded.access, databases = excluded.databases, created_by = excluded.created_by,
           created_at = now(), updated_at = now()",
    )
    .bind(new_id())
    .bind(&known.service.id)
    .bind(&name)
    .bind(call.app.cipher.encrypt(&password))
    .bind(&i.access)
    .bind(json!(databases))
    .bind(&me.user.id)
    .execute(call.db())
    .await?;
    let s = &known.service;
    call.log_on(&me, s, "database.user-created", format!("Added user {name} to {} ({label} on {})", s.name, databases.join(", "))).await;
    addresses(call, s, &name, &password, &databases[0]).await
}

pub async fn change_password(call: &Call) -> Done {
    let me = trusted(call, Permission::ServicesManage).await?;
    let known = Known::load(call, database(call, &me).await?).await?;
    let name = known.changeable(&call.text(1)?)?;
    let password = password(call.arg(2)?)?;
    let s = &known.service;
    let c = container::creds(&call.app, s);
    within(call, s, &Users(&c).set_password(&name, &password), &[&c.password, &password]).await?;
    // One made outside Serve is known from now on; what it may do stays.
    let databases: sqlx::types::Json<Vec<String>> = sqlx::query_scalar(
        "insert into database_user (id, service_id, username, password, access, databases, created_by) values ($1, $2, $3, $4, null, '[]', $5)
         on conflict (service_id, username) do update set password = excluded.password, updated_at = now() returning databases",
    )
    .bind(new_id())
    .bind(&s.id)
    .bind(&name)
    .bind(call.app.cipher.encrypt(&password))
    .bind(&me.user.id)
    .fetch_one(call.db())
    .await?;
    call.log_on(&me, s, "database.user-password", format!("Changed the password of user {name} in {}", s.name)).await;
    addresses(call, s, &name, &password, databases.first().unwrap_or(&c.database)).await
}

pub async fn set_access(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let known = Known::load(call, database(call, &me).await?).await?;
    let name = known.changeable(&call.text(1)?)?;
    let kind = call.text(2)?;
    let (right, label) = access(&kind)?;
    let databases = known.chosen(call.arg(3)?)?;
    let s = &known.service;
    let c = container::creds(&call.app, s);
    within(call, s, &Users(&c).set_access(&name, right, &databases), &[&c.password]).await?;
    sqlx::query(
        "insert into database_user (id, service_id, username, password, access, databases, created_by) values ($1, $2, $3, null, $4, $5, $6)
         on conflict (service_id, username) do update set access = excluded.access, databases = excluded.databases, updated_at = now()",
    )
    .bind(new_id())
    .bind(&s.id)
    .bind(&name)
    .bind(&kind)
    .bind(json!(databases))
    .bind(&me.user.id)
    .execute(call.db())
    .await?;
    call.log_on(&me, s, "database.user-access", format!("Changed the access of user {name} in {} to {label} on {}", s.name, databases.join(", "))).await;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let known = Known::load(call, database(call, &me).await?).await?;
    let name = known.changeable(&call.text(1)?)?;
    let s = &known.service;
    let c = container::creds(&call.app, s);
    within(call, s, &Users(&c).remove(&name), &[&c.password]).await?;
    sqlx::query("delete from database_user where service_id = $1 and username = $2").bind(&s.id).bind(&name).execute(call.db()).await?;
    call.log_on(&me, s, "database.user-deleted", format!("Deleted user {name} from {}", s.name)).await;
    Ok(Value::Null)
}

/// The addresses of a login whose password Serve keeps.
pub async fn show_addresses(call: &Call) -> Done {
    let me = trusted(call, Permission::ProjectsView).await?;
    let s = database(call, &me).await?;
    let name = username(&call.text(1)?)?;
    let row: Option<(Option<String>, sqlx::types::Json<Vec<String>>)> =
        sqlx::query_as("select password, databases from database_user where service_id = $1 and username = $2").bind(&s.id).bind(&name).fetch_optional(call.db()).await?;
    let password = row.as_ref().and_then(|(p, _)| call.app.cipher.decrypt(p.as_deref()?)).filter(|p| !p.is_empty());
    let (Some((_, databases)), Some(password)) = (row, password) else {
        return Err(told("Serve does not know the password of this user. Change its password to get a URL."));
    };
    let database = databases.0.into_iter().next().unwrap_or_else(|| s.database()["database"].as_str().unwrap_or_default().to_owned());
    addresses(call, &s, &name, &password, &database).await
}

/* Branches */

async fn branching(call: &Call) -> Result<(Member, Service)> {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let s = Service::find(call.db(), &me, &call.text(0)?).await?;
    if branches::are_possible(&s) { Ok((me, s)) } else { Err(told("Branches are available for database services.")) }
}

async fn branch(call: &Call) -> Result<(Member, Branch, Service)> {
    let me = call.member_who_can(Permission::ServicesManage).await?;
    let b = Branch::find(&call.app, &call.text(0)?).await?.ok_or_else(|| told("Branch not found."))?;
    let s = Service::find(call.db(), &me, &b.service_id).await?;
    Ok((me, b, s))
}

/// The SQL that takes personal data out of the copies that ask for it.
pub async fn save_cleaning(call: &Call) -> Done {
    let (me, s) = branching(call).await?;
    if !can_clean(s.database()["engine"].as_str().unwrap_or_default()) {
        return Err(told("Clean-up SQL is available for PostgreSQL, MySQL, MariaDB and ClickHouse."));
    }
    let sql = call.arg::<Option<String>>(1)?.map(|q| q.trim().to_owned()).filter(|q| !q.is_empty());
    if sql.as_ref().is_some_and(|q| q.encode_utf16().count() > 64_000) {
        return Err(told("Keep the SQL under 64 KB."));
    }
    crate::databases::addons::save(&call.app, &s.id, json!({ "branchCleanupSql": sql })).await?;
    let what = if sql.is_some() { "Changed" } else { "Removed" };
    call.log_on(&me, &s, "database.branch-cleanup", format!("{what} the branch clean-up SQL of {}", s.name)).await;
    Ok(Value::Null)
}

pub async fn create_branch(call: &Call) -> Done {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct More {
        hide_personal_data: bool,
        source_branch_id: Option<String>,
        all_databases: bool,
    }
    let (me, s) = branching(call).await?;
    if s.status != "running" {
        return Err(told(format!("{} is not running. Start it to branch its data.", s.name)));
    }
    let name = call.text(1)?.trim().to_lowercase();
    let good = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let is_good = (1..=30).contains(&name.len()) && name.bytes().all(|b| good(b) || b == b'-') && name.bytes().next().is_some_and(good) && !name.ends_with('-');
    if !is_good {
        return Err(told("Use lowercase letters, digits and dashes, up to 30 characters, like feature-login"));
    }
    // A preview would take it over.
    if name.strip_prefix("pr-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return Err(told(format!("Names like {name} are kept for pull request previews. Choose another name.")));
    }
    let o: More = call.arg::<Option<More>>(2)?.unwrap_or_default();
    let all = Branch::all_of(&call.app, &s.id).await?;
    if all.iter().any(|b| b.name == name) {
        return Err(told(format!("A branch named {name} exists already.")));
    }
    let engine = s.database()["engine"].as_str().unwrap_or_default();
    let most = branches::most(engine);
    if all.len() >= most {
        return Err(told(format!("A database can have up to {most} branches. Delete one first.")));
    }
    let from = match o.source_branch_id.as_deref().filter(|i| !i.is_empty()) {
        None => None,
        Some(id) => {
            let b = all.iter().find(|b| b.id == id).ok_or_else(|| told("That branch is not there any more."))?;
            if b.preview_service_id.is_some() {
                return Err(told("Branches of pull request previews cannot be copied."));
            }
            if b.status != "ready" {
                return Err(told(format!("Branch {} is not ready. Try again when it is.", b.name)));
            }
            Some(b)
        }
    };
    // A copy of one without personal data has none either: once its source is gone, it copies the main data.
    let hide = o.hide_personal_data || from.is_some_and(|b| b.scrubbed);
    if o.all_databases {
        if branches::is_key_value(engine) {
            return Err(told("Only PostgreSQL, MySQL, MariaDB, MongoDB and ClickHouse branches can copy every database."));
        }
        if let Some(b) = from.filter(|b| !b.all_databases) {
            return Err(told(format!("Branch {} copied only the main database. Copy every database from the main data, or from a branch that copied every database.", b.name)));
        }
        // The SQL runs in the main one: the others would keep the real data.
        if hide {
            return Err(told("Hide personal data works on the main database only, so it cannot be combined with copying every database."));
        }
    }
    if hide && s.database()["branchCleanupSql"].as_str().is_none_or(|q| q.trim().is_empty()) {
        return Err(told("Add the clean-up SQL first: it is what hides the personal data."));
    }
    let new = Make { user_id: Some(&me.user.id), clean: hide, from: from.map(|b| b.id.as_str()), all_databases: o.all_databases, ..Make::default() };
    let made = branches::create(&call.app, &s, &name, new).await.map_err(|e| match e.downcast::<BadName>() {
        Ok(bad) => told(bad.0),
        Err(e) => Failure::from(e),
    })?;
    branches::queue(&call.app, &made.id, "create", &s.id, None).await?;
    let source = from.map(|b| format!(" from branch {}", b.name)).unwrap_or_default();
    let message =
        format!("Started branch {name} of {}{source}{}{}", s.name, if hide { " with personal data hidden" } else { "" }, if o.all_databases { ", every database" } else { "" });
    call.log_on(&me, &s, "database.branch", message).await;
    Ok(json!({ "id": made.id }))
}

pub async fn reset_branch(call: &Call) -> Done {
    let (_, b, s) = branch(call).await?;
    if matches!(b.status.as_str(), "creating" | "resetting" | "deleting") {
        return Err(told("This branch is busy. Try again when it is ready."));
    }
    if s.status != "running" {
        return Err(told(format!("{} is not running. Start it to copy its data.", s.name)));
    }
    sqlx::query("update database_branch set status = 'resetting', error = null, updated_at = now() where id = $1").bind(&b.id).execute(call.db()).await?;
    branches::queue(&call.app, &b.id, "reset", &s.id, None).await?;
    Ok(Value::Null)
}

/// `withChildren`: those copied from it go too, and those copied from them. Else they stay, and copy the main data
/// at their next reset.
pub async fn delete_branch(call: &Call) -> Done {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct More {
        with_children: bool,
    }
    let (me, b, s) = branch(call).await?;
    let o: More = call.arg::<Option<More>>(1)?.unwrap_or_default();
    let all = Branch::all_of(&call.app, &s.id).await?;
    let mut order = vec![&b.id];
    let mut names: Vec<&str> = Vec::new();
    let mut at = 0;
    while o.with_children && at < order.len() {
        let source = order[at];
        for child in all.iter().filter(|c| c.source_branch_id.as_ref() == Some(source)) {
            if !order.contains(&&child.id) {
                order.push(&child.id);
                names.push(&child.name);
            }
        }
        at += 1;
    }
    // The deepest first, and itself last.
    order.reverse();
    sqlx::query("update database_branch set status = 'deleting', updated_at = now() where id = any($1)").bind(&order).execute(call.db()).await?;
    for id in &order {
        branches::queue(&call.app, id, "delete", &s.id, None).await?;
    }
    let more = if names.is_empty() { String::new() } else { format!(" and the branches copied from it ({})", names.join(", ")) };
    call.log_on(&me, &s, "database.branch-deleted", format!("Deleted branch {} of {}{more}", b.name, s.name)).await;
    Ok(json!({ "deleted": order.len() }))
}
