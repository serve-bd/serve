//! Which services a service names in its variables, also through shared ones.

use std::collections::HashMap;

use super::sync::Row;
use crate::{
    App,
    variables::refs::{referenced, services_in},
};

struct Var {
    service_id: String,
    key: String,
    value: String,
    literal: bool,
}

struct Shared {
    environment_id: Option<String>,
    project_id: Option<String>,
    organization_id: Option<String>,
    key: String,
    value: String,
}

/// The variables of some services and the shared ones, readable.
pub struct Written {
    vars: Vec<Var>,
    shared: Vec<Shared>,
    /// The organization of each project.
    organizations: HashMap<String, String>,
}

/// A variable that names another service.
pub struct Reference<'a> {
    pub variable: &'a str,
    /// What it takes of it.
    pub key: String,
    pub to: &'a Row,
}

impl Written {
    pub async fn load(app: &App, rows: &[Row]) -> sqlx::Result<Self> {
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let (vars, shared, projects) = tokio::try_join!(
            sqlx::query_as::<_, (String, String, String, bool)>("select service_id, key, value, literal from env_var where service_id = any($1)").bind(ids).fetch_all(&app.db),
            sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>, String, String)>("select environment_id, project_id, organization_id, key, value from shared_var")
                .fetch_all(&app.db),
            sqlx::query_as::<_, (String, String)>("select id, organization_id from project").fetch_all(&app.db),
        )?;
        let open = |v: &str| app.cipher.decrypt(v).unwrap_or_default();
        Ok(Self {
            vars: vars.into_iter().map(|(service_id, key, value, literal)| Var { service_id, key, value: open(&value), literal }).collect(),
            shared: shared
                .into_iter()
                .map(|(environment_id, project_id, organization_id, key, value)| Shared { environment_id, project_id, organization_id, key, value: open(&value) })
                .collect(),
            organizations: projects.into_iter().collect(),
        })
    }

    pub fn organization_of(&self, project_id: &str) -> Option<&str> {
        self.organizations.get(project_id).map(String::as_str)
    }

    pub fn values_of<'a>(&'a self, service_id: &'a str) -> impl Iterator<Item = &'a str> {
        self.vars.iter().filter(move |v| v.service_id == service_id).map(|v| v.value.as_str())
    }

    /// What `r` names of `list`, the services of its environment. A literal value names nothing: `${{…}}` is text there.
    pub fn references<'a>(&'a self, list: &'a [Row], r: &Row) -> Vec<Reference<'a>> {
        let owner = self.organization_of(&r.project_id);
        let of_scope = |scope: &str, key: &str| {
            let found = self.shared.iter().find(|v| {
                v.key == key
                    && match scope {
                        "environment" | "shared" => v.environment_id.as_ref() == Some(&r.environment_id),
                        "project" => v.environment_id.is_none() && v.project_id.as_ref() == Some(&r.project_id),
                        "org" | "team" => v.environment_id.is_none() && v.project_id.is_none() && v.organization_id.is_some() && v.organization_id.as_deref() == owner,
                        _ => false,
                    }
            });
            found.map(|v| v.value.as_str())
        };
        let own: Vec<&Var> = self.vars.iter().filter(|v| v.service_id == r.id && !v.literal).collect();
        let of_own = |key: &str| own.iter().find(|v| v.key == key).map(|v| v.value.as_str()).or_else(|| of_scope("environment", key));
        let mut out = Vec::new();
        for v in &own {
            for (name, key) in services_in(&v.value, &of_own, &of_scope) {
                if let Some(to) = referenced(list, &name).filter(|s| s.id != r.id) {
                    out.push(Reference { variable: &v.key, key, to });
                }
            }
        }
        out
    }
}
