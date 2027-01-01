//! Variables many services use.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

use super::{Call, Done, Failure, Result, told};
use crate::{
    access::{
        host_access::{Scope, Values, shared_use},
        permissions::Permission,
        session::Member,
    },
    common::{activity::Entry, ids::new_id},
    dashboard::Project,
    deploy::queue as deploys,
    variables::refs,
};

#[derive(Deserialize)]
pub struct Var {
    key: String,
    value: String,
}

/// The variables of an argument: each name once, and one a program can read.
pub fn checked(vars: Vec<Var>) -> Result<Vec<Var>> {
    let mut seen = BTreeSet::new();
    vars.into_iter()
        .enumerate()
        .map(|(i, v)| {
            let key = v.key.trim().to_owned();
            let good = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
            if !good {
                return Err(told(format!("{i}.key: Variable names use letters, numbers and underscores")));
            }
            if !seen.insert(key.clone()) {
                return Err(told(format!("{key} is defined twice.")));
            }
            Ok(Var { key, value: v.value })
        })
        .collect()
}

/// What a stack with host options passes into them is for admins of the Root organization.
pub async fn guard_host_stacks(call: &Call, me: &Member, scope: &Scope<'_>, vars: &[Var]) -> Result<()> {
    if me.is_instance_admin && me.is_root {
        return Ok(());
    }
    let after: Values = vars.iter().map(|v| (v.key.clone(), v.value.clone())).collect();
    let used = shared_use(&call.app, scope, &after).await?;
    if used.is_empty() {
        return Ok(());
    }
    let some = used.into_iter().take(3).collect::<Vec<_>>().join(", ");
    Err(told(format!("A compose file with host options uses {some}, so only admins of the Root organization can change it.")))
}

/// Replaces all of a scope's variables. `insert` takes the keys, ids and sealed values as arrays.
async fn write(call: &Call, tx: &mut PgConnection, insert: &'static str, first: &str, second: Option<&str>, vars: &[Var]) -> Result<()> {
    let ids: Vec<String> = vars.iter().map(|_| new_id()).collect();
    let keys: Vec<&str> = vars.iter().map(|v| v.key.as_str()).collect();
    let values: Vec<String> = vars.iter().map(|v| call.app.cipher.encrypt(&v.value)).collect();
    sqlx::query(insert).bind(ids).bind(keys).bind(values).bind(first).bind(second).execute(tx).await?;
    Ok(())
}

pub async fn save_organization(call: &Call) -> Done {
    let me = call.admin().await?;
    let vars = checked(call.arg(0)?)?;
    let id = &me.org.id;
    guard_host_stacks(call, &me, &Scope::Organization(id), &vars).await?;
    let mut tx = call.db().begin().await?;
    sqlx::query("delete from shared_var where organization_id = $1").bind(id).execute(&mut *tx).await?;
    write(call, &mut tx, "insert into shared_var (id, key, value, organization_id) select i, k, v, $4 from unnest($1::text[], $2::text[], $3::text[]) t(i, k, v)", id, None, &vars)
        .await?;
    tx.commit().await?;
    call.log(&me, Entry { action: "variables.shared", message: "Updated organization shared variables".into(), ..Entry::default() }).await;
    Ok(Value::Null)
}

/// Those of an environment.
pub async fn replace_environment(call: &Call, id: &str, vars: &[Var]) -> Result<()> {
    let mut tx = call.db().begin().await?;
    sqlx::query("delete from shared_var where environment_id = $1").bind(id).execute(&mut *tx).await?;
    let insert = "insert into shared_var (id, key, value, environment_id) select i, k, v, $4 from unnest($1::text[], $2::text[], $3::text[]) t(i, k, v)";
    write(call, &mut tx, insert, id, None, vars).await?;
    Ok(tx.commit().await?)
}

pub async fn save_project(call: &Call) -> Done {
    let me = call.member_who_can(Permission::VariablesEdit).await?;
    me.need(Permission::VariablesViewSecrets)?;
    let project = Project::open(call.db(), &me, &call.text(0)?).await?;
    let vars = checked(call.arg(1)?)?;
    guard_host_stacks(call, &me, &Scope::Project(&project.id), &vars).await?;
    let mut tx = call.db().begin().await?;
    sqlx::query("delete from shared_var where project_id = $1").bind(&project.id).execute(&mut *tx).await?;
    write(
        call,
        &mut tx,
        "insert into shared_var (id, key, value, project_id) select i, k, v, $4 from unnest($1::text[], $2::text[], $3::text[]) t(i, k, v)",
        &project.id,
        None,
        &vars,
    )
    .await?;
    tx.commit().await?;
    let message = format!("Updated shared variables of {}", project.name);
    call.log(&me, Entry { project_id: Some(&project.id), action: "variables.shared", message, ..Entry::default() }).await;
    Ok(Value::Null)
}

/// What an organization's services on one server get as `${{server.KEY}}`.
pub async fn save_server(call: &Call) -> Done {
    let me = call.admin().await?;
    let server: Option<(String, String)> =
        sqlx::query_as("select id, name from server where id = $1 and (owner_organization_id = $2 or organization_ids is null or $2 = any(organization_ids))")
            .bind(call.text(0)?)
            .bind(&me.org.id)
            .fetch_optional(call.db())
            .await?;
    let (id, name) = server.ok_or_else(|| told("Server not found."))?;
    let vars = checked(call.arg(1)?)?;
    guard_host_stacks(call, &me, &Scope::Server(&id, &me.org.id), &vars).await?;
    let mut tx = call.db().begin().await?;
    sqlx::query("delete from server_var where server_id = $1 and organization_id = $2").bind(&id).bind(&me.org.id).execute(&mut *tx).await?;
    let insert = "insert into server_var (id, key, value, server_id, organization_id) select i, k, v, $4, $5 from unnest($1::text[], $2::text[], $3::text[]) t(i, k, v)";
    write(call, &mut tx, insert, &id, Some(&me.org.id), &vars).await?;
    tx.commit().await?;
    call.log(&me, Entry { action: "variables.shared", message: format!("Updated the variables of server {name}"), ..Entry::default() }).await;
    Ok(Value::Null)
}

#[derive(Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum Changed {
    Project { project_id: String },
    Server { server_id: String },
    Organization(String),
}

/// Deploys the running services whose variables use the ones that changed.
pub async fn redeploy_users(call: &Call) -> Done {
    let me = call.member_who_can(Permission::ServicesDeploy).await?;
    let changed: Changed = call.arg(0)?;
    let (scopes, project, server): (&[&str], _, _) = match &changed {
        Changed::Project { project_id } => (&["project"], Some(Project::open(call.db(), &me, project_id).await?.id), None),
        Changed::Server { server_id } => (&["server"], None, Some(server_id)),
        Changed::Organization(s) if s == "org" => (&["org", "team"], None, None),
        Changed::Organization(_) => return Err(told("Choose what changed")),
    };
    let services: Vec<(String, String)> = sqlx::query_as(
        "select s.id, s.environment_id from service s join environment e on e.id = s.environment_id join project p on p.id = e.project_id
         where p.organization_id = $1 and ($2::text is null or p.id = $2) and ($3::text is null or s.server_id = $3) and ($4::text[] is null or p.id = any($4))
           and s.status in ('running', 'failed', 'crashed')",
    )
    .bind(&me.org.id)
    .bind(project)
    .bind(server)
    .bind(&me.project_ids)
    .fetch_all(call.db())
    .await?;
    let of = |i: usize| services.iter().map(|s| if i == 0 { s.0.clone() } else { s.1.clone() }).collect::<Vec<_>>();
    let own: Vec<(String, String)> = sqlx::query_as("select service_id, value from env_var where service_id = any($1)").bind(of(0)).fetch_all(call.db()).await?;
    let shared: Vec<(String, String)> = sqlx::query_as("select environment_id, value from shared_var where environment_id = any($1)").bind(of(1)).fetch_all(call.db()).await?;
    let uses = |sealed: &str| {
        let value = call.app.cipher.decrypt(sealed).unwrap_or_default();
        refs::names(&value).any(|n| n.split_once('.').is_some_and(|(scope, _)| scopes.contains(&scope.to_lowercase().as_str())))
    };
    let with = |rows: Vec<(String, String)>| rows.into_iter().filter(|(_, v)| uses(v)).map(|(id, _)| id).collect::<BTreeSet<_>>();
    let (own, shared) = (with(own), with(shared));
    let mut count = 0;
    for (id, environment) in &services {
        if own.contains(id) || shared.contains(environment) {
            deploys::queue(&call.app, id, "redeploy", deploys::New { user_id: Some(me.user.id.clone()), ..deploys::New::default() }).await?;
            count += 1;
        }
    }
    Ok(json!({ "count": count }))
}

impl From<deploys::Failed> for Failure {
    fn from(e: deploys::Failed) -> Self {
        match e {
            deploys::Failed::Refused(why) => Self::Told(why),
            deploys::Failed::Database(e) => e.into(),
            deploys::Failed::Read(e) => e.into(),
        }
    }
}
