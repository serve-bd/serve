//! `serve compose`: the services of a serve-compose.yml as one stack.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{Context, anyhow, bail};
use clap::{Args, Subcommand};
use regex::Regex;
use serde_json::{Value, json};

use super::{InProject, Output, PAUSE, confirm_yes, deploy, some_of};
use crate::{
    api::{Json, p},
    app::{App, Kind, kind_of},
    dotenv,
    errors::{DEPLOYED, ERROR, Exit, Result, usage},
    ui,
};

const FILE: &str = "serve-compose.yml";
/// For the stack's file, and for each file it names.
const MOST_BYTES: u64 = 1 << 20;

/// Run a serve-compose.yml (up, down, ps, config), or print a compose file as deployed
///
/// serve compose up deploys the services of serve-compose.yml in dependency order; down, ps and config manage the stack it made.
///
/// With a name instead (or alone in a compose stack's folder): print the compose file Serve last deployed for a Docker Compose
/// stack: your file with the labels, networks and ports Serve adds. Values of variables stay in its .env, not here. Works on the
/// linked stack, the one named, or --service.
#[derive(Args)]
#[command(after_help = "Examples:\n  serve compose up\n  serve compose down --volumes\n  serve compose plausible > deployed.yml")]
pub struct Compose {
    #[arg(value_name = "STACK")]
    name: Option<String>,
    #[command(flatten)]
    project: InProject,
    #[command(subcommand)]
    command: Option<ComposeCommand>,
}

#[derive(Args)]
struct File {
    /// The stack file (default serve-compose.yml)
    #[arg(long, short)]
    file: Option<PathBuf>,
}

#[derive(Subcommand)]
enum ComposeCommand {
    /// Create, update and deploy the services of serve-compose.yml
    ///
    /// Read serve-compose.yml (or -f) and make the environment match it: missing services are created, the stack's existing ones
    /// updated, and they deploy in waves, each after what it depends on (depends_on, and the services its ${{ }} links point at).
    ///
    /// ${VAR} values come from your shell, then from a .env next to the file. Only the names the file uses are sent. Files the stack
    /// names (env_file, compose) and folders it builds (build: ./web) must sit inside the stack's folder.
    ///
    /// Running up again changes only what changed. A value edited in the dashboard since the last up stays, unless --force. Services
    /// removed from the file stay, unless --remove-orphans.
    #[command(after_help = "Examples:\n  serve compose up\n  serve compose up -f deploy/serve-compose.yml --env staging\n  serve compose up --dry-run")]
    Up {
        #[command(flatten)]
        file: File,
        /// Show what would change, and change nothing
        #[arg(long)]
        dry_run: bool,
        /// The file's values win over changes made in the dashboard
        #[arg(long)]
        force: bool,
        /// Remove the stack's services that are no longer in the file (their volumes stay)
        #[arg(long)]
        remove_orphans: bool,
        /// Deploy services that did not change too
        #[arg(long)]
        redeploy: bool,
        /// Make the changes without deploying
        #[arg(long)]
        no_deploy: bool,
        /// Start the deploy and return without following it
        #[arg(long)]
        no_wait: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Remove the services of a stack
    ///
    /// Remove every service of a stack from the environment. Their volumes (database data included) stay unless --volumes. Without a
    /// name: the stack of serve-compose.yml here.
    #[command(after_help = "Examples:\n  serve compose down\n  serve compose down shop --volumes --yes")]
    Down {
        stack: Option<String>,
        #[command(flatten)]
        file: File,
        /// Remove their volumes too (database data included)
        #[arg(long, short)]
        volumes: bool,
        /// Do not ask
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Show the services of a stack and how its last deploy went
    ///
    /// Show the stack's services with their status and its last deploy. Without a name: the stack of serve-compose.yml here, or every
    /// stack of the environment when there is no file.
    #[command(after_help = "Examples:\n  serve compose ps\n  serve compose ps shop --json")]
    Ps {
        stack: Option<String>,
        #[command(flatten)]
        file: File,
        #[command(flatten)]
        out: Output,
    },
    /// Check serve-compose.yml and show what up would do
    ///
    /// Check the stack file against the environment and show each service's action, changes and deploy wave. Changes nothing. Exits
    /// with 1 when the file has problems.
    #[command(after_help = "Examples:\n  serve compose config\n  serve compose config -f stack.yml --json")]
    Config {
        #[command(flatten)]
        file: File,
        /// Show the plan as with up --force
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Write an environment's services as a serve-compose.yml
    ///
    /// Write the environment's services (or one stack's, or --services) as a serve-compose.yml with the files it names, ready for
    /// serve compose up in another project or another Serve. Links between services stay as ${{ }}. Variable values go to
    /// .env.<service> files only with --with-values; otherwise the files list the names to fill in. Database data is not part of it:
    /// restore a backup in the new place.
    #[command(after_help = "Examples:\n  serve compose export -o ./shop\n  serve compose export --stack shop --with-values -o ./copy")]
    Export {
        /// The folder to write to
        #[arg(long, short, default_value = ".", value_name = "FOLDER")]
        output: PathBuf,
        /// Only this stack's services
        #[arg(long)]
        stack: Option<String>,
        /// Only these services (names, comma separated)
        #[arg(long, value_name = "NAMES")]
        services: Option<String>,
        /// Write variable values into the .env files (needs the right to view secrets)
        #[arg(long)]
        with_values: bool,
        /// Write over files that exist
        #[arg(long)]
        force: bool,
    },
}

impl Compose {
    pub fn run(self, app: &App) -> Result {
        app.set_project(&self.project.project);
        match self.command {
            None => show(app, self.name),
            Some(ComposeCommand::Up { file, dry_run, force, remove_orphans, redeploy, no_deploy, no_wait, out }) => {
                up(app, &file, &Up { dry_run, force, remove_orphans, redeploy, no_deploy, no_wait, json: out.json })
            }
            Some(ComposeCommand::Config { file, force, out }) => up(app, &file, &Up { dry_run: true, force, json: out.json, ..Up::default() }),
            Some(ComposeCommand::Ps { stack, file, out }) => ps(app, stack, &file, out.json),
            Some(ComposeCommand::Down { stack, file, volumes, yes, out }) => down(app, stack, &file, volumes, yes, out.json),
            Some(ComposeCommand::Export { output, stack, services, with_values, force }) => export(app, &output, stack, services, with_values, force),
        }
    }
}

/// The file as Serve last deployed it.
fn show(app: &App, name: Option<String>) -> Result {
    app.set_service(name)?;
    let s = app.target(Kind::Any)?;
    if s.s("type") != "compose" {
        bail!("{} is not a compose stack (it is a {})", s.s("name"), kind_of(&s));
    }
    let c = app.api()?.one(&format!("/services/{}/compose", p(s.s("id"))), "compose")?;
    if c.is_null() {
        bail!("{} has not been deployed yet, so there is no deployed compose file", s.s("name"));
    }
    ui::line(&ui::dim(&format!("Deployed {}", ui::ago(c.s("writtenAt")))));
    ui::out(c.s("content").strip_suffix('\n').unwrap_or(c.s("content")));
    Ok(())
}

/* The file, and what it names. Only that is ever sent, whatever a server asks for */

struct Stack {
    /// As it is called in messages.
    name: String,
    dir: PathBuf,
    text: String,
}

/// What the file itself names.
#[derive(Default, Debug)]
struct Named {
    variables: HashSet<String>,
    files: HashSet<String>,
    folders: HashSet<String>,
}

fn read_capped(path: &Path) -> std::io::Result<String> {
    let mut text = Vec::new();
    fs::File::open(path)?.take(MOST_BYTES + 1).read_to_end(&mut text)?;
    if text.len() as u64 > MOST_BYTES {
        return Err(std::io::Error::other(format!("{} is larger than 1 MB", path.display())));
    }
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Fills in ${VAR}, ${VAR:-default} and ${VAR-default} as the server does.
fn fill(text: &str, values: &BTreeMap<String, String>) -> String {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\$|\$\{([A-Za-z_][A-Za-z0-9_]*)(?:(:?[-?])([^}]*))?\}").expect("the pattern is right"));
    let one = |m: &regex::Captures| {
        if &m[0] == "$$" {
            return "$".to_owned();
        }
        let (value, default) = (values.get(&m[1]), m.get(3).map_or("", |d| d.as_str()));
        match (m.get(2).map_or("", |k| k.as_str()), value) {
            (":-", None) | ("-", None) => default.to_owned(),
            (":-", Some(v)) if v.is_empty() => default.to_owned(),
            (_, v) => v.cloned().unwrap_or_default(),
        }
    };
    PATTERN.replace_all(text, one).into_owned()
}

/// "./a//b/" is a/b, as the server writes it.
fn tidy(path: &str) -> String {
    path.replace('\\', "/").split('/').filter(|p| !p.is_empty() && *p != ".").collect::<Vec<_>>().join("/")
}

impl Stack {
    fn read(file: &File) -> Result<Self> {
        let path = match &file.file {
            Some(f) => f.clone(),
            None if !Path::new(FILE).exists() && Path::new("serve-compose.yaml").exists() => "serve-compose.yaml".into(),
            None => FILE.into(),
        };
        let whole = std::path::absolute(&path)?;
        let text = match read_capped(&whole) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(usage(format!("there is no {} here. Pass -f with its path", path.display()))),
            other => other?,
        };
        let name = whole.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Ok(Self { name, dir: whole.parent().unwrap_or(Path::new("/")).to_owned(), text })
    }

    fn folder(&self) -> String {
        self.dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// A path that the stack names, inside its folder only, also by way of links: no file and no answer of a server can make this
    /// read or send anything else.
    fn local(&self, path: &str) -> Result<PathBuf> {
        let inside = Path::new(path);
        let mut depth = 0;
        for c in inside.components() {
            match c {
                Component::Normal(_) => depth += 1,
                Component::CurDir => {}
                Component::ParentDir if depth > 0 => depth -= 1,
                _ => bail!("{path} is outside the stack's folder"),
            }
        }
        let real = match self.dir.join(inside).canonicalize() {
            Err(e) if e.kind() == ErrorKind::NotFound => bail!("{path} does not exist (next to {})", self.name),
            other => other?,
        };
        if !real.starts_with(self.dir.canonicalize()?) {
            bail!("{path} leads outside the stack's folder");
        }
        Ok(real)
    }

    /// The paths may have variables, so they are filled in first.
    fn named(&self, values: &BTreeMap<String, String>) -> Result<Named> {
        static VARIABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)").expect("the pattern is right"));
        let mut doc: yaml_serde::Value = yaml_serde::from_str(&self.text).map_err(|e| anyhow!("{} is not valid YAML: {e}", self.name))?;
        doc.apply_merge().map_err(|e| anyhow!("{} is not valid YAML: {e}", self.name))?;
        let doc: Value = serde_json::to_value(doc).map_err(|e| anyhow!("{} cannot be read: {e}", self.name))?;
        fn texts<'a>(v: &'a Value, all: &mut Vec<&'a str>) {
            match v {
                Value::String(t) => all.push(t),
                Value::Array(l) => l.iter().for_each(|v| texts(v, all)),
                Value::Object(m) => m.values().for_each(|v| texts(v, all)),
                _ => {}
            }
        }
        let mut all = Vec::new();
        texts(&doc, &mut all);
        let mut named = Named { variables: all.iter().flat_map(|t| VARIABLE.captures_iter(t)).map(|m| m[1].to_owned()).collect(), ..Named::default() };
        let path = |v: &Value| v.as_str().map(|t| tidy(&fill(t, values)));
        for s in doc["services"].as_object().into_iter().flat_map(|m| m.values()) {
            named.files.extend(path(&s["env_file"]).into_iter().chain(s.list("env_file").iter().filter_map(path)).chain(path(&s["compose"])));
            named.folders.extend(path(&s["build"]).into_iter().chain(path(&s["build"]["context"])));
        }
        Ok(named)
    }

    /// The values of these variables: of the shell first, and then of a .env next to the file.
    fn values(&self, names: &[String]) -> Result<BTreeMap<String, String>> {
        let own = match read_capped(&self.dir.join(".env")) {
            Ok(text) => dotenv::parse(&text).map_err(|e| anyhow!(".env: {e}"))?.into_iter().collect(),
            Err(_) => HashMap::new(),
        };
        let used = self.named(&BTreeMap::new())?.variables;
        // A server that asks for more (SERVE_TOKEN, keys of a cloud) gets nothing.
        let value = |n: &&String| std::env::var(n).ok().or_else(|| own.get(*n).cloned());
        Ok(names.iter().filter(|n| used.contains(*n)).filter_map(|n| Some((n.clone(), value(&n)?))).collect())
    }

    /// The name in the file, or the one the server makes of its folder's. Empty: the file fills it in, so it is not known here.
    fn stack_name(&self) -> String {
        static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?m)^name:\s*["']?([A-Za-z0-9-]+)["']?\s*(#.*)?$"#).expect("the pattern is right"));
        if let Some(m) = LINE.captures(&self.text) {
            return m[1].to_owned();
        }
        if self.text.lines().any(|l| l.starts_with("name:")) {
            return String::new();
        }
        let kept: String = self.folder().trim().replace(' ', "-").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        kept.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
    }
}

/* Up */

#[derive(Default)]
struct Up {
    dry_run: bool,
    force: bool,
    remove_orphans: bool,
    redeploy: bool,
    no_deploy: bool,
    no_wait: bool,
    json: bool,
}

fn environment(app: &App) -> Result<(Value, Value)> {
    let (project, link) = app.scope()?;
    let env = app.default_environment(project.s("id"), link.as_ref())?;
    Ok((project, env))
}

/// Asks the server what `up` would do: first for the names that the file uses, then with their values and the files it names.
/// Gives the plan, what was asked with, and the values.
fn plan(app: &App, env: &str, stack: &Stack, with: &Up) -> Result<(Value, Value, BTreeMap<String, String>)> {
    let path = format!("/environments/{}/stacks/plan", p(env));
    let ask = |body: &Value| app.api()?.post(&path, body).map(|mut r| r["plan"].take());
    let mut body = json!({ "file": stack.text, "folder": stack.folder(), "client": "cli", "force": with.force, "removeOrphans": with.remove_orphans });
    let first = ask(&body)?;
    let values = stack.values(&first["needs"].texts("variables"))?;
    body["values"] = json!(values);
    let mut plan = ask(&body)?;
    let wanted = plan["needs"].texts("files");
    if !wanted.is_empty() {
        let (named, mut files) = (stack.named(&values)?, BTreeMap::new());
        for file in wanted {
            if !named.files.contains(&tidy(&file)) {
                bail!("the server asked for {file}, which {} does not name. Nothing was sent", stack.name);
            }
            let text = read_capped(&stack.local(&file)?).with_context(|| format!("cannot read {file}"))?;
            files.insert(file, text);
        }
        body["files"] = json!(files);
        plan = ask(&body)?;
    }
    Ok((plan, body, values))
}

fn print_plan(plan: &Value) {
    if let Some(name) = plan.text("stack") {
        ui::info(&format!("Stack {}", ui::bold(name)));
    }
    let rows: Vec<Vec<String>> = plan
        .list("services")
        .iter()
        .map(|s| {
            let mut details = s.texts("changes");
            let kept = s.texts("kept");
            if !kept.is_empty() {
                details.push(format!("kept as changed in the dashboard: {}", kept.join(", ")));
            }
            details.extend(s.text("upload").map(|u| format!("uploads {u}")));
            vec![s.s("key").into(), s.s("kind").into(), s.s("action").into(), (s.int("wave") + 1).to_string(), details.join("; ")]
        })
        .collect();
    if !rows.is_empty() {
        ui::table(&["SERVICE", "KIND", "ACTION", "WAVE", "DETAILS"], rows);
    }
    for o in plan.list("orphans").iter().filter(|o| o.yes("remove")) {
        ui::warn(&format!("{} ({}) is no longer in the file: it will be removed.", o.s("key"), o.s("name")));
    }
    plan.texts("warnings").iter().for_each(|w| ui::warn(w));
    plan.texts("errors").iter().for_each(|e| ui::error(e));
}

fn up(app: &App, file: &File, with: &Up) -> Result {
    let stack = Stack::read(file)?;
    let (project, env) = environment(app)?;
    if !with.json {
        ui::info(&format!("{} to {}", ui::bold(&stack.name), ui::bold(&format!("{} / {}", project.s("name"), env.s("name")))));
    }
    let (plan, mut body, values) = plan(app, env.s("id"), &stack, with)?;
    let is_ready = plan.yes("ready");
    if !with.json {
        print_plan(&plan);
    } else if with.dry_run || !is_ready {
        ui::json(&plan)?;
    }
    if !is_ready {
        return Err(Exit(ERROR, String::new()).into());
    }
    if with.dry_run {
        return Ok(());
    }
    body["redeploy"] = with.redeploy.into();
    body["noDeploy"] = with.no_deploy.into();
    let api = app.api()?;
    let r = api.post(&format!("/environments/{}/stacks/up", p(env.s("id"))), &body)?;
    let name = ui::bold(plan.s("stack"));
    let Some(run) = r.text("runId") else {
        if with.json {
            return ui::json(&r);
        }
        ui::success(&format!("Applied {name} without deploying."));
        return Ok(());
    };
    // The folders go up now, and each service deploys when it is its turn.
    let named = stack.named(&values)?;
    for s in r.list("services") {
        let Some(folder) = s.text("upload") else { continue };
        if !named.folders.contains(&tidy(folder)) {
            bail!("the server asked to upload {folder}, which {} does not name. Nothing was sent", stack.name);
        }
        let upload = || {
            let dir = stack.local(folder)?;
            deploy::upload(app, &api.service(s.s("serviceId"))?, &dir, &deploy::Upload { stack_run: Some(run.to_owned()), ..Default::default() })
        };
        upload().map_err(|e| anyhow!("{}: {e:#}", s.s("key")))?;
    }
    if !with.no_wait {
        return follow(app, run, with.json);
    }
    if with.json {
        return ui::json(&r);
    }
    ui::success(&format!("Deploying {name} (run {run}). Follow it with `serve compose ps`."));
    Ok(())
}

fn follow(app: &App, run: &str, json: bool) -> Result {
    let mut seen: HashMap<String, String> = HashMap::new();
    loop {
        let r = app.api()?.one(&format!("/stack-runs/{}", p(run)), "run")?;
        for s in r.list("services").iter().filter(|_| !json) {
            let (key, state) = (s.s("key"), s.s("state"));
            let line = s.text("note").map_or_else(|| state.to_owned(), |n| format!("{state}: {n}"));
            if seen.get(key) == Some(&line) {
                continue;
            }
            match state {
                "success" => ui::success(&format!("{} deployed", ui::bold(key))),
                "unchanged" => ui::line(&ui::dim(&format!("  {key} unchanged"))),
                "failed" | "skipped" => ui::warn(&format!("{} {line}", ui::bold(key))),
                _ => ui::info(&format!("  {key} {line}")),
            }
            seen.insert(key.to_owned(), line);
        }
        if r.s("status") != "running" {
            if json {
                ui::json(&r)?;
            }
            if r.s("status") != "success" {
                return Err(Exit(DEPLOYED, format!("the stack did not deploy in full ({}). See the services above", r.s("status"))).into());
            }
            if !json {
                ui::success(&format!("{} is up.", ui::bold(r.s("stack"))));
            }
            return Ok(());
        }
        std::thread::sleep(PAUSE);
    }
}

/* Looking at stacks, and removing one */

fn stacks(app: &App, env: &Value, name: &str) -> Result<Vec<Value>> {
    let query = if name.is_empty() { &[][..] } else { &[("name", name.to_owned())] };
    crate::api::take(app.api()?.get_with(&format!("/environments/{}/stacks", p(env.s("id"))), query)?, "stacks")
}

fn ps(app: &App, name: Option<String>, file: &File, json: bool) -> Result {
    let (_, env) = environment(app)?;
    let name = name.or_else(|| Stack::read(file).ok().map(|s| s.stack_name())).unwrap_or_default();
    let all = stacks(app, &env, &name)?;
    if json {
        return ui::json(&all.into());
    }
    if all.is_empty() {
        ui::info("No stacks in this environment yet. Run serve compose up.");
        return Ok(());
    }
    for s in &all {
        let last = &s["lastRun"];
        let how = if last.is_object() { format!("last deploy {}", last.s("status")) } else { "never deployed".into() };
        ui::info(&format!("{}  {}", ui::bold(s.s("name")), ui::dim(&how)));
        let rows = s.list("services").iter().map(|x| vec![x.s("stackKey").into(), x.s("name").into(), x.s("type").into(), ui::status(x.s("status"))]);
        ui::table(&["SERVICE", "NAME", "TYPE", "STATUS"], rows.collect());
        for r in last.list("services").iter().filter(|r| matches!(r.s("state"), "failed" | "skipped" | "waiting")) {
            if let Some(note) = r.text("note") {
                ui::warn(&format!("{} {}: {note}", r.s("key"), r.s("state")));
            }
        }
    }
    Ok(())
}

fn down(app: &App, name: Option<String>, file: &File, volumes: bool, yes: bool, json: bool) -> Result {
    let (_, env) = environment(app)?;
    let name = match name {
        Some(n) => n,
        None => Stack::read(file)?.stack_name(),
    };
    if name.is_empty() {
        return Err(usage("name the stack: serve compose down <stack>"));
    }
    let all = stacks(app, &env, &name)?;
    let Some(stack) = all.first() else { bail!("no stack named {name} in {}", env.s("name")) };
    let services: Vec<String> = stack.list("services").iter().map(|s| s.s("name").to_owned()).collect();
    let (what, env_name) = (some_of(&services, 6), env.s("name"));
    let question = if volumes {
        format!("Remove {what} and their data (volumes, databases included) from {env_name}? This cannot be undone.")
    } else {
        format!("Remove {what} from {env_name}?")
    };
    confirm_yes(&question, "remove the stack", yes)?;
    let query = if volumes { &[("volumes", "1".to_owned())][..] } else { &[] };
    let r = app.api()?.delete_with(&format!("/environments/{}/stacks/{}", p(env.s("id")), p(&name)), query)?;
    if json {
        return ui::json(&r);
    }
    ui::success(&format!("Removed {}.", some_of(&r.texts("removed"), 10)));
    if !volumes {
        ui::line(&ui::dim("  Their volumes stay. serve compose down --volumes removes them too."));
    }
    Ok(())
}

/* Export */

/// A plain name of a file: no folder, and nothing that Windows takes for a device.
fn is_plain_name(name: &str) -> bool {
    let first = name.split('.').next().unwrap_or_default().to_uppercase();
    let is_device = matches!(first.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (first.len() == 4 && (first.starts_with("COM") || first.starts_with("LPT")) && first.ends_with(|c: char| c.is_ascii_digit()));
    !name.is_empty() && !matches!(name, "." | "..") && !is_device && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Writes a new file and puts it in place, so that a link that is there is replaced and not followed.
pub fn put_file(path: &Path, text: &[u8], is_secret: bool) -> Result {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(text)?;
    #[cfg(unix)]
    if !is_secret {
        fs::set_permissions(tmp.path(), std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
    }
    #[cfg(not(unix))]
    let _ = is_secret;
    tmp.persist(path)?;
    Ok(())
}

fn export(app: &App, out: &Path, stack: Option<String>, services: Option<String>, values: bool, force: bool) -> Result {
    let (_, env) = environment(app)?;
    let mut query = Vec::new();
    query.extend(stack.map(|s| ("stack", s)));
    query.extend(services.map(|s| ("services", s)));
    if values {
        query.push(("values", "1".into()));
    }
    let r = app.api()?.get_with(&format!("/environments/{}/stacks/export", p(env.s("id"))), &query)?;
    let more = r["files"].as_object().into_iter().flatten().map(|(name, text)| (name.as_str(), text.as_str().unwrap_or_default()));
    let all: BTreeMap<&str, &str> = more.chain([(FILE, r.s("file"))]).collect();
    fs::create_dir_all(out)?;
    // Each file is looked at before the first is written: no half of an export among other files.
    for name in all.keys() {
        if !is_plain_name(name) {
            bail!("the server named a file this folder cannot hold: {name}");
        }
        let path = out.join(name);
        if path.symlink_metadata().is_ok() && !force {
            return Err(usage(format!("{} already exists. Pass --force to write over it, or -o another folder", path.display())));
        }
    }
    for (name, text) in &all {
        put_file(&out.join(name), text.as_bytes(), name.starts_with(".env")).with_context(|| format!("cannot write {name}"))?;
    }
    ui::success(&format!("Wrote {FILE} and {} more file(s) to {}.", all.len() - 1, out.display()));
    r.texts("notes").iter().for_each(|n| ui::warn(n));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(dir: &Path, text: &str) -> Stack {
        Stack { name: FILE.into(), dir: dir.to_owned(), text: text.into() }
    }

    fn values(all: &[(&str, &str)]) -> BTreeMap<String, String> {
        all.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn fills_in_variables() {
        let v = values(&[("A", "x"), ("EMPTY", "")]);
        let text = fill("${A} $${A} ${B:-b} ${B-b} ${EMPTY:-e} ${EMPTY-e} ${B} ${A:?no}", &v);
        assert_eq!(text, "x ${A} b b e   x");
        assert_eq!(tidy("./a//b/"), "a/b");
    }

    #[test]
    fn names_only_what_the_file_names() {
        let s = stack(
            Path::new("/x"),
            "x-base: &base\n  env_file: [./a.env, '${DIR}/b.env']\nservices:\n  web:\n    <<: *base\n    build: ./web\n    environment: { KEY: '${KEY:-1}' }\n  api:\n    build: { context: api/ }\n    env_file: c.env\n  db:\n    compose: db.yml\n",
        );
        let n = s.named(&values(&[("DIR", "env")])).unwrap();
        let sorted = |s: &HashSet<String>| {
            let mut all: Vec<String> = s.iter().cloned().collect();
            all.sort();
            all.join(" ")
        };
        assert_eq!((sorted(&n.files).as_str(), sorted(&n.folders).as_str(), sorted(&n.variables).as_str()), ("a.env c.env db.yml env/b.env", "api web", "DIR KEY"));
        // A variable that the file does not use is not given away.
        assert!(s.values(&["HOME".into(), "PATH".into()]).unwrap().is_empty());
        assert!(stack(Path::new("/x"), "a: [").named(&BTreeMap::new()).is_err());
    }

    #[test]
    fn stays_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (inside, secret) = (dir.path().join("stack"), dir.path().join("secret"));
        fs::create_dir_all(inside.join("web")).unwrap();
        fs::write(&secret, "x").unwrap();
        fs::write(inside.join("a.env"), "x").unwrap();
        let s = stack(&inside, "");
        assert!(s.local("a.env").is_ok() && s.local("web/../a.env").is_ok());
        for path in ["../secret", "web/../../secret", "/etc/passwd", secret.to_str().unwrap()] {
            assert!(s.local(path).unwrap_err().to_string().contains("outside"), "{path}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, inside.join("link")).unwrap();
            assert!(s.local("link").unwrap_err().to_string().contains("leads outside"));
        }
        assert!(s.local("gone").unwrap_err().to_string().contains("does not exist"));
    }

    #[test]
    fn names_the_stack() {
        let name = |dir: &str, text: &str| stack(Path::new(dir), text).stack_name();
        assert_eq!(name("/x/My Shop!", "services: {}"), "My-Shop");
        assert_eq!(name("/x/a", "name: \"shop\" # it\n"), "shop");
        assert_eq!(name("/x/a", "name: ${N}\n"), "");
    }

    #[test]
    fn writes_only_plain_names() {
        assert!([".env.web", FILE, "a_b-1"].iter().all(|n| is_plain_name(n)));
        assert!(["", "..", "a/b", "a\\b", "C:x", "nul.txt", "COM1", "é"].iter().all(|n| !is_plain_name(n)));
    }
}
