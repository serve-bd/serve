//! An answer of the API for the page: the AI gets the JSON, a person gets text.

use serde_json::Value;

/// What an answer has in it when it only carries text: a command's output, a log.
const TEXT_KEYS: [&str; 3] = ["output", "logs", "logTail"];

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.iter().all(is_empty),
        Value::Object(o) => o.values().all(is_empty),
        _ => false,
    }
}

fn plain(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// Lines that a person can read, like YAML, without the empty values.
fn lines(value: &Value, indent: &str) -> Vec<String> {
    let deeper = format!("{indent}  ");
    match value {
        Value::Array(a) => a
            .iter()
            .filter(|v| !is_empty(v))
            .flat_map(|v| {
                if !v.is_object() && !v.is_array() {
                    return vec![format!("{indent}- {}", plain(v))];
                }
                let mut all = lines(v, &deeper);
                if let Some(first) = all.first_mut() {
                    *first = format!("{indent}- {}", &first[deeper.len()..]);
                }
                all
            })
            .collect(),
        Value::Object(o) => o
            .iter()
            .filter(|(_, v)| !is_empty(v))
            .flat_map(|(k, v)| {
                let mut all = vec![format!("{indent}{k}:")];
                if v.is_object() || v.is_array() {
                    all.extend(lines(v, &deeper));
                    return all;
                }
                let text = plain(v);
                if !text.contains('\n') {
                    return vec![format!("{indent}{k}: {text}")];
                }
                all.extend(text.trim_end().split('\n').map(|l| format!("{deeper}{l}")));
                all
            })
            .collect(),
        _ => vec![],
    }
}

/// `is_change`: a finished change answers with the whole new thing, which its card already says better: only a command's
/// output is kept.
pub fn readable(answer: &str, is_change: bool) -> Option<String> {
    let failed = answer.strip_prefix("HTTP ").and_then(|r| r.split_once(": ")).filter(|(code, _)| !code.is_empty() && code.bytes().all(|b| b.is_ascii_digit()));
    let body = failed.map_or(answer, |(_, body)| body);
    // Plain text, or JSON that was cut.
    let Ok(data) = serde_json::from_str::<Value>(body) else { return Some(answer.into()) };
    if !data.is_object() && !data.is_array() {
        return Some(answer.into());
    }
    if failed.is_some() {
        return Some(data["error"].as_str().unwrap_or(answer).into());
    }
    if let Some(text) = TEXT_KEYS.iter().find_map(|k| data.get(k).and_then(Value::as_str)) {
        let code = data["exitCode"].as_i64().filter(|c| *c != 0).map(|c| format!("\n(exit code {c})")).unwrap_or_default();
        let text = text.trim_end();
        return Some(format!("{}{code}", if text.is_empty() { "(no output)" } else { text }));
    }
    if is_change {
        return None;
    }
    let inner = data.as_object().filter(|o| o.len() == 1).and_then(|o| o.values().next()).filter(|v| v.is_object() || v.is_array()).unwrap_or(&data);
    let text = lines(inner, "").join("\n");
    Some(if text.is_empty() { "(nothing)".into() } else { text })
}

#[cfg(test)]
mod tests {
    use super::readable;

    #[test]
    fn answers_for_people() {
        let services = r#"{"services":[{"id":"a","name":"web","domains":["x.y","z"],"image":null,"env":{}},{"id":"b"}]}"#;
        assert_eq!(readable(services, false).unwrap(), "- id: a\n  name: web\n  domains:\n    - x.y\n    - z\n- id: b");
        assert_eq!(readable(r#"{"output":"hi\n","exitCode":3}"#, true).unwrap(), "hi\n(exit code 3)");
        assert_eq!(readable(r#"{"service":{"id":"a"}}"#, true), None);
        assert_eq!(readable(r#"HTTP 404: {"error":"Service not found"}"#, false).unwrap(), "Service not found");
        assert_eq!(readable(r#"{"a":"x\ny\n","b":1}"#, false).unwrap(), "a:\n  x\n  y\nb: 1");
        assert_eq!(readable("{cut", false).unwrap(), "{cut");
        assert_eq!(readable(r#"{"a":[]}"#, false).unwrap(), "(nothing)");
    }
}
