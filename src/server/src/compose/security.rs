//! Compose options that give containers control over the host, or a place in Serve's own networks. Only the Root
//! organization may use them. What cannot be checked is refused, never let through.

use serde_json::{Map, Value};

use super::yaml;

type Object = Map<String, Value>;

const DANGEROUS_KEYS: [&str; 8] = ["privileged", "cap_add", "devices", "security_opt", "sysctls", "userns_mode", "cgroup_parent", "device_cgroup_rules"];
const HOST_MODES: [&str; 4] = ["pid", "ipc", "uts", "network_mode"];

/// Everything in the file that only the Root organization may use, in words. Empty: it is fine for everyone.
pub fn issues(content: &str) -> Vec<String> {
    let doc = match yaml::parse(content) {
        Ok(doc) => doc,
        Err(e) => return vec![e.to_string()],
    };
    let mut out = Vec::new();
    // Other files are not checked here, so they cannot be pulled in.
    if truthy(doc.get("include")) {
        out.push("\"include\" is not allowed".into());
    }
    // Secrets and configs from files are mounted into containers: a file outside the stack is a host file.
    for kind in ["secrets", "configs"] {
        for (name, def) in entries(doc.get(kind)) {
            if let Some(file) = def["file"].as_str().filter(|f| leads_outside(f)) {
                out.push(format!("{kind} {name}: file \"{file}\" is not allowed"));
            }
        }
    }
    for (name, service) in entries(doc.get("services")) {
        if let Value::Object(service) = service {
            service_issues(&name, service, &mut out);
        }
    }
    for (name, volume) in entries(doc.get("volumes")) {
        let opts = &volume["driver_opts"];
        if truthy(opts.get("device")) || truthy(opts.get("o")) {
            out.push(format!("volume {name}: driver_opts with host devices are not allowed"));
        }
        // A volume by its own name could be another stack's data on the same server.
        if truthy(volume.get("external")) {
            out.push(format!("volume {name}: outside volumes are not allowed"));
        } else if volume.get("name").is_some() {
            out.push(format!("volume {name}: a custom volume name is not allowed"));
        }
    }
    out.extend(network_issues(&doc));
    out
}

fn service_issues(name: &str, service: &Object, out: &mut Vec<String>) {
    let get = |key: &str| service.get(key).unwrap_or(&Value::Null);
    let mut not_allowed = |what: String| out.push(format!("{name}: {what} is not allowed"));
    for key in DANGEROUS_KEYS {
        if truthy(service.get(key)) {
            not_allowed(format!("\"{key}\""));
        }
    }
    // Sharing namespaces with the host or with arbitrary containers breaks isolation.
    for key in HOST_MODES {
        if let Some(v) = get(key).as_str().filter(|v| *v == "host" || v.starts_with("container:") || interpolated(v)) {
            not_allowed(format!("\"{key}: {v}\""));
        }
    }
    if truthy(get("extends").get("file")) {
        not_allowed("\"extends\" from another file".into());
    }
    // Another container's volumes (Serve's database among them), the host's cgroups.
    if truthy(service.get("volumes_from")) {
        not_allowed("\"volumes_from\"".into());
    }
    // Host ports: the file's own, like the ones Serve publishes, are for the Root organization.
    if get("ports").as_array().map_or_else(|| truthy(service.get("ports")), |p| !p.is_empty()) {
        out.push(format!("{name}: publishing host ports (\"ports\") is not allowed; use Domains & ports"));
    }
    let mut not_allowed = |what: String| out.push(format!("{name}: {what} is not allowed"));
    if let Some(v) = get("cgroup").as_str().filter(|v| *v == "host" || interpolated(v)) {
        not_allowed(format!("\"cgroup: {v}\""));
    }
    build_issues(get("build"), &mut not_allowed);
    let env_files = match get("env_file") {
        Value::Array(files) => files.iter().collect(),
        v @ Value::String(_) => vec![v],
        _ => Vec::new(),
    };
    for f in env_files {
        // Compose fills in variables here too: one could name any host file.
        if let Some(file) = f.as_str().or(f["path"].as_str()).filter(|f| !f.is_empty() && leads_outside(f)) {
            not_allowed(format!("env_file \"{file}\""));
        }
    }
    for v in get("volumes").as_array().into_iter().flatten() {
        let source = match v {
            Value::String(s) => s.split(':').next().unwrap_or_default(),
            v if v["type"] == "bind" => v["source"].as_str().unwrap_or_default(),
            _ => "",
        };
        // A variable could turn into any host path once Compose fills it in.
        if interpolated(source) {
            out.push(format!("{name}: volume source \"{source}\" cannot use variables"));
        } else if source.starts_with(['/', '~']) || source.contains("..") || source.contains("docker.sock") {
            out.push(format!("{name}: bind mount \"{source}\" is not allowed"));
        }
    }
}

fn build_issues(build: &Value, not_allowed: &mut impl FnMut(String)) {
    let context = build.as_str().or(build["context"].as_str()).unwrap_or_default();
    if !has_scheme(context) && !context.is_empty() && leads_outside(context) {
        not_allowed(format!("build context \"{context}\""));
    }
    let Value::Object(b) = build else { return };
    let get = |key: &str| b.get(key).unwrap_or(&Value::Null);
    // Extra contexts are build contexts too.
    let extra: Vec<String> = match get("additional_contexts") {
        Value::Array(all) => all.iter().map(|e| shown(e).split_once('=').map(|(_, c)| c.to_owned()).unwrap_or_default()).collect(),
        all => entries(Some(all)).into_iter().map(|(_, c)| shown(c)).collect(),
    };
    for c in extra {
        let elsewhere =
            c.split_once(':').is_some_and(|(scheme, _)| ["docker-image", "service", "oci-layout", "http", "https", "git"].iter().any(|s| s.eq_ignore_ascii_case(scheme)));
        if !elsewhere && leads_outside(&c) {
            not_allowed(format!("build context \"{c}\""));
        }
    }
    // It would hand the build Serve's own SSH agent.
    if truthy(b.get("ssh")) {
        not_allowed("\"build.ssh\"".into());
    }
    // The host's network (its loopback services) or extra rights for RUN steps.
    if let Some(network) = b.get("network").filter(|n| !matches!(n.as_str(), Some("default" | "none"))) {
        not_allowed(format!("\"build.network: {}\"", shown(network)));
    }
    for key in ["privileged", "entitlements", "secrets"] {
        if truthy(b.get(key)) {
            not_allowed(format!("\"build.{key}\""));
        }
    }
    if let Some(file) = get("dockerfile").as_str().filter(|f| leads_outside(f)) {
        not_allowed(format!("dockerfile \"{file}\""));
    }
}

/// Joining an outside network (Serve's own, or another environment's) or taking a name Serve's
/// containers answer to: a container there could pose as Serve's database or dashboard.
fn network_issues(doc: &Object) -> Vec<String> {
    let mut out = Vec::new();
    for (name, net) in entries(doc.get("networks")) {
        let Value::Object(net) = net else { continue };
        if truthy(net.get("external")) {
            out.push(format!("network {name}: outside networks are not allowed"));
        // macvlan, ipvlan, host…: a container straight on the host's own network, past the proxy.
        } else if let Some(driver) = net.get("driver").filter(|d| *d != "bridge") {
            out.push(format!("network {name}: the driver \"{}\" is not allowed", shown(driver)));
        } else if truthy(net.get("driver_opts")) {
            out.push(format!("network {name}: driver_opts are not allowed"));
        } else if let Some(own) = net.get("name").and_then(Value::as_str).filter(|n| reserved(n) || interpolated(n)) {
            out.push(format!("network {name}: the name \"{own}\" is not allowed"));
        }
    }
    for (name, service) in entries(doc.get("services")) {
        // The service name is a network alias too.
        if reserved(&name) {
            out.push(format!("service {name}: the name is reserved"));
        }
        let Value::Object(service) = service else { continue };
        for key in ["container_name", "hostname"] {
            match service.get(key).and_then(Value::as_str) {
                Some(v) if reserved(v) => out.push(format!("{name}: {key} \"{v}\" is reserved")),
                Some(v) if interpolated(v) => out.push(format!("{name}: {key} cannot use variables")),
                _ => {}
            }
        }
        if let Some(mode) = service.get("network_mode").and_then(Value::as_str).filter(|m| m.starts_with("container:") || interpolated(m)) {
            out.push(format!("{name}: \"network_mode: {mode}\" is not allowed"));
        }
        if let Some(Value::Object(nets)) = service.get("networks") {
            for (net, cfg) in nets {
                for alias in cfg["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|a| reserved(a) || interpolated(a)) {
                    out.push(format!("{name}: alias \"{alias}\" on {net} is not allowed"));
                }
            }
        }
    }
    out
}

/// A name Serve's own containers have: serve, serve-db, serve_x…
fn reserved(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    name.strip_prefix("serve").is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_', '.']))
}

/// `${VAR}` in a value: Compose fills it in later, from the service's variables (`$$` is a plain `$`).
fn interpolated(v: &str) -> bool {
    v.replace("$$", "").contains('$')
}

/// A path out of the stack's folder, or one a variable could lead there.
fn leads_outside(path: &str) -> bool {
    path.starts_with(['/', '~']) || path.split(['/', '\\']).any(|part| part == "..") || interpolated(path)
}

/// `https://…`, `git://…`
fn has_scheme(context: &str) -> bool {
    context.split_once("://").is_some_and(|(scheme, _)| !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphabetic()))
}

/// Set to something: not missing, null, false, 0 or empty text. An empty list or mapping counts as set.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

fn entries(v: Option<&Value>) -> Vec<(String, &Value)> {
    match v {
        Some(Value::Object(map)) => map.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Some(Value::Array(list)) => list.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
        _ => Vec::new(),
    }
}

/// A value in a message; a list as its values with commas.
fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(list) => list.iter().map(shown).collect::<Vec<_>>().join(","),
        v => v.to_string(),
    }
}

/// Names in a compose file that others answer to: services everywhere by their slug, and private names in the
/// same environment.
pub fn name_clashes(content: &str, slugs: &[&str], hosts: &[&str]) -> Vec<String> {
    let Ok(file) = super::yaml::parse_any(content) else { return Vec::new() };
    let owner = |name: &str| {
        let name = name.to_lowercase();
        if slugs.iter().any(|s| name.strip_prefix(&s.to_lowercase()).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))) {
            return Some("belongs to another service");
        }
        hosts.iter().any(|h| h.eq_ignore_ascii_case(&name)).then_some("is the private hostname of another service in this environment")
    };
    let mut out = Vec::new();
    for (name, service) in file.get("services").and_then(Value::as_object).into_iter().flatten() {
        if let Some(why) = owner(name) {
            out.push(format!("service {name}: the name {why}"));
        }
        for key in ["container_name", "hostname"] {
            if let Some((v, why)) = service[key].as_str().and_then(|v| Some((v, owner(v)?))) {
                out.push(format!("{name}: {key} \"{v}\" {why}"));
            }
        }
        let networks = service["networks"].as_object().into_iter().flatten();
        for alias in networks.filter_map(|(_, n)| n["aliases"].as_array()).flatten().filter_map(Value::as_str) {
            if let Some(why) = owner(alias) {
                out.push(format!("{name}: alias \"{alias}\" {why}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_others() {
        let file = "services:\n  Web-1:\n    hostname: db\n  ok:\n    networks: { default: { aliases: [web] } }\n";
        assert_eq!(name_clashes(file, &["web"], &["DB"]).len(), 3);
        assert!(name_clashes(file, &["we"], &[]).is_empty());
    }

    /// What the Node version of Serve said of the same files.
    #[test]
    fn same_answers_as_node() {
        #[derive(serde::Deserialize)]
        struct Case {
            file: String,
            /// `file` is the path of a template.
            #[serde(default)]
            template: bool,
            issues: Vec<String>,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!("../../tests/compose-cases.json")).unwrap();
        assert!(cases.len() > 700);
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|c| {
                let got = if c.template { issues(&std::fs::read_to_string(templates.join(&c.file)).unwrap()) } else { issues(&c.file) };
                (got != c.issues).then(|| format!("{}\n  node {:?}\n  rust {got:?}\n", c.file, c.issues))
            })
            .collect();
        assert!(wrong.is_empty(), "{} of {} differ:\n{}", wrong.len(), cases.len(), wrong[..wrong.len().min(12)].join("\n"));
    }

    /// Node names what is wrong inside these; here they are refused as a whole.
    #[test]
    fn refused_where_node_reads_on() {
        for file in ["services: &s\n  web:\n    pid: host\n    x: *s\n", "services:\n  ? [a, b]\n  : { pid: host }\n"] {
            assert_eq!(issues(file), ["the compose file is not valid YAML"]);
        }
    }

    #[test]
    fn a_file_that_explodes_through_aliases_is_refused() {
        let mut file = "a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n".to_owned();
        for i in 1..12 {
            file.push_str(&format!("a{i}: &a{i} [{}]\n", vec![format!("*a{}", i - 1); 10].join(", ")));
        }
        assert_eq!(issues(&file), ["the compose file is not valid YAML"]);
        let deep = format!("a: {}", "[".repeat(5000));
        assert_eq!(issues(&deep), ["the compose file is not valid YAML"]);
    }
}
