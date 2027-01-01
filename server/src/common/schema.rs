//! Files people write for Serve (serve.json, serve-compose.yml), checked against a JSON schema (data/*.json).
//! `x-message` is what people read when a value does not fit, `x-custom` names a check a schema cannot say, and
//! `x-trim` marks text whose ends do not count.

use std::sync::LazyLock;

use jsonschema::{Keyword, ValidationError, Validator, paths::Location};
use serde_json::{Map, Value};

use crate::{actions::http_options, variables::refs};

pub struct Schema {
    rules: Value,
    validator: Validator,
}

pub static SERVE_JSON: LazyLock<Schema> = LazyLock::new(|| Schema::new(include_str!("../../data/serve-schema.json")));

pub static STACK: LazyLock<Schema> = LazyLock::new(|| Schema::new(include_str!("../../data/stack-schema.json")));

/// Whether a value passes the check with this message.
fn passes(check: &str, value: &Value) -> bool {
    let text = value.as_str().unwrap_or_default();
    let size = value.as_object().map_or(0, Map::len);
    let climbs = |p: &str| p.split(['/', '\\']).any(|part| part == "..");
    match check {
        "Use at most 20 environments" => size <= 20,
        "Use at most 30 headers" => size <= 30,
        "Use at most 100 build arguments" => size <= 100,
        "Each path can have one redirect." => {
            let from: Vec<&Value> = value.as_array().into_iter().flatten().map(|r| &r["from"]).collect();
            from.iter().enumerate().all(|(i, f)| !from[..i].contains(f))
        }
        "Use * or an origin like https://app.example.com" => http_options::is_origin(text),
        "Header values cannot contain \", \\, $, braces or backticks" => !text.contains(['"', '\\', '$', '{', '}', '`']),
        "This header is managed by the proxy" => !http_options::is_managed(text),
        "References like ${{postgres.DATABASE_URL}} are set in the dashboard, not in serve.json" => !text.contains("${{"),
        "Use a cron expression like 0 3 * * * (every day at 03:00)" => (5..=6).contains(&text.split_whitespace().count()) && text.parse::<croner::Cron>().is_ok(),
        "Use a path inside the repository, like docker/Dockerfile" => !text.starts_with('/') && !climbs(text),
        "Use a path inside the stack's folder, like ./api" => !text.starts_with(['/', '~']) && text.as_bytes().get(1) != Some(&b':') && !climbs(text),
        "This name means shared variables in ${{ }} links. Pick another." => !refs::is_scope(text),
        // One that needs more than its own value is checked by the caller.
        _ => true,
    }
}

struct Custom(Vec<String>);

impl<'i> Keyword<'i> for Custom {
    fn validate(&self, value: &'i Value) -> Result<(), ValidationError<'i>> {
        self.0.iter().find(|c| !passes(c, value)).map_or(Ok(()), |c| Err(ValidationError::custom(c.clone())))
    }

    fn is_valid(&self, value: &'i Value) -> bool {
        self.0.iter().all(|c| passes(c, value))
    }
}

fn custom<'a>(_: &'a Map<String, Value>, value: &'a Value, _: Location) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
    Ok(Box::new(Custom(value.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect())))
}

/// "tasks[0].schedule: " of a path like /tasks/0/schedule.
pub fn place(path: &str) -> String {
    let mut out = String::new();
    for part in path.split('/').skip(1) {
        let part = part.replace("~1", "/").replace("~0", "~");
        if part.bytes().all(|b| b.is_ascii_digit()) {
            out += &format!("[{part}]");
        } else {
            out += &format!("{}{part}", if out.is_empty() { "" } else { "." });
        }
    }
    if out.is_empty() { out } else { out + ": " }
}

impl Schema {
    fn new(text: &str) -> Self {
        Self::of(serde_json::from_str(text).expect("the schema is valid JSON"))
    }

    pub fn of(rules: Value) -> Self {
        let validator = jsonschema::options().with_keyword("x-custom", custom).build(&rules).expect("the schema is valid");
        Self { rules, validator }
    }

    /// Problems of a value, at most 20, each with its place in front.
    pub fn problems(&self, value: &Value) -> Vec<String> {
        let mut out = Vec::new();
        for e in self.validator.iter_errors(value).take(20) {
            self.tell(&e, &mut out);
        }
        out.truncate(20);
        out
    }

    /// One problem in words. Of several forms the one that the value is meant to be counts.
    fn tell(&self, e: &ValidationError<'_>, out: &mut Vec<String>) {
        use jsonschema::error::ValidationErrorKind as Kind;
        if let Kind::AnyOf { context } = e.kind() {
            let other = |x: &ValidationError<'_>| matches!(x.kind(), Kind::Type { .. }) && x.instance_path() == e.instance_path();
            if let Some(meant) = context.iter().find(|c| !c.iter().any(other)) {
                return meant.iter().for_each(|x| self.tell(x, out));
            }
        }
        // A name that does not fit: its rule stands under `propertyNames`.
        if let Kind::PropertyNames { error } = e.kind() {
            let name = error.instance().as_str().map(|n| format!("{n}: ")).unwrap_or_default();
            return out.push(format!("{}{name}{}", place(e.instance_path().as_str()), self.words(error)));
        }
        out.push(format!("{}{}", place(e.instance_path().as_str()), self.words(e)));
    }

    fn words(&self, e: &ValidationError<'_>) -> String {
        use jsonschema::error::ValidationErrorKind as Kind;
        if let Kind::AdditionalProperties { unexpected } | Kind::UnevaluatedProperties { unexpected } = e.kind() {
            let names = unexpected.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", ");
            return format!("unknown setting{} {names}", if unexpected.len() == 1 { "" } else { "s" });
        }
        // The rule that failed stands beside its message.
        let rule = e.schema_path().as_str();
        let own = rule.rsplit_once('/').and_then(|(parent, _)| self.rules.pointer(parent)?["x-message"].as_str());
        own.filter(|_| matches!(e.kind(), Kind::Pattern { .. } | Kind::MinLength { .. } | Kind::MaxLength { .. })).map_or_else(|| e.to_string(), str::to_owned)
    }

    /// Takes the space off the ends of text where it does not count.
    pub fn trim(&self, value: &mut Value) {
        trim(&self.rules, &self.rules, value);
    }
}

fn trim(root: &Value, rule: &Value, value: &mut Value) {
    if let Some(at) = rule["$ref"].as_str().and_then(|r| root.pointer(r.trim_start_matches('#'))) {
        return trim(root, at, value);
    }
    for one in rule["anyOf"].as_array().into_iter().flatten() {
        trim(root, one, value);
    }
    match value {
        Value::String(s) if rule["x-trim"] == true => *s = s.trim().to_owned(),
        Value::Array(a) => a.iter_mut().for_each(|v| trim(root, &rule["items"], v)),
        Value::Object(o) => {
            for (key, v) in o.iter_mut() {
                let own = &rule["properties"][key.as_str()];
                trim(root, if own.is_null() { &rule["additionalProperties"] } else { own }, v);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn says_what_is_wrong() {
        let get = |v: Value| SERVE_JSON.problems(&v).join("\n");
        assert_eq!(
            get(json!({ "deploy": { "replicas": 2 }, "http": { "headers": { "X-A": "b" } }, "variables": { "values": { "A": "1", "B": { "value": "x", "build": true } } } })),
            ""
        );
        assert_eq!(get(json!({ "deploy": { "replcas": 2 } })), "deploy: unknown setting \"replcas\"");
        assert_eq!(get(json!({ "tasks": [{ "name": "a", "command": "x", "schedule": "often" }] })), "tasks[0].schedule: Use a cron expression like 0 3 * * * (every day at 03:00)");
        assert_eq!(get(json!({ "healthcheck": { "path": "up" } })), "healthcheck.path: Use a path like /health");
        assert_eq!(get(json!({ "build": { "dockerfile": "../x" } })), "build.dockerfile: Use a path inside the repository, like docker/Dockerfile");
        assert!(get(json!({ "http": { "headers": { "Host": "x" } } })).contains("managed by the proxy"));
        let mut v = json!({ "tasks": [{ "name": " a ", "command": " x ", "schedule": "* * * * *" }], "files": [{ "path": " /a ", "content": " b " }] });
        SERVE_JSON.trim(&mut v);
        assert_eq!((&v["tasks"][0]["name"], &v["files"][0]["path"], &v["files"][0]["content"]), (&json!("a"), &json!("/a"), &json!(" b ")));
    }
}
