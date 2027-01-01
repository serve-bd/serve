//! MongoDB through mongosh: fixed code, with the request beside it. Filters and pipelines are Extended JSON, read and
//! never run.

use serde_json::{Map, Value, json};

use super::{Creds, MOST_COUNTED, MOST_ROWS, SECONDS, packed, sh};

const CODE: &str = include_str!("../../../data/databases/explorer/mongo.js");

pub const READS: [&str; 4] = ["find", "aggregate", "count", "distinct"];
pub const WRITES: [&str; 3] = ["insert", "update", "delete"];

/// Whether a pipeline writes, anywhere in it.
pub fn writes(v: &Value) -> bool {
    match v {
        Value::Array(a) => a.iter().any(writes),
        Value::Object(o) => o.iter().any(|(k, v)| k == "$out" || k == "$merge" || writes(v)),
        _ => false,
    }
}

/// `input`: the operation with what it needs. It only reads unless `readOnly` is false.
pub fn script(c: &Creds, input: Value) -> Vec<String> {
    let mut all = Map::from_iter([("skip".to_owned(), json!(0)), ("limit".into(), json!(MOST_ROWS)), ("countCap".into(), json!(MOST_COUNTED)), ("readOnly".into(), json!(true))]);
    all.extend(input.as_object().cloned().unwrap_or_default().into_iter().filter(|(_, v)| !v.is_null()));
    all.insert("timeoutMs".into(), json!(SECONDS * 1000));
    let tls = if c.tls { " --tls --tlsAllowInvalidCertificates" } else { "" };
    vec![
        // In a file: one variable holds at most 128 KB.
        r#"export SERVE_INPUT_FILE="$(mktemp)""#.into(),
        format!("printf '%s' {} > \"$SERVE_INPUT_FILE\"", sh(&packed(&Value::Object(all).to_string()))),
        format!(
            "$T mongosh --quiet --norc{tls} -u {} -p {} --authenticationDatabase admin admin --eval {}; r=$?; rm -f \"$SERVE_INPUT_FILE\"; (exit $r)",
            sh(&c.username),
            sh(&c.password),
            sh(CODE)
        ),
    ]
}

/// What the script printed; Err: the database's own error.
pub fn read(stdout: &str) -> anyhow::Result<Result<Value, String>> {
    let line = stdout.lines().find_map(|l| l.strip_prefix("SERVE_JSON")).ok_or_else(|| anyhow::anyhow!("MongoDB did not answer."))?;
    let v: Value = serde_json::from_str(line)?;
    Ok(match v["error"].as_str() {
        Some(e) => Err(e.to_owned()),
        None => Ok(v),
    })
}

/// Exact Extended JSON made easy to read: plain numbers where a browser holds them exactly, dates as text. Long
/// numbers and decimals stay as they are, so nothing is rounded.
pub fn readable(exact: &str) -> String {
    const SAFE: i64 = (1 << 53) - 1;
    fn simple(v: Value) -> Value {
        match v {
            Value::Array(a) => a.into_iter().map(simple).collect(),
            Value::Object(o) => {
                if o.len() == 1
                    && let Some((key, x)) = o.iter().next()
                {
                    let text = x.as_str();
                    let whole = text.and_then(|t| t.parse::<i64>().ok()).filter(|n| n.abs() <= SAFE);
                    match key.as_str() {
                        "$numberInt" | "$numberLong" if whole.is_some() => return json!(whole),
                        "$numberDouble" => {
                            if let Some(n) = text.and_then(double) {
                                return n;
                            }
                        }
                        "$date" => {
                            let ms = x["$numberLong"].as_str().and_then(|t| t.parse().ok()).and_then(chrono::DateTime::from_timestamp_millis);
                            if let Some(t) = ms.filter(|t| (1970..=9999).contains(&chrono::Datelike::year(t))) {
                                return json!({ "$date": t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true) });
                            }
                        }
                        _ => {}
                    }
                }
                Value::Object(o.into_iter().map(|(k, v)| (k, simple(v))).collect())
            }
            v => v,
        }
    }
    /// A number that is written the same way it is read.
    fn double(text: &str) -> Option<Value> {
        let n: f64 = text.parse().ok().filter(|n: &f64| n.is_finite())?;
        let short = text.strip_suffix(".0").unwrap_or(text);
        if n == 0.0 {
            return matches!(short, "0" | "-0").then(|| json!(0));
        }
        if n.fract() == 0.0 && n.abs() <= SAFE as f64 {
            return (format!("{n:.0}") == short).then(|| json!(n as i64));
        }
        (n.to_string() == short).then(|| json!(n))
    }
    serde_json::from_str(exact).ok().map(simple).and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or_else(|| exact.to_owned())
}
