//! Backups of databases and stacks.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::FromRow;

use super::{Call, Done, Result, given, is_cron, told};
use crate::{
    access::{limits::require_not_full, permissions::Permission, session::Member},
    backups::{
        self, Backup,
        database::is_free_name,
        restore::contents,
        take::{ALL, choices},
        volumes,
    },
    common::ids::new_id,
    compose,
    dashboard::Service,
    databases::users,
    deploy::Cancel,
    worker::queue::{Job, enqueue},
};

async fn keeper(call: &Call) -> Result<Member> {
    call.member_who_can(Permission::DatabasesBackups).await
}

/// A backup, with the service it is of.
async fn found(call: &Call, me: &Member) -> Result<(Backup, Service)> {
    let b = Backup::load(call.db(), &call.text(0)?).await?.ok_or_else(|| told("Backup not found."))?;
    let s = Service::find(call.db(), me, &b.service_id).await?;
    Ok((b, s))
}

/// Storages have to be of the organization.
async fn check_storages(call: &Call, me: &Member, ids: &[&str], problem: &str) -> Result<()> {
    let own: Vec<String> = sqlx::query_scalar("select id from s3_destination where id = any($1) and organization_id = $2").bind(ids).bind(&me.org.id).fetch_all(call.db()).await?;
    if ids.iter().all(|id| own.iter().any(|o| o == id)) { Ok(()) } else { Err(told(problem)) }
}

/// Other settings for one backup.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Choice {
    #[serde(default, deserialize_with = "given")]
    s3_destination_id: Option<Option<String>>,
    copies: Option<Vec<String>>,
    local: Option<bool>,
    users: Option<bool>,
    encrypt: Option<bool>,
}

async fn check_choice(call: &Call, me: &Member, given: Value) -> Result<Value> {
    let c: Choice = serde_json::from_value(given).map_err(|e| told(format!("Invalid input: {e}")))?;
    let mut out = Map::new();
    if let Some(main) = &c.s3_destination_id {
        out.insert("s3DestinationId".into(), json!(main));
    }
    let main = c.s3_destination_id.flatten().filter(|d| !d.is_empty());
    if c.copies.as_ref().is_some_and(|c| c.len() > 20) {
        return Err(told("copies: Choose at most 20"));
    }
    if let Some(copies) = &c.copies {
        out.insert("copies".into(), json!(copies.iter().filter(|c| Some(*c) != main.as_ref()).collect::<Vec<_>>()));
    }
    for (key, on) in [("local", c.local), ("users", c.users), ("encrypt", c.encrypt)] {
        if let Some(on) = on {
            out.insert(key.into(), json!(on));
        }
    }
    // Others than the saved ones are for roles that may change those.
    if !out.is_empty() && !me.can(Permission::ServicesManage) {
        return Err(told("Your role can back up with the saved settings only."));
    }
    let all: Vec<&str> = main.iter().chain(c.copies.iter().flatten()).map(String::as_str).filter(|i| !i.is_empty()).collect();
    check_storages(call, me, &all, "Choose backup storage of this organization.").await?;
    // Whatever the setting is now: a passphrase that is set before the job runs still counts.
    if c.encrypt == Some(false) && !me.is_admin {
        return Err(told("Only organization admins can back up without encryption."));
    }
    Ok(Value::Object(out))
}

pub async fn create(call: &Call) -> Done {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct More {
        databases: Option<Vec<String>>,
        choice: Option<Value>,
    }
    let me = keeper(call).await?;
    let s = Service::find(call.db(), &me, &call.text(0)?).await?;
    let mut target: Option<String> = call.arg(1)?;
    let more: More = call.arg::<Option<More>>(2)?.unwrap_or_default();
    match s.r#type.as_str() {
        "database" => target = None,
        "compose" | "app" => {
            let known = target.as_ref().is_some_and(|t| s.compose_backups.as_ref().is_some_and(|b| b[t].is_object()));
            if !known {
                return Err(told("Add this backup first."));
            }
        }
        _ => return Err(told("Backups are available for databases and compose stacks.")),
    }
    if s.status != "running" {
        return Err(told(format!("Start the {} before backing it up.", if s.is_database() { "database" } else { "service" })));
    }
    require_not_full(&call.app, &me.org.id, "backupStorage").await?;
    let mut databases = more.databases.filter(|d| target.is_none() && !d.is_empty());
    if let Some(list) = &mut databases {
        if list.iter().any(|d| d.is_empty() || d.encode_utf16().count() > 128) {
            return Err(told("databases: Not the name of a database"));
        }
        // A mistake in a name is told now, not by the job.
        if let Ok(there) = users::databases(&call.app, &s).await {
            let cfg = s.database();
            let known = |d: &String| there.contains(d) || cfg["database"] == **d || d == ALL || d.starts_with('!') || (d == "postgres" && cfg["engine"] == "postgres");
            if let Some(missing) = list.iter().find(|d| !known(d)) {
                return Err(told(format!("There is no database named {missing}.")));
            }
        }
        let mut seen = std::collections::HashSet::new();
        list.retain(|d| seen.insert(d.clone()));
    }
    let choice = match more.choice.filter(|c| target.is_none() && !c.is_null()) {
        Some(c) => Some(check_choice(call, &me, c).await?),
        None => None,
    };
    let id = new_id();
    sqlx::query("insert into backup (id, service_id, target, trigger, databases) values ($1, $2, $3, 'manual', $4)")
        .bind(&id)
        .bind(&s.id)
        .bind(&target)
        .bind(databases.map(|d| json!(d)))
        .execute(call.db())
        .await?;
    let mut payload = json!({ "backupId": id });
    if let Some(c) = choice {
        payload["choice"] = c;
    }
    enqueue(call.db(), Job { kind: "backup.run", payload, key: Some(&format!("backup:{}", s.id)), ..Job::default() }).await?;
    Ok(json!({ "id": id }))
}

/// The databases a backup of a service can take, and those its backups take now.
pub async fn database_choices(call: &Call) -> Done {
    let me = keeper(call).await?;
    let s = Service::find(call.db(), &me, &call.text(0)?).await?;
    let cfg = s.database();
    if !cfg.is_object() {
        return Err(told("Not a database."));
    }
    let main = &cfg["database"];
    if s.status != "running" || !users::has_users(cfg["engine"].as_str().unwrap_or_default()) {
        return Ok(json!({ "supported": false, "databases": [], "selected": null, "main": main }));
    }
    let all = choices(&call.app, &s).await?.map_or_else(|| json!([main]), |a| json!(a));
    Ok(json!({ "supported": true, "databases": all, "selected": cfg["backupDatabases"], "main": main, "engine": cfg["engine"] }))
}

/// What a restore can choose from, and where else it can go.
pub async fn restore_choices(call: &Call) -> Done {
    #[derive(FromRow)]
    struct Other {
        id: String,
        name: String,
        status: String,
        database: Option<String>,
        project: String,
        project_id: String,
    }
    let me = keeper(call).await?;
    let (b, s) = found(call, &me).await?;
    if b.status != "success" {
        return Err(told("Backup not found."));
    }
    let passphrase: Option<String> = call.arg(1)?;
    // One that cannot be listed (its database is stopped, say) can still be restored as a whole.
    let (inside, unreadable) = match contents(&call.app, &Cancel::default(), &b.id, passphrase.as_deref()).await {
        Ok(c) => (c, None),
        Err(e) => (Default::default(), format!("{e:#}").lines().last().map(|l| l.chars().take(300).collect::<String>())),
    };
    let others: Vec<Other> = if b.target.is_some() {
        Vec::new()
    } else {
        sqlx::query_as(
            "select s.id, s.name, s.status, s.database->>'database' as database, p.name as project, p.id as project_id from service s join project p on p.id = s.project_id
             where p.organization_id = $1 and s.type = 'database' and s.id <> $2 and s.database->>'engine' = $3",
        )
        .bind(&me.org.id)
        .bind(&s.id)
        .bind(s.database()["engine"].as_str())
        .fetch_all(call.db())
        .await?
    };
    let others: Vec<Value> = others
        .into_iter()
        .filter(|o| me.can_access_project(&o.project_id))
        .map(|o| json!({ "id": o.id, "name": o.name, "project": o.project, "running": o.status == "running", "database": o.database.unwrap_or_default() }))
        .collect();
    let existing = if b.target.is_none() && s.status == "running" { choices(&call.app, &s).await?.unwrap_or_default() } else { Vec::new() };
    let mut out = serde_json::to_value(inside).map_err(anyhow::Error::from)?;
    out["encrypted"] = json!(b.filename.as_ref().is_some_and(|f| f.ends_with(".enc")));
    out["existing"] = json!(existing.into_iter().filter(|d| !is_system(d)).collect::<Vec<_>>());
    out["unreadable"] = json!(unreadable);
    out["main"] = json!(s.database()["database"].as_str().unwrap_or_default());
    out["service"] = json!({ "id": s.id, "name": s.name });
    out["others"] = json!(others);
    Ok(out)
}

fn is_system(name: &str) -> bool {
    ["mysql", "sys", "information_schema", "performance_schema", "postgres", "template0", "template1", "admin", "local", "config"].contains(&name)
}

pub async fn restore(call: &Call) -> Done {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct Input {
        backup_first: bool,
        users: bool,
        into: Option<String>,
        databases: Vec<String>,
        renames: HashMap<String, String>,
        tables: Vec<String>,
        passphrase: Option<String>,
    }
    let me = keeper(call).await?;
    // It replaces data that is in use.
    if !me.is_admin {
        return Err(told("Only organization admins can restore backups."));
    }
    let (b, source) = found(call, &me).await?;
    if b.status != "success" {
        return Err(told("Backup not found."));
    }
    let o: Input = call.arg::<Option<Input>>(1)?.unwrap_or_default();
    let into = o.into.as_deref().filter(|i| !i.is_empty() && *i != source.id);
    let s = match into {
        Some(id) => Service::find(call.db(), &me, id).await?,
        None => source.clone(),
    };
    let engine = s.database()["engine"].as_str().unwrap_or_default().to_owned();
    if into.is_some() && (b.target.is_some() || !s.is_database() || s.database()["engine"] != source.database()["engine"]) {
        return Err(told("Restore into a database of the same kind."));
    }
    if let Some(name) = o.renames.values().find(|n| !is_free_name(n)) {
        return Err(told(format!("\"{name}\" cannot be a database name. Use letters, digits, _ and -.")));
    }
    let main = s.database()["database"].as_str().unwrap_or_default();
    let or_main = |name: &str| if name.is_empty() { main.to_owned() } else { name.to_owned() };
    // Two databases never go into one: their tables would mix.
    if b.target.is_none() && o.tables.is_empty() {
        let from = if o.databases.is_empty() {
            let inside = contents(&call.app, &Cancel::default(), &b.id, o.passphrase.as_deref()).await;
            inside.map(|c| c.databases.into_iter().map(|d| d.name).collect()).unwrap_or_default()
        } else {
            o.databases.clone()
        };
        let mut seen: HashMap<String, String> = HashMap::new();
        for name in from {
            let to = o.renames.get(&name).filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| or_main(&name));
            if let Some(other) = seen.insert(to.clone(), name.clone()) {
                return Err(told(format!("{} and {} would both go into {to}. Choose another database for one of them.", or_main(&other), or_main(&name))));
            }
        }
    }
    if !o.tables.is_empty() {
        if o.databases.len() > 1 {
            return Err(told("Choose one database to restore single tables from."));
        }
        if engine == "clickhouse" {
            return Err(told(
                "Single tables cannot be restored for ClickHouse: its backups name the original database in every table and view, and putting a table's rows back would run its materialized views a second time. Restore the whole backup into another ClickHouse service and copy the table from there.",
            ));
        }
        if !matches!(engine.as_str(), "postgres" | "mysql" | "mariadb") {
            return Err(told("Single tables can be restored for Postgres, MySQL and MariaDB."));
        }
        if o.tables.iter().any(|t| t.is_empty() || t.encode_utf16().count() > 200) {
            return Err(told("A table name is not valid."));
        }
    }
    if s.status != "running" {
        return Err(told(format!("Start the {} before restoring.", if s.is_database() { "database" } else { "service" })));
    }
    // One at a time for each service: a second one would replace what the first restored.
    let mut tx = call.db().begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('serve-restore:' || $1))").bind(&s.id).execute(&mut *tx).await?;
    let started =
        sqlx::query("update backup set restore_status = 'running' where id = $1 and not exists (select 1 from backup where service_id = $2 and restore_status = 'running')")
            .bind(&b.id)
            .bind(&b.service_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    tx.commit().await?;
    if started == 0 {
        return Err(told(format!("A restore of {} is already queued or running. Wait for it to finish.", s.name)));
    }
    let mut payload = json!({ "backupId": b.id, "backupFirst": o.backup_first, "users": o.users });
    if into.is_some() {
        payload["into"] = json!(s.id);
    }
    for (key, value, empty) in
        [("databases", json!(o.databases), o.databases.is_empty()), ("renames", json!(o.renames), o.renames.is_empty()), ("tables", json!(o.tables), o.tables.is_empty())]
    {
        if !empty {
            payload[key] = value;
        }
    }
    if let Some(p) = o.passphrase.filter(|p| !p.is_empty()) {
        payload["passphrase"] = json!(call.app.cipher.encrypt(&p));
    }
    enqueue(call.db(), Job { kind: "backup.import", payload, key: Some(&format!("backup:{}", s.id)), ..Job::default() }).await?;
    call.log_on(&me, &s, "backup.restore", format!("Restoring {} from a backup", s.name)).await;
    Ok(Value::Null)
}

/// Restores a backup into a database nobody uses, and counts what came back.
pub async fn test(call: &Call) -> Done {
    let me = keeper(call).await?;
    let (b, s) = found(call, &me).await?;
    if b.status != "success" || b.target.is_some() {
        return Err(told("Only database backups can be tested."));
    }
    if b.verify_status.as_deref() == Some("running") {
        return Err(told("This backup is being tested already."));
    }
    sqlx::query("update backup set verify_status = 'running', verify_error = null where id = $1").bind(&b.id).execute(call.db()).await?;
    let key = format!("backup-verify:{}", s.id);
    enqueue(call.db(), Job { kind: "backup.verify", payload: json!({ "backupId": b.id }), key: Some(&key), ..Job::default() }).await?;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = keeper(call).await?;
    let (b, _) = found(call, &me).await?;
    if b.restore_status.as_deref() == Some("running") {
        return Err(told("This backup is being restored. Delete it once the restore ends."));
    }
    backups::delete_files(&call.app, &b).await?;
    sqlx::query("delete from backup where id = $1").bind(&b.id).execute(call.db()).await?;
    Ok(Value::Null)
}

/* Parts of a stack, and volumes of apps */

async fn stack(call: &Call) -> Result<(Member, Service, String)> {
    let me = keeper(call).await?;
    if !me.is_admin {
        return Err(told("Only organization admins can change backups."));
    }
    let s = Service::find(call.db(), &me, &call.text(0)?).await?;
    if !matches!(s.r#type.as_str(), "compose" | "app") {
        return Err(told("Backups of volumes and folders are for apps and compose stacks."));
    }
    Ok((me, s, call.text(1)?))
}

fn has(s: &Service, key: &str) -> bool {
    s.compose_backups.as_ref().is_some_and(|b| b[key].is_object())
}

/// Saves the settings of one part, in one statement: two saves at the same moment both stay. None: it goes.
async fn save(call: &Call, s: &Service, key: &str, config: Option<Value>, only_if_there: Option<bool>) -> Result<bool> {
    let done = sqlx::query(
        "update service set compose_backups = nullif(coalesce(compose_backups, '{}'::jsonb) - $2 || case when $3::jsonb is null then '{}'::jsonb else jsonb_build_object($2, $3::jsonb) end, '{}'::jsonb)
         where id = $1 and ($4::boolean is null or coalesce(compose_backups, '{}'::jsonb) ? $2 = $4)",
    )
    .bind(&s.id)
    .bind(key)
    .bind(config)
    .bind(only_if_there)
    .execute(call.db())
    .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn add_part(call: &Call) -> Done {
    let (me, s, key) = stack(call).await?;
    if has(&s, &key) {
        return Ok(json!({ "key": key }));
    }
    let (kind, name) = backups::outside::parse_key(&key).ok_or_else(|| told("Unknown backup."))?;
    if kind == "db" {
        let content = s.compose.as_ref().filter(|_| s.r#type == "compose").and_then(|c| c["content"].as_str()).unwrap_or_default();
        let known =
            compose::yaml::parse_any(content).is_ok_and(|f| f.get("services").cloned().unwrap_or_default()[name]["image"].as_str().and_then(backups::outside::engine).is_some());
        if !known {
            return Err(told(format!("{name} is not a database container of this stack.")));
        }
    } else {
        let m = call.app.machine(&s.server_id).await?;
        if !volumes::of_service(&m, &s.id).await?.iter().any(|v| v.kind == kind && v.source == name) {
            return Err(told(format!("{name} is not mounted by this stack. Start the stack first.")));
        }
    }
    save(call, &s, &key, Some(json!({ "schedule": null, "retention": 7 })), Some(false)).await?;
    call.log_on(&me, &s, "backup.add", format!("Added a backup of {name} to {}", s.name)).await;
    Ok(json!({ "key": key }))
}

pub async fn save_part(call: &Call) -> Done {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        schedule: Option<String>,
        retention: i64,
        retention_s3: Option<i64>,
        s3_destination_id: Option<String>,
        local: Option<bool>,
        #[serde(default, deserialize_with = "given")]
        timeout_minutes: Option<Option<i64>>,
        low_priority: Option<bool>,
        /// A new one encrypts from now on, null stops that; left out, it stays.
        #[serde(default, deserialize_with = "given")]
        passphrase: Option<Option<String>>,
        copy_destination_ids: Option<Vec<String>>,
    }
    let (me, s, key) = stack(call).await?;
    let i: Input = call.arg(2)?;
    super::whole(i.retention, "retention", 1, 365)?;
    if let Some(n) = i.retention_s3 {
        super::whole(n, "retentionS3", 1, 3650)?;
    }
    if let Some(n) = i.timeout_minutes.flatten() {
        super::whole(n, "timeoutMinutes", 1, 10_080)?;
    }
    if let Some(p) = i.passphrase.iter().flatten().next() {
        super::sized(p, "passphrase", 8, 200, "Use at least 8 characters for the passphrase")?;
    }
    if !has(&s, &key) {
        return Err(told("Add this backup first."));
    }
    if i.schedule.as_deref().is_some_and(|c| !c.is_empty() && !is_cron(c, 5..=6)) {
        return Err(told("The backup schedule is not a valid cron expression."));
    }
    let all: Vec<&str> = i.copy_destination_ids.iter().flatten().chain(&i.s3_destination_id).map(String::as_str).filter(|d| !d.is_empty()).collect();
    check_storages(call, &me, &all, "Backup storage not found.").await?;
    let kept = s.compose_backups.as_ref().map(|b| b[&key]["passphrase"].clone()).unwrap_or_default();
    let mut config = json!({ "schedule": i.schedule, "retention": i.retention, "retentionS3": i.retention_s3, "s3DestinationId": i.s3_destination_id });
    // It comes back to nobody's browser.
    config["passphrase"] = match i.passphrase {
        None => kept,
        Some(p) => p.filter(|p| !p.is_empty()).map_or(Value::Null, |p| json!(call.app.cipher.encrypt(&p))),
    };
    for (name, value) in [
        ("local", i.local.map(|v| json!(v))),
        ("timeoutMinutes", i.timeout_minutes.map(|v| json!(v))),
        ("lowPriority", i.low_priority.map(|v| json!(v))),
        ("copyDestinationIds", i.copy_destination_ids.map(|v| json!(v))),
    ] {
        if let Some(value) = value {
            config[name] = value;
        }
    }
    if save(call, &s, &key, Some(config), Some(true)).await? { Ok(Value::Null) } else { Err(told("This backup was removed. Reload the page.")) }
}

/// The backups that were taken stay.
pub async fn remove_part(call: &Call) -> Done {
    let (me, s, key) = stack(call).await?;
    if has(&s, &key) {
        save(call, &s, &key, None, None).await?;
        let name = backups::outside::parse_key(&key).map_or(key.as_str(), |(_, n)| n);
        call.log_on(&me, &s, "backup.remove", format!("Stopped backing up {name} in {}", s.name)).await;
    }
    Ok(Value::Null)
}
