//! The organization: its members, invitations, roles, API tokens and activity.

use std::collections::HashMap;

use anyhow::bail;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{Output, Things, confirm_name, is_list_only, names_of, parts, pick, project_ids, when};
use crate::{
    api::{Json, p},
    app::{App, or},
    errors::{Result, usage},
    ui,
};

const MEMBERS: Things = Things { path: "/members", key: "members", what: "member", list: "serve members ls" };
const INVITATIONS: Things = Things { path: "/invitations", key: "invitations", what: "invitation", list: "serve invitations ls" };
const ROLES: Things = Things { path: "/roles", key: "roles", what: "role", list: "serve roles ls" };
const TOKENS: Things = Things { path: "/tokens", key: "tokens", what: "token", list: "serve tokens ls" };

/* The organization */

/// Show the organization, or rename it
///
/// Show the organization this login works in: its name, slug and id.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve org\n  serve org rename \"Acme Inc\"")]
pub struct Org {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<OrgCommand>,
}

#[derive(Subcommand)]
enum OrgCommand {
    /// Rename the organization
    ///
    /// Rename the organization. Its logo and slug stay. Needs the members.manage permission.
    #[command(after_help = "Examples:\n  serve org rename \"Acme Inc\"")]
    Rename { name: String },
}

impl Org {
    pub fn run(self, app: &App) -> Result {
        let api = app.api()?;
        let Some(OrgCommand::Rename { name }) = self.command else {
            let o = api.one("/organization", "organization")?;
            if self.out.json {
                return ui::json(&o);
            }
            let root = if o.yes("root") { "yes (it manages this Serve instance)" } else { "" };
            ui::pairs([
                ("Name", ui::out_bold(o.s("name"))),
                ("Slug", o.s("slug").into()),
                ("ID", o.s("id").into()),
                ("Root", root.into()),
                ("Logo", o.s("logo").into()),
                ("Created", ui::ago(o.s("createdAt"))),
            ]);
            return Ok(());
        };
        is_list_only(self.out.json)?;
        let name = name.trim();
        if !(2..=60).contains(&name.chars().count()) {
            return Err(usage("the name must be 2 to 60 characters long"));
        }
        let o = api.one("/organization", "organization")?;
        // The API takes a logo that is left out for none.
        api.patch("/organization", &json!({ "name": name, "logo": o["logo"] }))?;
        ui::success(&format!("Renamed {} to {}.", o.s("name"), ui::bold(name)));
        Ok(())
    }
}

/* Members */

/// List members, change their role or projects, remove them
///
/// List the organization's members, their role and the projects they reach. Invite someone with `serve invite`.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve members\n  serve members set ada@example.com --role developer --projects shop,blog\n  serve members rm ada@example.com")]
pub struct Members {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<MembersCommand>,
}

#[derive(Subcommand)]
enum MembersCommand {
    /// List the organization's members
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Change a member's role or the projects they reach
    ///
    /// Change a member's role, the projects they reach, or both. The member is their email, name or id; the role is a name or id from serve
    /// roles; projects are names or ids. --all-projects gives back every project.
    #[command(
        group(clap::ArgGroup::new("what").required(true).multiple(true).args(["role", "projects", "all_projects"])),
        after_help = "Examples:\n  serve members set ada@example.com --role admin\n  serve members set ada@example.com --projects shop,blog\n  serve members set ada@example.com --all-projects"
    )]
    Set {
        member: String,
        /// The new role (name or id)
        #[arg(long, value_name = "NAME")]
        role: Option<String>,
        /// Only these projects (comma-separated names or ids)
        #[arg(long, value_name = "NAMES")]
        projects: Option<String>,
        /// Every project
        #[arg(long, conflicts_with = "projects")]
        all_projects: bool,
    },
    /// Remove a member from the organization
    ///
    /// Remove a member (email, name or id) from the organization. Asks for their email unless you pass --yes. Their account stays; only the
    /// membership goes.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve members rm ada@example.com\n  serve members rm ada@example.com --yes")]
    Rm {
        member: String,
        /// Do not ask for the email
        #[arg(long, short)]
        yes: bool,
    },
}

/// By the id of the membership, or the email, name or id of the person.
fn find_member(app: &App, name: &str) -> Result<Value> {
    let mut all = MEMBERS.all(app)?;
    for m in &mut all {
        for (to, from) in [("_email", "email"), ("_name", "name"), ("_user", "id")] {
            m[to] = m["user"][from].clone();
        }
    }
    pick(&all, name, MEMBERS.what, MEMBERS.list, &["_email", "_name", "_user"]).cloned()
}

/// The ids of "shop,blog".
fn some_projects(app: &App, typed: &str) -> Result<Value> {
    let ids = project_ids(app, &parts(typed))?;
    if ids.is_empty() { Err(usage("--projects needs at least one project")) } else { Ok(ids.into()) }
}

impl Members {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list_members(app, self.out.json),
            Some(MembersCommand::Ls(out)) => return list_members(app, out.json || self.out.json),
            Some(c) => c,
        };
        is_list_only(self.out.json)?;
        match command {
            MembersCommand::Ls(_) => {}
            MembersCommand::Set { member, role, projects, all_projects } => {
                let m = find_member(app, &member)?;
                let (mut body, mut done) = (json!({}), Vec::new());
                if let Some(name) = role {
                    let r = ROLES.find(app, &name)?;
                    body["roleId"] = r["id"].clone();
                    done.push(format!("role {}", r.s("name")));
                }
                if all_projects {
                    body["projectIds"] = Value::Null;
                    done.push("every project".into());
                } else if let Some(names) = projects {
                    body["projectIds"] = some_projects(app, &names)?;
                    done.push(format!("projects {}", parts(&names).join(", ")));
                }
                app.api()?.patch(&MEMBERS.at(&m), &body)?;
                ui::success(&format!("{} now has {}.", ui::bold(m["user"].s("email")), done.join(" and ")));
            }
            MembersCommand::Rm { member, yes } => {
                let (m, api) = (find_member(app, &member)?, app.api()?);
                let email = m["user"].s("email");
                if api.me().is_ok_and(|me| me["user"]["id"] == m["user"]["id"]) {
                    ui::warn("This is you: you leave the organization and this login stops working in it.");
                }
                confirm_name("a member", email, yes)?;
                api.delete(&MEMBERS.at(&m))?;
                ui::success(&format!("Removed {} from the organization.", ui::bold(email)));
            }
        }
        Ok(())
    }
}

fn list_members(app: &App, json: bool) -> Result {
    let all = MEMBERS.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    let projects = names_of(app, "/projects", "projects");
    let rows = all.iter().map(|m| {
        let reach = match &m["projectIds"] {
            Value::Array(_) => m.texts("projectIds").iter().map(|id| projects.get(id).unwrap_or(id).clone()).collect::<Vec<_>>().join(", "),
            _ => ui::out_dim("all"),
        };
        vec![m["user"].s("name").into(), m["user"].s("email").into(), m.s("role").into(), reach, ui::ago(m.s("joinedAt")), m.s("id").into()]
    });
    ui::table(&["NAME", "EMAIL", "ROLE", "PROJECTS", "JOINED", "ID"], rows.collect());
    Ok(())
}

/* Invitations */

/// Invite someone to the organization
///
/// Invite someone to the organization with a role (developer unless --role). When email is set up on the instance, the invitation is sent by
/// email; the invitation link is printed either way, so you can send it yourself. The invitation lasts 7 days. Root admins add someone who
/// already has an account at once.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve invite ada@example.com\n  serve invite ada@example.com --role admin")]
pub struct Invite {
    email: String,
    /// Their role (name or id; developer by default)
    #[arg(long, value_name = "NAME")]
    role: Option<String>,
    #[command(flatten)]
    out: Output,
}

impl Invite {
    pub fn run(self, app: &App) -> Result {
        let email = self.email.trim().to_lowercase();
        if !email.contains('@') {
            return Err(usage(format!("\"{}\" is not an email address", self.email)));
        }
        let (mut body, mut role) = (json!({ "email": email }), "developer".to_owned());
        if let Some(name) = self.role.filter(|r| !r.is_empty()) {
            let r = ROLES.find(app, &name)?;
            body["roleId"] = r["id"].clone();
            role = r.s("name").to_lowercase();
        }
        let api = app.api()?;
        let mut r = api.post(INVITATIONS.path, &body)?;
        let link = r.text("id").map(|id| format!("{}/invite/{}", api.base, p(id))).unwrap_or_default();
        if self.out.json {
            r["link"] = link.into();
            return ui::json(&r);
        }
        let who = ui::bold(&email);
        if r.yes("added") {
            ui::success(&format!("Added {who} as {role}: they already had an account."));
            return Ok(());
        }
        if r.yes("emailed") {
            ui::success(&format!("Invited {who} as {role}. The invitation was sent by email."));
        } else {
            ui::success(&format!("Invited {who} as {role}."));
            match r.text("emailError") {
                Some(e) => ui::warn(&format!("The email could not be sent: {e}")),
                None => ui::info("Email is not set up on this instance: send them the link."),
            }
        }
        if !link.is_empty() {
            ui::out(&link);
        }
        Ok(())
    }
}

/// List and revoke open invitations
///
/// List the invitations that are still open. Needs the members.manage permission.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve invitations\n  serve invitations rm ada@example.com")]
pub struct Invitations {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<InvitationsCommand>,
}

#[derive(Subcommand)]
enum InvitationsCommand {
    /// List open invitations
    #[command(visible_alias = "list")]
    Ls(Output),
    /// Revoke an invitation
    ///
    /// Revoke an open invitation (its email or id): its link stops working. Asks for the email unless you pass --yes.
    #[command(visible_aliases = ["delete", "remove", "revoke"], after_help = "Examples:\n  serve invitations rm ada@example.com --yes")]
    Rm {
        invitation: String,
        /// Do not ask for the email
        #[arg(long, short)]
        yes: bool,
    },
}

impl Invitations {
    pub fn run(self, app: &App) -> Result {
        let json = match self.command {
            Some(InvitationsCommand::Rm { invitation, yes }) => {
                is_list_only(self.out.json)?;
                let all = INVITATIONS.all(app)?;
                let i = pick(&all, &invitation, INVITATIONS.what, INVITATIONS.list, &["email"])?;
                confirm_name("an invitation", i.s("email"), yes)?;
                app.api()?.delete(&INVITATIONS.at(i))?;
                ui::success(&format!("Revoked the invitation of {}.", ui::bold(i.s("email"))));
                return Ok(());
            }
            Some(InvitationsCommand::Ls(out)) => out.json || self.out.json,
            None => self.out.json,
        };
        let all = INVITATIONS.all(app)?;
        if json {
            return ui::json(&all.into());
        }
        if all.is_empty() {
            ui::info("No open invitations. Invite someone with `serve invite <email>`.");
            return Ok(());
        }
        let rows = all.iter().map(|i| vec![i.s("email").into(), i.s("roleId").into(), when(i.s("expiresAt")), i.s("id").into()]);
        ui::table(&["EMAIL", "ROLE", "EXPIRES", "ID"], rows.collect());
        Ok(())
    }
}

/* Roles */

/// List, create, change and delete roles
///
/// List the built-in roles and the organization's custom roles, with their permissions. Owner and Admin may do everything. Developer and
/// Viewer can be adjusted (serve roles set); custom roles can be created, changed and deleted. serve roles permissions lists the permissions.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve roles\n  serve roles create deployer --permissions projects.view,services.deploy,logs.view\n  serve roles set viewer --add logs.view")]
pub struct Roles {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<RolesCommand>,
}

#[derive(Subcommand)]
enum RolesCommand {
    /// List the roles and what they may do
    #[command(visible_alias = "list")]
    Ls(Output),
    /// List every permission a role can have
    Permissions(Output),
    /// Create a custom role
    ///
    /// Create a custom role with the permissions listed by serve roles permissions. Needs an admin login.
    #[command(
        visible_alias = "add",
        after_help = "Examples:\n  serve roles create deployer --permissions projects.view,services.deploy,logs.view --description \"Deploys, nothing else\""
    )]
    Create {
        name: String,
        /// Comma-separated permissions (see serve roles permissions)
        #[arg(long)]
        permissions: String,
        /// What the role is for
        #[arg(long)]
        description: Option<String>,
    },
    /// Change a role's permissions, name or description
    ///
    /// Change a role. --permissions replaces the list; --add and --remove change it. Custom roles also take --name and --description. The
    /// built-in Developer and Viewer roles only take permissions; Owner and Admin cannot be changed.
    #[command(
        group(clap::ArgGroup::new("what").required(true).multiple(true).args(["permissions", "add", "remove", "name", "description"])),
        after_help = "Examples:\n  serve roles set viewer --add logs.view\n  serve roles set deployer --permissions projects.view,services.deploy --name releaser"
    )]
    Set {
        role: String,
        /// The full comma-separated list of permissions
        #[arg(long, conflicts_with_all = ["add", "remove"])]
        permissions: Option<String>,
        /// Permissions to add (comma-separated)
        #[arg(long, value_name = "PERMISSIONS")]
        add: Option<String>,
        /// Permissions to remove (comma-separated)
        #[arg(long, value_name = "PERMISSIONS")]
        remove: Option<String>,
        /// A new name (custom roles)
        #[arg(long)]
        name: Option<String>,
        /// A new description (custom roles)
        #[arg(long)]
        description: Option<String>,
    },
    /// Delete a custom role
    ///
    /// Delete a custom role. Asks for its name unless you pass --yes. Built-in roles cannot be deleted.
    #[command(visible_aliases = ["delete", "remove"], after_help = "Examples:\n  serve roles rm deployer --yes")]
    Rm {
        role: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
}

fn permissions(app: &App) -> Result<Vec<Value>> {
    app.api()?.list("/permissions", "permissions")
}

/// The server drops a permission that it does not know without a word, so it is refused here.
fn check_permissions(app: &App, list: Vec<String>) -> Result<Vec<String>> {
    let known: Vec<String> = permissions(app)?.iter().map(|p| p.s("id").to_owned()).filter(|p| p != "admin").collect();
    let mut out: Vec<String> = Vec::new();
    for p in list {
        if !known.contains(&p) {
            return Err(usage(format!("\"{p}\" is not a permission. Known: {}", known.join(", "))));
        }
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(out)
}

impl Roles {
    pub fn run(self, app: &App) -> Result {
        let command = match self.command {
            None => return list_roles(app, self.out.json),
            Some(RolesCommand::Ls(out)) => return list_roles(app, out.json || self.out.json),
            Some(RolesCommand::Permissions(out)) => {
                let all = permissions(app)?;
                if out.json || self.out.json {
                    return ui::json(&all.into());
                }
                let rows = all.iter().filter(|p| p.s("id") != "admin").map(|p| vec![p.s("id").into(), p.s("description").into()]);
                ui::table(&["PERMISSION", "WHAT IT ALLOWS"], rows.collect());
                return Ok(());
            }
            Some(c) => c,
        };
        is_list_only(self.out.json)?;
        match command {
            RolesCommand::Ls(_) | RolesCommand::Permissions(_) => {}
            RolesCommand::Create { name, permissions, description } => {
                let mut body = json!({ "name": name, "permissions": check_permissions(app, parts(&permissions))? });
                if let Some(d) = description.filter(|d| !d.is_empty()) {
                    body["description"] = d.into();
                }
                app.api()?.post(ROLES.path, &body)?;
                ui::success(&format!("Created the role {}.", ui::bold(&name)));
            }
            RolesCommand::Set { role, permissions, add, remove, name, description } => {
                let r = ROLES.find(app, &role)?;
                let builtin = r.text("builtin");
                if matches!(builtin, Some("owner" | "admin")) {
                    bail!("the {} role may do everything and cannot be changed", r.s("name"));
                }
                if builtin.is_some() && (name.is_some() || description.is_some()) {
                    return Err(usage(format!("the built-in {} role only takes permissions", r.s("name"))));
                }
                let mut next = permissions.map_or_else(|| r.texts("permissions"), |p| parts(&p));
                next.extend(parts(&add.unwrap_or_default()));
                let gone = parts(&remove.unwrap_or_default());
                next.retain(|p| !gone.contains(p));
                let next = check_permissions(app, next)?;
                let mut body = json!({ "permissions": next });
                if builtin.is_none() {
                    body["name"] = name.as_deref().unwrap_or(r.s("name")).into();
                    body["description"] = description.as_deref().unwrap_or(r.s("description")).into();
                }
                app.api()?.put(&ROLES.at(&r), &body)?;
                ui::success(&format!("Saved the role {} ({} permission(s)).", ui::bold(or(body.s("name"), r.s("name"))), next.len()));
            }
            RolesCommand::Rm { role, yes } => {
                let r = ROLES.find(app, &role)?;
                let name = r.s("name");
                if r.text("builtin").is_some() {
                    bail!("{name} is a built-in role and cannot be deleted");
                }
                confirm_name("a role", name, yes)?;
                app.api()?.delete(&ROLES.at(&r))?;
                ui::success(&format!("Deleted the role {}.", ui::bold(name)));
            }
        }
        Ok(())
    }
}

fn list_roles(app: &App, json: bool) -> Result {
    let all = ROLES.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    let rows = all.iter().map(|r| {
        let builtin = r.text("builtin");
        let may = if matches!(builtin, Some("owner" | "admin")) { "everything".into() } else { r.texts("permissions").join(", ") };
        vec![r.s("name").into(), r.s("id").into(), if builtin.is_some() { "built-in".into() } else { "custom".into() }, may]
    });
    ui::table(&["NAME", "ID", "TYPE", "PERMISSIONS"], rows.collect());
    Ok(())
}

/* Tokens */

/// List, create and revoke API tokens
///
/// List API tokens: your own, or every token of the organization with the members.manage permission. serve tokens create makes one (for CI,
/// say); serve login makes one for the CLI.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve tokens\n  serve tokens create CI --access services.deploy,projects.view --expires 90\n  serve tokens rm \"Old CI\"")]
pub struct Tokens {
    #[command(flatten)]
    out: Output,
    #[command(subcommand)]
    command: Option<TokensCommand>,
}

#[derive(Subcommand)]
enum TokensCommand {
    /// List API tokens
    #[command(visible_alias = "list")]
    Ls(Output),
    Create(CreateToken),
    /// Revoke an API token
    ///
    /// Revoke an API token (its name, id or prefix): whatever uses it stops working at once. Asks for its name unless you pass --yes. A token
    /// can always revoke itself; other tokens need the members.manage permission.
    #[command(visible_aliases = ["delete", "remove", "revoke"], after_help = "Examples:\n  serve tokens rm \"Old CI\"\n  serve tokens rm srv_Yv6E09 --yes")]
    Rm {
        token: String,
        /// Do not ask for the name
        #[arg(long, short)]
        yes: bool,
    },
}

/// Make an API token and print it once
///
/// Make an API token for yourself. --access is what it may do: permissions from serve roles permissions (comma-separated), or admin; never
/// more than this login may do. --projects limits it to these projects (names or ids). --expires is the number of days it lasts (1 to 3650);
/// --no-expiry makes one that does not expire. Left out, it does not expire, unless this login expires itself: then the new one expires with
/// it.
///
/// The token is printed once, on standard output: it cannot be shown again. Keep it somewhere safe, like your CI's secrets, and use it as
/// SERVE_TOKEN with SERVE_URL.
#[derive(Args)]
#[command(
    after_help = "Examples:\n  serve tokens create CI --access services.deploy,projects.view --expires 90\n  serve tokens create backup-bot --access databases.backups --projects shop\n  serve tokens create admin-script --access admin --json"
)]
struct CreateToken {
    name: String,
    /// Permissions, comma-separated (or admin)
    #[arg(long, value_name = "PERMISSIONS")]
    access: String,
    /// Only these projects (comma-separated names or ids)
    #[arg(long, value_name = "NAMES")]
    projects: Option<String>,
    /// Days until it expires (1 to 3650)
    #[arg(long, value_name = "DAYS", value_parser = clap::value_parser!(u32).range(1..=3650))]
    expires: Option<u32>,
    /// Make a token that does not expire
    #[arg(long, conflicts_with = "expires")]
    no_expiry: bool,
    #[command(flatten)]
    out: Output,
}

impl CreateToken {
    fn run(self, app: &App, json: bool) -> Result {
        let (name, mut scopes) = (self.name.trim(), parts(&self.access));
        if name.is_empty() {
            return Err(usage("give the token a name"));
        }
        if scopes.is_empty() {
            return Err(usage("say what the token may do with --access (see `serve roles permissions`), or --access admin"));
        }
        if !scopes.iter().any(|s| s == "admin") {
            scopes = check_permissions(app, scopes)?;
        } else if scopes.len() > 1 {
            return Err(usage("admin may do everything: pass --access admin alone"));
        }
        let mut body = json!({ "name": name, "scopes": scopes });
        if let Some(names) = self.projects.filter(|p| !p.is_empty()) {
            body["projectIds"] = some_projects(app, &names)?;
        }
        // When neither is said, it is the server that decides.
        if self.expires.is_some() || self.no_expiry {
            body["expiresInDays"] = self.expires.into();
        }
        let r = app.api()?.post(TOKENS.path, &body)?;
        let Some(token) = r.text("token") else {
            bail!("the token was made, but the server's answer did not hold it. Revoke it with `serve tokens rm` and make another");
        };
        if self.out.json || json {
            return ui::json(&r);
        }
        let expiry = r.text("expiresAt").map_or_else(|| "does not expire".into(), |t| format!("expires {}", when(t)));
        ui::success(&format!("Made the token {} ({}; {expiry}).", ui::bold(or(r.s("name"), name)), scopes.join(", ")));
        ui::warn("It is shown only this once. Copy it now.");
        ui::out(token);
        Ok(())
    }
}

impl Tokens {
    pub fn run(self, app: &App) -> Result {
        match self.command {
            None => list_tokens(app, self.out.json),
            Some(TokensCommand::Ls(out)) => list_tokens(app, out.json || self.out.json),
            Some(TokensCommand::Create(c)) => c.run(app, self.out.json),
            Some(TokensCommand::Rm { token, yes }) => {
                is_list_only(self.out.json)?;
                let all = TOKENS.all(app)?;
                let t = pick(&all, token.trim_end_matches('…'), TOKENS.what, TOKENS.list, &["name", "prefix"])?;
                let is_own = app.api()?.me().is_ok_and(|me| me["token"]["id"] == t["id"]);
                if is_own {
                    ui::warn("This is the token this login uses: the CLI is logged out once it is revoked.");
                }
                confirm_name("a token", t.s("name"), yes)?;
                app.api()?.delete(&TOKENS.at(t))?;
                ui::success(&format!("Revoked the token {}.", ui::bold(t.s("name"))));
                if is_own {
                    ui::info("Run `serve login` to log in again.");
                }
                Ok(())
            }
        }
    }
}

fn list_tokens(app: &App, json: bool) -> Result {
    let all = TOKENS.all(app)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No API tokens. Make one with `serve tokens create <name> --access <permissions>`.");
        return Ok(());
    }
    let me = app.api()?.me().unwrap_or_default();
    let owners: HashMap<String, String> =
        MEMBERS.all(app).unwrap_or_default().iter().map(|m| (m["user"].s("id").to_owned(), or(m["user"].s("email"), m["user"].s("name")).to_owned())).collect();
    let rows = all.iter().map(|t| {
        let own = if t["id"] == me["token"]["id"] { ui::out_dim(" (this login)") } else { String::new() };
        let owner = owners.get(t.s("userId")).map_or(t.s("userId"), String::as_str);
        let never = || ui::out_dim("never");
        vec![
            format!("{}{own}", t.s("name")),
            format!("{}…", t.s("prefix")),
            owner.into(),
            t.texts("granted").join(", "),
            t.text("lastUsedAt").map_or_else(never, ui::ago),
            t.text("expiresAt").map_or_else(never, when),
            t.s("id").into(),
        ]
    });
    ui::table(&["NAME", "PREFIX", "OWNER", "ACCESS", "LAST USED", "EXPIRES", "ID"], rows.collect());
    Ok(())
}

/* Activity */

/// The API gives no more than this at once.
const PAGE: usize = 200;

/// Show the organization's activity log
///
/// Show what happened in the organization, newest first: deploys, changes, members, integrations. --project shows one project's activity only.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve activity\n  serve activity --limit 200 --project shop\n  serve activity --json")]
pub struct Activity {
    /// How many entries to show
    #[arg(long, short = 'n', default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..))]
    limit: u32,
    /// Only this project (name or id)
    #[arg(long, short, value_name = "NAME")]
    project: Option<String>,
    #[command(flatten)]
    out: Output,
}

impl Activity {
    pub fn run(self, app: &App) -> Result {
        let (api, most) = (app.api()?, self.limit as usize);
        let project = self.project.filter(|p| !p.is_empty()).map(|p| app.find_project(&p)).transpose()?;
        let mut all: Vec<Value> = Vec::new();
        while all.len() < most {
            let count = (most - all.len()).min(PAGE);
            let mut query = vec![("limit", count.to_string()), ("offset", all.len().to_string())];
            query.extend(project.as_ref().map(|p| ("projectId", p.s("id").to_owned())));
            let page = crate::api::take(api.get_with("/activity", &query)?, "activity")?;
            let is_last = page.len() < count;
            all.extend(page);
            if is_last {
                break;
            }
        }
        if self.out.json {
            return ui::json(&all.into());
        }
        if all.is_empty() {
            ui::info("Nothing happened yet.");
            return Ok(());
        }
        let who = |e: &Value| e["user"].text("name").map_or_else(|| ui::out_dim("Serve"), str::to_owned);
        ui::table(&["WHEN", "WHO", "WHAT"], all.iter().map(|e| vec![ui::ago(e.s("createdAt")), who(e), e.s("message").into()]).collect());
        Ok(())
    }
}
