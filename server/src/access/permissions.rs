//! Roles, permissions and token scopes.

use std::collections::BTreeSet;

use serde::{Serialize, Serializer};
use strum::{EnumIter, EnumString, IntoEnumIterator, IntoStaticStr};

/// In the order the API lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, EnumIter, EnumString, IntoStaticStr)]
pub enum Permission {
    #[strum(serialize = "projects.view")]
    ProjectsView,
    #[strum(serialize = "projects.manage")]
    ProjectsManage,
    #[strum(serialize = "services.deploy")]
    ServicesDeploy,
    #[strum(serialize = "deploys.approve")]
    DeploysApprove,
    #[strum(serialize = "services.manage")]
    ServicesManage,
    #[strum(serialize = "domains.manage")]
    DomainsManage,
    #[strum(serialize = "variables.edit")]
    VariablesEdit,
    #[strum(serialize = "variables.view-secrets")]
    VariablesViewSecrets,
    #[strum(serialize = "databases.backups")]
    DatabasesBackups,
    #[strum(serialize = "console.access")]
    ConsoleAccess,
    #[strum(serialize = "logs.view")]
    LogsView,
    #[strum(serialize = "status-pages.manage")]
    StatusPagesManage,
    #[strum(serialize = "members.manage")]
    MembersManage,
    #[strum(serialize = "integrations.manage")]
    IntegrationsManage,
    #[strum(serialize = "agent.use")]
    AgentUse,
}

pub type Permissions = BTreeSet<Permission>;

impl Serialize for Permission {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

impl Permission {
    pub fn read(id: &str) -> Option<Self> {
        id.parse().ok()
    }

    pub fn id(self) -> &'static str {
        self.into()
    }

    /// Label, description and verb.
    pub fn info(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::ProjectsView => ("View projects", "See projects, services, deployments and their status.", "view projects"),
            Self::ProjectsManage => ("Manage projects", "Create, rename and delete projects and environments.", "manage projects"),
            Self::ServicesDeploy => ("Deploy", "Deploy, redeploy, roll back, start, stop and restart services.", "deploy services"),
            Self::DeploysApprove => ("Approve deploys", "Approve or reject deploys that wait for approval. Their own deploys start right away.", "approve deploys"),
            Self::ServicesManage => ("Manage services", "Create and delete services and change their settings.", "change services"),
            Self::DomainsManage => ("Manage domains", "Add, edit and remove domains, ports and proxy options.", "manage domains"),
            Self::VariablesEdit => ("Edit variables", "Add, change and delete environment and shared variables.", "edit variables"),
            Self::VariablesViewSecrets => ("See secret values", "Reveal and copy secret variables, database passwords and connection URLs.", "see secret values"),
            Self::DatabasesBackups => ("Database backups", "Run, download, restore and import database backups.", "manage backups"),
            Self::ConsoleAccess => ("Console", "Open a shell inside containers and servers.", "open the console"),
            Self::LogsView => ("View logs", "Read build, runtime and request logs.", "view logs"),
            Self::StatusPagesManage => ("Status pages", "Create and change public status pages, and post incidents and maintenance on them.", "manage status pages"),
            Self::MembersManage => ("Manage members", "Invite and remove members, change roles and project access.", "manage members"),
            Self::IntegrationsManage => {
                ("Manage integrations", "Git providers, Cloudflare, backup storage, registries, notifications, templates and certificates.", "manage integrations")
            }
            Self::AgentUse => (
                "Use the AI agent",
                "Chat with the AI agent. It never does more than this role allows, and asks before each change. Costs money at the AI company.",
                "use the AI agent",
            ),
        }
    }
}

pub struct BuiltinRole {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// An organization may change its permissions.
    pub editable: bool,
}

pub const BUILTIN_ROLES: [BuiltinRole; 4] = [
    BuiltinRole { id: "owner", name: "Owner", description: "Everything, including deleting the organization and managing owners.", editable: false },
    BuiltinRole { id: "admin", name: "Admin", description: "Everything except managing owners and deleting the organization.", editable: false },
    BuiltinRole { id: "developer", name: "Developer", description: "Deploys and changes services. Cannot see secret values unless you allow it.", editable: true },
    BuiltinRole { id: "viewer", name: "Viewer", description: "Read-only by default: projects, services, deployments and logs.", editable: true },
];

/// Default permissions of a built-in role, in the order the API lists them; any other id gets the Viewer's.
pub fn default_permissions(role_id: &str) -> Vec<Permission> {
    use Permission::*;
    match role_id {
        "owner" | "admin" => Permission::iter().collect(),
        "developer" => [ProjectsView, ServicesDeploy, ServicesManage, DomainsManage, VariablesEdit, DatabasesBackups, LogsView, ConsoleAccess, StatusPagesManage, AgentUse].into(),
        _ => vec![ProjectsView, LogsView],
    }
}

/// Stored permissions: unknown ones are dropped, "view projects" is always included.
pub fn normalize(stored: &[String]) -> Permissions {
    stored.iter().filter_map(|p| p.parse().ok()).chain([Permission::ProjectsView]).collect()
}

/// A member's role id: the stored one, else derived from the better-auth role.
pub fn effective_role_id<'a>(member_role: &'a str, role_id: Option<&'a str>) -> &'a str {
    match (member_role, role_id) {
        ("owner" | "admin", _) => member_role,
        (_, Some(id)) if !matches!(id, "" | "owner" | "admin") => id,
        _ => "developer",
    }
}

/// Permissions and the admin flag a token's stored scopes give, before its owner's role limits them.
pub fn token_grants(scopes: &[String]) -> (Permissions, bool) {
    use Permission::*;
    let mut admin = false;
    let mut out = Permissions::new();
    for scope in scopes {
        match scope.as_str() {
            "admin" => admin = true,
            // Scopes from before fine-grained permissions.
            "read" => out.extend([ProjectsView, LogsView]),
            "read:sensitive" => out.extend([ProjectsView, LogsView, VariablesViewSecrets]),
            "deploy" => out.extend([ProjectsView, LogsView, ServicesDeploy]),
            "write" => out.extend([ProjectsView, LogsView, ServicesDeploy, ServicesManage, VariablesEdit, DomainsManage]),
            other => out.extend(other.parse::<Permission>()),
        }
    }
    if admin {
        out = Permission::iter().collect();
    }
    // The AI agent is for people in the dashboard.
    out.remove(&AgentUse);
    (out, admin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn grants_of_old_and_new_scopes() {
        let (p, admin) = token_grants(&scopes(&["read", "services.manage", "agent.use", "nonsense"]));
        assert_eq!(p, [Permission::ProjectsView, Permission::LogsView, Permission::ServicesManage].into());
        assert!(!admin);
        let (p, admin) = token_grants(&scopes(&["admin"]));
        assert!(admin && !p.contains(&Permission::AgentUse) && p.len() == Permission::iter().count() - 1);
    }

    #[test]
    fn roles_never_rise_through_the_stored_id() {
        assert_eq!(effective_role_id("member", Some("owner")), "developer");
        assert_eq!(effective_role_id("member", Some("viewer")), "viewer");
        assert_eq!(effective_role_id("member", None), "developer");
        assert_eq!(effective_role_id("admin", Some("viewer")), "admin");
        assert_eq!(default_permissions("a deleted custom role"), default_permissions("viewer"));
    }
}
