//! Where the organization sends its services' logs.

use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

use crate::{
    api::org::by_name,
    common::{crypto::Cipher, error::Result},
};

/// The drains as pages show them (names of secrets only), with the projects and services they can pick.
/// Without `can_manage` (a service's settings, for members who do not manage integrations): names and
/// switches only. An address can hold an API key, and the picker lists every project.
pub async fn view(db: &PgPool, cipher: &Cipher, organization_id: &str, can_manage: bool) -> Result<Value> {
    #[derive(FromRow)]
    struct Drain {
        id: String,
        name: String,
        kind: String,
        url: String,
        enabled: bool,
        secrets: Option<String>,
        project_ids: Option<Vec<String>>,
        service_ids: Option<Vec<String>>,
        options: Option<Value>,
    }
    let (drains, projects, mut services) = tokio::try_join!(
        sqlx::query_as::<_, Drain>("select id, name, kind, url, enabled, secrets, project_ids, service_ids, options from log_drain where organization_id = $1 order by created_at desc")
            .bind(organization_id)
            .fetch_all(db),
        sqlx::query_as::<_, (String, String)>("select id, name from project where organization_id = $1 order by name").bind(organization_id).fetch_all(db),
        // Previews come and go with their pull requests: they follow their project, not a pick. The
        // environment is named where a project has services in more than one.
        sqlx::query_as::<_, (String, String, String)>(
            "select id, name, project_id from (
               select s.id, s.project_id, s.parent_service_id, s.name || case when min(s.environment_id) over w <> max(s.environment_id) over w then ' (' || e.name || ')' else '' end as name
               from service s join project p on p.id = s.project_id join environment e on e.id = s.environment_id where p.organization_id = $1 window w as (partition by s.project_id)
             ) x where parent_service_id is null",
        )
        .bind(organization_id)
        .fetch_all(db),
    )?;
    services.sort_by(|a, b| by_name(&a.1, &b.1));
    let some = |list: Option<Vec<String>>| list.filter(|l| !l.is_empty());
    let drains: Vec<Value> = drains
        .into_iter()
        .map(|d| {
            let secrets: Value = d.secrets.and_then(|s| serde_json::from_str(&cipher.decrypt(&s)?).ok()).unwrap_or_default();
            let options = d.options.unwrap_or_default();
            let filled = |v: &Value| v.as_str().is_some_and(|v| !v.is_empty());
            let shown = |v: &Value| if can_manage { v.clone() } else { Value::Null };
            json!({
                "id": d.id,
                "name": d.name,
                "kind": d.kind,
                "url": if can_manage { d.url } else { String::new() },
                "enabled": d.enabled,
                "headerName": shown(&secrets["header"]["name"]),
                "username": shown(&secrets["username"]),
                "hasSecret": filled(&secrets["header"]["value"]) || filled(&secrets["password"]),
                "projectIds": some(d.project_ids),
                "serviceIds": some(d.service_ids),
                "index": options["index"],
                "sourcetype": options["sourcetype"],
                "insecure": options["insecure"] == true,
            })
        })
        .collect();
    let projects: Vec<Value> = projects
        .iter()
        .filter(|_| can_manage)
        .map(|(id, name)| {
            let services: Vec<Value> = services.iter().filter(|(.., project)| project == id).map(|(id, name, _)| json!({ "id": id, "name": name })).collect();
            json!({ "id": id, "name": name, "services": services })
        })
        .collect();
    Ok(json!({ "drains": drains, "projects": projects, "canManage": can_manage }))
}
