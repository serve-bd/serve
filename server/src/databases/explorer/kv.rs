//! Redis and Valkey through their client.

use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{anyhow, bail};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{Bad, Creds, PAGE, Script, bad, piped, sh, text::exact};

const SCAN: &str = include_str!("../../../data/databases/explorer/scan.lua");
const KEY: &str = include_str!("../../../data/databases/explorer/key.lua");
/// Bytes shown of a text.
const MOST_TEXT: i64 = 64 * 1024;

/// Commands that only read.
const READS: &str = "GET MGET STRLEN GETRANGE SUBSTR LCS EXISTS TYPE TTL PTTL EXPIRETIME PEXPIRETIME DBSIZE SCAN RANDOMKEY
HGET HMGET HGETALL HKEYS HVALS HLEN HEXISTS HSTRLEN HSCAN HRANDFIELD HTTL HPTTL HEXPIRETIME HPEXPIRETIME
LRANGE LINDEX LLEN LPOS SMEMBERS SISMEMBER SMISMEMBER SCARD SSCAN SRANDMEMBER SINTER SUNION SDIFF SINTERCARD
ZRANGE ZRANGEBYSCORE ZREVRANGE ZREVRANGEBYSCORE ZRANGEBYLEX ZREVRANGEBYLEX ZSCORE ZMSCORE ZCARD ZCOUNT ZLEXCOUNT ZRANK ZREVRANK ZSCAN ZRANDMEMBER ZINTER ZUNION ZDIFF ZINTERCARD
XRANGE XREVRANGE XLEN XPENDING BITCOUNT BITPOS GETBIT BITFIELD_RO PFCOUNT GEOPOS GEODIST GEOHASH GEOSEARCH GEORADIUS_RO GEORADIUSBYMEMBER_RO SORT_RO
EVAL_RO EVALSHA_RO FCALL_RO INFO PING ECHO TIME LASTSAVE ROLE";

/// Commands with parts, and the parts that only read.
const PARTS: [(&str, &[&str]); 11] = [
    ("OBJECT", &["ENCODING", "FREQ", "IDLETIME", "REFCOUNT", "HELP"]),
    ("MEMORY", &["USAGE", "STATS", "DOCTOR", "MALLOC-STATS", "HELP"]),
    ("XINFO", &["STREAM", "GROUPS", "CONSUMERS", "HELP"]),
    ("CLIENT", &["LIST", "INFO", "GETNAME", "ID", "HELP"]),
    ("COMMAND", &["COUNT", "INFO", "DOCS", "LIST", "GETKEYS", "GETKEYSANDFLAGS", "HELP"]),
    ("SLOWLOG", &["GET", "LEN", "HELP"]),
    ("LATENCY", &["LATEST", "HISTORY", "DOCTOR", "HISTOGRAM", "HELP"]),
    ("PUBSUB", &["CHANNELS", "NUMSUB", "NUMPAT", "SHARDCHANNELS", "SHARDNUMSUB", "HELP"]),
    ("FUNCTION", &["LIST", "STATS", "HELP"]),
    ("SCRIPT", &["EXISTS", "HELP"]),
    ("MODULE", &["LIST", "HELP"]),
];

/// They never end, change the connection, or stop the server. The last ones are the client's own: CONNECT would lead
/// it to another server.
const NEVER: [&str; 21] = [
    "MONITOR",
    "SUBSCRIBE",
    "PSUBSCRIBE",
    "SSUBSCRIBE",
    "UNSUBSCRIBE",
    "PUNSUBSCRIBE",
    "SUNSUBSCRIBE",
    "SYNC",
    "PSYNC",
    "SELECT",
    "AUTH",
    "HELLO",
    "RESET",
    "QUIT",
    "SHUTDOWN",
    "DEBUG",
    "CONNECT",
    "EXIT",
    "CLEAR",
    "HELP",
    "RESTART",
];

/// The bytes an escape stands for, and how many characters it takes after the backslash.
fn escaped(rest: &[char]) -> (Vec<u8>, usize) {
    if rest.first() == Some(&'x')
        && let Some(byte) = rest.get(1..3).and_then(|h| u8::from_str_radix(&h.iter().collect::<String>(), 16).ok().filter(|_| h.iter().all(char::is_ascii_hexdigit)))
    {
        return (vec![byte], 3);
    }
    let c = rest.first().copied().unwrap_or('\\');
    let plain = match c {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'b' => '\u{8}',
        'a' => '\u{7}',
        c => c,
    };
    (plain.to_string().into_bytes(), 1)
}

/// Splits a line as redis-cli does: "…" takes escapes, '…' takes \'.
pub fn arguments(line: &str) -> Result<Vec<Vec<u8>>, Bad> {
    let s: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if s[i].is_whitespace() {
            i += 1;
            continue;
        }
        let mut word: Vec<u8> = Vec::new();
        let mut add = |c: char| word.extend(c.to_string().into_bytes());
        let quote = s[i];
        if matches!(quote, '"' | '\'') {
            i += 1;
            let mut closed = false;
            while i < s.len() {
                if s[i] == quote {
                    closed = true;
                    i += 1;
                    break;
                }
                if quote == '"' && s[i] == '\\' && i + 1 < s.len() {
                    let (bytes, n) = escaped(&s[i + 1..]);
                    word.extend(bytes);
                    i += 1 + n;
                } else if quote == '\'' && s[i] == '\\' && s.get(i + 1) == Some(&'\'') {
                    word.push(b'\'');
                    i += 2;
                } else {
                    word.extend(s[i].to_string().into_bytes());
                    i += 1;
                }
            }
            if !closed || s.get(i).is_some_and(|c| !c.is_whitespace()) {
                return bad("Unbalanced quotes in the command.");
            }
        } else {
            while i < s.len() && !s[i].is_whitespace() {
                add(s[i]);
                i += 1;
            }
        }
        out.push(word);
    }
    Ok(out)
}

/// Why a command may not run; None when it may.
pub fn refusal(args: &[Vec<u8>], read_only: bool) -> Option<String> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9_.|-]*$").expect("the pattern is valid"));
    let upper = |a: &Vec<u8>| a.iter().map(|b| char::from(*b)).collect::<String>().to_uppercase();
    let Some(name) = args.first().map(upper) else { return Some("Write a command first.".into()) };
    if !NAME.is_match(&name) {
        return Some("Start with a command name, like GET or SCAN.".into());
    }
    if NEVER.contains(&name.as_str()) {
        return Some(if name == "SELECT" { "Choose the database above instead of SELECT.".into() } else { format!("{name} cannot run from here.") });
    }
    if !read_only {
        return None;
    }
    if let Some((_, parts)) = PARTS.iter().find(|(n, _)| *n == name) {
        let part = args.get(1).map(upper).unwrap_or_default();
        if parts.contains(&part.as_str()) {
            return None;
        }
        let allowed = parts.iter().map(|p| format!("{name} {p}")).collect::<Vec<_>>().join(", ");
        return Some(format!("{name} {} is not allowed in read only mode. Allowed: {allowed}.", if part.is_empty() { "…" } else { &part }));
    }
    if READS.split_whitespace().any(|r| r == name) {
        return None;
    }
    // It reads every key at once: on a large database the server stops for everyone meanwhile.
    if name == "KEYS" {
        return Some("KEYS can stop a big database while it runs. Use SCAN (or the key list) instead.".into());
    }
    Some(format!("{name} can change data, so it is not allowed in read only mode. Allow changes to run it."))
}

/// An argument in quotes: each byte that is no plain sign as \xHH.
fn quoted(arg: &[u8]) -> String {
    let mut out = String::from("\"");
    for b in arg {
        match b {
            b'"' | b'\\' | b'\'' => out += &format!("\\x{b:02x}"),
            0x20..0x7f => out.push(char::from(*b)),
            b => out += &format!("\\x{b:02x}"),
        }
    }
    out + "\""
}

/// Runs a command in one of the numbered databases. It goes in on the input: one argument holds at most 128 KB.
pub fn command(c: &Creds, database: u8, args: &[Vec<u8>]) -> Script {
    let line = args.iter().map(|a| quoted(a)).collect::<Vec<_>>().join(" ");
    Ok(vec![
        format!("export REDISCLI_AUTH={0} VALKEYCLI_AUTH={0}", sh(&c.password)),
        format!(
            "{} | $T {}-cli --no-auth-warning{} --quoted-input --quoted-json -n {database}",
            piped(&format!("{line}\n")),
            if c.engine == "valkey" { "valkey" } else { "redis" },
            if c.tls { " --tls --insecure" } else { "" }
        ),
    ])
}

fn words(args: &[&str]) -> Vec<Vec<u8>> {
    args.iter().map(|a| a.as_bytes().to_vec()).collect()
}

pub fn scan(c: &Creds, database: u8, cursor: &str, pattern: &str) -> Script {
    if cursor.is_empty() || !cursor.bytes().all(|b| b.is_ascii_digit()) {
        return bad("Unexpected cursor.");
    }
    command(c, database, &words(&["EVAL_RO", SCAN, "0", cursor, if pattern.is_empty() { "*" } else { pattern }, "100"]))
}

pub fn key(c: &Creds, database: u8, key: &[u8], at: &str) -> Script {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+|\d+-\d+)$").expect("the pattern is valid"));
    if !PLACE.is_match(at) {
        return bad("Unexpected position.");
    }
    let mut args = words(&["EVAL_RO", KEY, "1"]);
    args.push(key.to_vec());
    args.extend(words(&[at, &PAGE.to_string(), &MOST_TEXT.to_string()]));
    command(c, database, &args)
}

pub fn keyspace(c: &Creds) -> Script {
    command(c, 0, &words(&["INFO", "keyspace"]))
}

/* What comes back */

/// The bytes of the client's quoted form, without the quotes.
fn unquoted(text: &str) -> Vec<u8> {
    let s: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < s.len() {
        if s[i] == '\\' && i + 1 < s.len() {
            let (bytes, n) = escaped(&s[i + 1..]);
            out.extend(bytes);
            i += 1 + n;
        } else {
            out.extend(s[i].to_string().into_bytes());
            i += 1;
        }
    }
    out
}

fn looks_quoted(text: &str) -> bool {
    text.len() >= 2 && text.starts_with('"') && text.ends_with('"')
}

/// A value to show: its text, or its quoted form when it is none. Text that looks quoted is quoted too, so that
/// `bytes` can tell the two apart.
fn shown(quoted_text: &str) -> String {
    let bytes = unquoted(quoted_text);
    match String::from_utf8(bytes) {
        Ok(text) if !looks_quoted(&text) && !text.chars().any(|c| (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || c == '\u{7f}') => text,
        Ok(text) => quoted(text.as_bytes()),
        Err(e) => quoted(e.as_bytes()),
    }
}

/// The bytes of a value that was shown.
pub fn bytes(shown: &str) -> Vec<u8> {
    if looks_quoted(shown) { unquoted(&shown[1..shown.len() - 1]) } else { shown.as_bytes().to_vec() }
}

#[derive(Debug)]
pub enum Reply {
    Error(String),
    Value(Value),
    /// Some answers (INFO) are plain text.
    Text(String),
}

fn decoded(v: Value) -> Value {
    match v {
        Value::String(s) => shown(&s).into(),
        Value::Array(a) => a.into_iter().map(decoded).collect(),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (shown(&k), decoded(v))).collect()),
        v => v,
    }
}

/// The client escapes a quote in a value, and then only the backslash of it again for JSON: `\\"`, which ends the
/// text too early. This puts the missing backslash there.
fn mended(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut rest, mut inside) = (text, false);
    while let Some(c) = rest.chars().next() {
        let n = match (inside, rest.as_bytes()) {
            (true, [b'\\', b'\\', b'"', ..]) => {
                out.push_str("\\\\\\\"");
                rest = &rest[3..];
                continue;
            }
            (true, [b'\\', b'\\', b'\\', ..]) => 4,
            (true, [b'\\', ..]) => 2,
            _ => {
                inside ^= c == '"';
                c.len_utf8()
            }
        };
        // Broken text may end in the middle; a JSON reader says so then.
        let part = rest.get(..n).unwrap_or(rest);
        out.push_str(part);
        rest = &rest[part.len()..];
    }
    out
}

pub fn reply(stdout: &str) -> Reply {
    let text = stdout.strip_suffix('\n').unwrap_or(stdout);
    if let Some(e) = text.strip_prefix("error:") {
        return Reply::Error(serde_json::from_str::<String>(&mended(e)).map_or_else(|_| e.to_owned(), |e| shown(&e)));
    }
    exact(&mended(text)).map_or_else(|_| Reply::Text(text.into()), |v| Reply::Value(decoded(v)))
}

fn list(stdout: &str) -> anyhow::Result<Vec<Value>> {
    match reply(stdout) {
        Reply::Error(e) => bail!(e),
        Reply::Value(Value::Array(a)) => Ok(a),
        other => bail!("Unexpected reply: {}", format!("{other:?}").chars().take(200).collect::<String>()),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn whole(v: &Value) -> i64 {
    super::number(v).unwrap_or_default()
}

pub fn read_scan(stdout: &str) -> anyhow::Result<Value> {
    let all = list(stdout)?;
    let keys: Vec<Value> =
        all.get(1).and_then(Value::as_array).into_iter().flatten().map(|k| json!({ "key": k[0], "type": k[1], "ttl": whole(&k[2]), "size": whole(&k[3]) })).collect();
    Ok(json!({ "cursor": all.first().map(text), "keys": keys }))
}

#[derive(Debug, Serialize)]
pub struct Key {
    key: String,
    r#type: String,
    /// Milliseconds; -1 stays, -2 is gone.
    ttl: i64,
    size: i64,
    /// Where the next page starts; "0" is the end.
    next: String,
    /// text: [value]; hash: [field, value]; list: [place, value]; set: [member]; zset: [member, score]; stream: [id,
    /// fields].
    entries: Vec<Vec<String>>,
    truncated: bool,
}

pub fn read_key(stdout: &str, key: &str) -> anyhow::Result<Key> {
    let all = list(stdout)?;
    let [kind, ttl, size, next, data] = all.as_slice() else { return Err(anyhow!("Unexpected reply.")) };
    let (kind, size, next) = (text(kind), whole(size), text(next));
    let items = data.as_array().cloned().unwrap_or_else(|| vec![data.clone()]);
    let entries = match kind.as_str() {
        "string" => vec![vec![text(data)]],
        "hash" | "zset" => items.chunks(2).map(|p| p.iter().map(text).collect()).collect(),
        "stream" => items
            .chunks(2)
            .map(|p| {
                let parts = p.get(1).and_then(Value::as_array).cloned().unwrap_or_default();
                let fields: Map<String, Value> = parts.chunks(2).map(|f| (text(&f[0]), json!(f.get(1).map(text).unwrap_or_default()))).collect();
                vec![text(&p[0]), Value::Object(fields).to_string()]
            })
            .collect(),
        "list" => {
            let start = next.parse::<i64>().unwrap_or_default() - PAGE as i64;
            items.iter().zip(start..).map(|(v, i)| vec![i.to_string(), text(v)]).collect()
        }
        _ => items.iter().map(|v| vec![text(v)]).collect(),
    };
    let is_text = kind == "string";
    Ok(Key { key: key.into(), ttl: whole(ttl), size, next: if is_text { "0".into() } else { next }, entries, truncated: is_text && size > MOST_TEXT, r#type: kind })
}

/// The databases that have keys; the first one always.
pub fn read_keyspace(stdout: &str) -> Value {
    static COUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"db(\d+):keys=(\d+)").expect("the pattern is valid"));
    let mut found = BTreeMap::from([(0_u32, 0_i64)]);
    for m in COUNT.captures_iter(stdout) {
        found.insert(m[1].parse().unwrap_or_default(), m[2].parse().unwrap_or_default());
    }
    found.into_iter().map(|(n, keys)| json!({ "name": n.to_string(), "size": keys })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_in_values() {
        let value = |stdout: &str| match reply(stdout) {
            Reply::Value(v) => v,
            other => panic!("{other:?}"),
        };
        // As redis-cli 8 prints {"a": "x\"y\\"}, and the hash {f": v\}.
        assert_eq!(value(r#""{\\"a\\": \\"x\\\\\\"y\\\\\\\\\\"}""#), r#"{"a": "x\"y\\"}"#);
        assert_eq!(value(r#"{"f\\"":"v\\\\"}"#), json!({ "f\"": "v\\" }));
        assert!(matches!(reply(r#"error:"ERR a\\"b""#), Reply::Error(e) if e == "ERR a\"b"));
        // And as it would be right.
        assert_eq!(value(r#""a\\\"b""#), "a\"b");
    }
}
