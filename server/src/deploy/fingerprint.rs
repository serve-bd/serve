//! Whether settings changed since the running deployment.

use serde_json::{Map, Value, json};

use crate::{App, common::crypto::sha256_hex, dashboard::Service};

/// JSON with its keys in order, so the same settings always give the same text. Null and left out differ
/// only for the caller: it leaves out what it does not want.
fn stable(v: &Value) -> String {
    match v {
        Value::Array(a) => format!("[{}]", a.iter().map(stable).collect::<Vec<_>>().join(",")),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            format!("{{{}}}", keys.iter().map(|k| format!("{}:{}", json!(k), stable(&o[*k]))).collect::<Vec<_>>().join(","))
        }
        v => v.to_string(),
    }
}

/// These keys of an object, those that are there.
fn only(v: &Value, keys: &[&str]) -> Value {
    keys.iter().filter_map(|k| Some(((*k).to_owned(), v.get(k)?.clone()))).collect::<Map<_, _>>().into()
}

/// A hash of everything a deploy reads that only a deploy applies. Domains, maintenance and proxy settings
/// apply on their own; stored secrets are compared decrypted: saving the same value again is no change.
pub async fn of(app: &App, s: &Service, server_vars_of: Option<&str>) -> sqlx::Result<String> {
    let open = |v: &str| app.cipher.decrypt(v).unwrap_or_default();
    let organization: String = sqlx::query_scalar("select organization_id from project where id = $1").bind(&s.project_id).fetch_one(&app.db).await?;
    let mut own: Vec<(String, String, bool, bool, bool)> =
        sqlx::query_as("select key, value, build_time, runtime, literal from env_var where service_id = $1").bind(&s.id).fetch_all(&app.db).await?;
    sort_by_locale(&mut own, |v| v.0.clone());
    let vars: Vec<Value> = own
        .iter()
        .map(|(key, value, build, runtime, literal)| {
            let mut v = json!({ "key": key, "value": open(value), "build": build, "runtime": runtime });
            if *literal {
                v["literal"] = json!(true);
            }
            v
        })
        .collect();
    let mut replica_vars = s.replica_vars.clone().filter(Value::is_object).unwrap_or_else(|| json!({}));
    for v in replica_vars.as_object_mut().into_iter().flat_map(|o| o.values_mut()).filter_map(Value::as_object_mut).flat_map(Map::values_mut) {
        *v = json!(open(v.as_str().unwrap_or_default()));
    }
    let nothing = Value::Null;
    let compose = s.compose.as_ref().filter(|c| c.is_object());
    let mut texts: Vec<&str> = vars.iter().filter_map(|v| v["value"].as_str()).collect();
    texts.extend(replica_vars.as_object().into_iter().flat_map(|o| o.values()).filter_map(Value::as_object).flat_map(Map::values).filter_map(Value::as_str));
    texts.push(compose.and_then(|c| c["content"].as_str()).unwrap_or_default());
    let texts = texts.join("\n");
    let mut shared: Vec<(String, String, String)> = Vec::new();
    if texts.contains("${{") {
        shared = sqlx::query_as(
            "select case when environment_id is not null then 'environment' when project_id is not null then 'project' else 'org' end, key, value from shared_var
             where environment_id = $1 or project_id = $2 or organization_id = $3
             union all select 'server', key, value from server_var where server_id = $4 and organization_id = $3",
        )
        .bind(&s.environment_id)
        .bind(&s.project_id)
        .bind(&organization)
        .bind(server_vars_of.unwrap_or(&s.server_id))
        .fetch_all(&app.db)
        .await?;
        shared.retain(|(_, key, _)| texts.contains(&format!(".{key}}}}}")));
        sort_by_locale(&mut shared, |v| format!("{}.{}", v.0, v.1));
    }
    let shared: Vec<Value> = shared.iter().map(|(scope, key, value)| json!({ "scope": scope, "key": key, "value": open(value) })).collect();
    let source = s.source.as_ref().filter(|v| v.is_object()).unwrap_or(&nothing);
    let source = match source["type"].as_str() {
        Some("git") => json!({ "type": "git", "repository": source["repository"], "branch": source["branch"], "credentialId": source["credentialId"] }),
        Some("image") => json!({ "type": "image", "image": source["image"], "registryId": source["registryId"], "registryUsername": source["registryUsername"] }),
        _ => source.clone(),
    };
    let mut build = s.build.clone().unwrap_or_default();
    if let Some(b) = build.as_object_mut() {
        b.remove("noCacheOnce");
    }
    let database = s.database.as_ref().filter(|d| d.is_object()).map_or(Value::Null, |d| {
        only(
            d,
            &[
                "engine",
                "version",
                "image",
                "publicPort",
                "publicBind",
                "charset",
                "collation",
                "customConfig",
                "extraArgs",
                "dataMountPath",
                "dataVolume",
                "pgdata",
                "tls",
                "healthcheck",
            ],
        )
    });
    let compose = compose.map_or(Value::Null, |c| only(c, &["mode", "content", "path", "ports", "isolated"]));
    let text = stable(&json!({
        "type": s.r#type,
        "serverId": s.server_id,
        "hostname": s.hostname,
        "distribution": s.distribution,
        "source": source,
        "build": build,
        "runtime": s.runtime,
        "database": database,
        "compose": compose,
        "vars": vars,
        "replicaVars": replica_vars,
        "shared": shared,
    }));
    Ok(sha256_hex(&text)[..32].to_owned())
}

/// The order of localeCompare(): hashes that Node wrote stay right.
fn sort_by_locale<T>(list: &mut [T], key: impl Fn(&T) -> String) {
    let order = icu_collator::Collator::try_new(Default::default(), Default::default()).expect("the root order is built in");
    list.sort_by(|a, b| order.compare(&key(a), &key(b)));
}

/// None when it is not known: deployed before this was recorded, or never.
pub async fn redeploy_needed(app: &App, s: &Service) -> sqlx::Result<Option<bool>> {
    let Some(id) = &s.current_deployment_id else { return Ok(None) };
    let hash: Option<Option<String>> = sqlx::query_scalar("select config_hash from deployment where id = $1").bind(id).fetch_optional(&app.db).await?;
    match hash.flatten().filter(|h| !h.is_empty()) {
        Some(hash) => Ok(Some(hash != of(app, s, None).await?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_text() {
        assert_eq!(stable(&json!({ "b": [1, null, { "z": "é", "a": true }], "a": 0.5 })), r#"{"a":0.5,"b":[1,null,{"a":true,"z":"é"}]}"#);
    }
}
