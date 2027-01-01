//! Services as a whole: started, removed, copied, moved.

pub mod catalog;
pub mod copies;
pub mod leftovers;
pub mod lifecycle;
pub mod moves;
pub mod previews;
pub mod teardown;

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
};

use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::{
    common::ids::{new_id, slugify},
    variables::refs::reference_name,
};

/// One after another for the same key: two pushes to a pull request must not both make its preview.
pub async fn turn(key: &str) -> OwnedMutexGuard<()> {
    static TURNS: LazyLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = LazyLock::new(Mutex::default);
    let lock = {
        let mut all = TURNS.lock().expect("nothing panics while it is held");
        // Those nobody waits for go.
        all.retain(|_, l| Arc::strong_count(l) > 1);
        all.entry(key.to_owned()).or_default().clone()
    };
    lock.lock_owned().await
}

/// Whether another service of an environment answers to a name in references.
pub async fn is_name_taken(db: &PgPool, environment_id: &str, name: &str, except: Option<&str>) -> sqlx::Result<bool> {
    let names: Vec<String> =
        sqlx::query_scalar("select name from service where environment_id = $1 and id is distinct from $2").bind(environment_id).bind(except).fetch_all(db).await?;
    let wanted = reference_name(name);
    Ok(names.iter().any(|n| reference_name(n) == wanted))
}

/// A name no other service there has: postgresql, then postgresql-2…
pub async fn free_name(db: &PgPool, environment_id: &str, name: &str) -> sqlx::Result<String> {
    if !is_name_taken(db, environment_id, name, None).await? {
        return Ok(name.to_owned());
    }
    for i in 2..100 {
        let next = format!("{name}-{i}");
        if !is_name_taken(db, environment_id, &next, None).await? {
            return Ok(next);
        }
    }
    Ok(format!("{name}-{}", &new_id()[..6]))
}

pub async fn is_slug_taken(db: &PgPool, slug: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("select exists (select 1 from service where slug = $1)").bind(slug).fetch_one(db).await
}

/// What containers, volumes and automatic names of a service are called.
pub async fn free_slug(db: &PgPool, name: &str) -> sqlx::Result<String> {
    let base = slugify(name, 28);
    loop {
        let slug = format!("{base}-{}", &new_id()[..6]);
        if !is_slug_taken(db, &slug).await? {
            return Ok(slug);
        }
    }
}

/// A runtime without data and networks that were made outside Serve: they stay with the original. Two containers
/// on one data folder break it.
pub fn without_outside(runtime: &Value) -> Value {
    let mut out = runtime.clone();
    if let Some(volumes) = out["volumes"].as_array_mut() {
        volumes.retain(|v| v["external"] != true);
    }
    out["networks"] = json!([]);
    out
}

/// The same without what reaches the machine, for a copy made by someone who may not give that.
pub fn without_host_access(runtime: &Value) -> Value {
    let mut out = without_outside(runtime);
    if let Some(volumes) = out["volumes"].as_array_mut() {
        volumes.retain(|v| v["kind"] != "bind");
    }
    for (key, value) in [("ports", json!([])), ("privileged", json!(false)), ("capAdd", json!([])), ("securityOpt", json!([])), ("gpus", Value::Null), ("devices", json!([]))] {
        out[key] = value;
    }
    // Swap, and a share of the CPU over the usual, get past the organization's limits on a shared server.
    if out["swapLimit"].as_f64().is_some_and(|s| s != 0.0) || out["swapLimit"].as_str().is_some_and(|s| !s.is_empty()) {
        out["swapLimit"] = Value::Null;
    }
    if out["cpuWeight"].as_f64().is_some_and(|w| w > 1024.0) {
        out["cpuWeight"] = Value::Null;
    }
    out
}

/// Whether it keeps data or names outside Serve: it stays on its server then.
pub fn uses_outside(runtime: &Value, database: &Value) -> bool {
    let filled = |v: &Value| v.as_array().is_some_and(|a| !a.is_empty());
    database["dataVolume"].as_str().is_some_and(|v| !v.is_empty())
        || runtime["volumes"].as_array().into_iter().flatten().any(|v| v["external"] == true)
        || filled(&runtime["networks"])
}
