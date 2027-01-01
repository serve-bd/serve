//! Splitting SQL, and reading what the clients print.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::{Cell, Dialect};

fn is_word(c: Option<&char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$') || *c >= '\u{80}')
}

/// The statements of a text: at semicolons outside texts, quoted names, dollar quotes and comments. In PostgreSQL
/// only E'' takes a backslash; in MySQL every text does.
pub fn split_statements(sql: &str, d: Dialect) -> Vec<String> {
    let s: Vec<char> = sql.chars().collect();
    let postgres = d == Dialect::Postgres;
    let at = |i: usize| s.get(i).copied();
    let (mut out, mut start, mut content, mut i) = (Vec::new(), 0, false, 0);
    let text = |a: usize, b: usize| s[a..b].iter().collect::<String>().trim().to_owned();
    // The place after a quoted part that starts at `i`.
    let quoted = |mut i: usize, close: char, backslash: bool| {
        i += 1;
        while i < s.len() {
            if backslash && s[i] == '\\' {
                i += 2;
            } else if s[i] == close {
                if at(i + 1) != Some(close) {
                    return i + 1;
                }
                i += 2;
            } else {
                i += 1;
            }
        }
        i.min(s.len())
    };
    let line_end = |mut i: usize| {
        while i < s.len() && s[i] != '\n' {
            i += 1;
        }
        i
    };
    while i < s.len() {
        let (c, next) = (s[i], at(i + 1));
        match c {
            '-' if next == Some('-') && (postgres || at(i + 2).is_none_or(|c| c.is_whitespace() || c < ' ')) => i = line_end(i),
            '#' if !postgres => i = line_end(i),
            '/' if next == Some('*') => {
                // Comments inside comments: only in PostgreSQL.
                let mut depth = 1;
                i += 2;
                while i < s.len() && depth > 0 {
                    match (s[i], at(i + 1)) {
                        ('*', Some('/')) => (depth, i) = (depth - 1, i + 2),
                        ('/', Some('*')) if postgres => (depth, i) = (depth + 1, i + 2),
                        _ => i += 1,
                    }
                }
            }
            '\'' => {
                content = true;
                let before = i.checked_sub(1).and_then(at);
                let escapes = !postgres || (matches!(before, Some('e' | 'E')) && !is_word(i.checked_sub(2).and_then(|i| s.get(i))));
                i = quoted(i, '\'', escapes);
            }
            '"' => {
                content = true;
                i = quoted(i, '"', !postgres);
            }
            '`' if !postgres => {
                content = true;
                i = quoted(i, '`', false);
            }
            '$' if postgres && !is_word(i.checked_sub(1).and_then(|i| s.get(i))) => {
                content = true;
                // $$ or $name$.
                let mut end = i + 1;
                while at(end).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c >= '\u{80}') {
                    end += 1;
                }
                let is_tag = at(end) == Some('$') && !at(i + 1).is_some_and(|c| c.is_ascii_digit());
                if is_tag {
                    let tag = &s[i..=end];
                    let found = (end + 1..s.len()).find(|&j| s[j..].starts_with(tag));
                    i = found.map_or(s.len(), |j| j + tag.len());
                } else {
                    i += 1;
                }
            }
            ';' => {
                if content {
                    out.push(text(start, i));
                }
                (start, content) = (i + 1, false);
                i += 1;
            }
            c => {
                content |= !c.is_whitespace();
                i += 1;
            }
        }
    }
    if content {
        out.push(text(start, s.len()));
    }
    out
}

/// A statement from its first word on.
pub fn without_comments(statement: &str) -> &str {
    let mut s = statement;
    loop {
        let mut next = s.trim_start();
        if next.starts_with("--") {
            next = next.split_once('\n').map_or("", |(_, rest)| rest);
        }
        if next.starts_with("/*")
            && let Some(end) = next[2..].find("*/")
        {
            next = &next[end + 4..];
        }
        if next == s {
            return s;
        }
        s = next;
    }
}

/// CSV as psql prints it. An empty line is a row with one empty value, which a reader for CSV files would leave
/// out. False: the last record was cut off, and is not among them.
pub fn csv(text: &str, null: &str) -> (Vec<Vec<Cell>>, bool) {
    let (mut records, mut record): (Vec<Vec<Cell>>, Vec<Cell>) = (Vec::new(), Vec::new());
    let mut field = String::new();
    let mut was_quoted = false;
    let mut chars = text.chars().peekable();
    let end = |field: &mut String, was_quoted: &mut bool| {
        let value = std::mem::take(field);
        let is_null = !std::mem::take(was_quoted) && value == null;
        (!is_null).then_some(value)
    };
    while let Some(c) = chars.next() {
        match c {
            '"' if field.is_empty() && !was_quoted => {
                was_quoted = true;
                loop {
                    match chars.next() {
                        None => return (records, false),
                        Some('"') if chars.peek() == Some(&'"') => {
                            chars.next();
                            field.push('"');
                        }
                        Some('"') => break,
                        Some(c) => field.push(c),
                    }
                }
            }
            ',' => record.push(end(&mut field, &mut was_quoted)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                record.push(end(&mut field, &mut was_quoted));
                records.push(std::mem::take(&mut record));
            }
            c => field.push(c),
        }
    }
    let whole = field.is_empty() && !was_quoted && record.is_empty();
    (records, whole)
}

/// The result of one statement in the XML of mysql's client.
pub struct Set {
    pub statement: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
}

fn plain(text: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&(#x[0-9a-fA-F]+|#\d+|[a-z]+);").expect("the pattern is valid"));
    ENTITY
        .replace_all(text, |c: &regex::Captures<'_>| {
            let code = c[1].strip_prefix("#x").map(|h| u32::from_str_radix(h, 16).ok()).or_else(|| c[1].strip_prefix('#').map(|d| d.parse().ok())).flatten();
            match (&c[1], code.and_then(char::from_u32)) {
                (_, Some(c)) => c.to_string(),
                ("lt", _) => "<".into(),
                ("gt", _) => ">".into(),
                ("amp", _) => "&".into(),
                ("quot", _) => "\"".into(),
                ("apos", _) => "'".into(),
                _ => c[0].to_owned(),
            }
        })
        .into_owned()
}

/// The result sets, row by row. Output that was cut gives the rows before: a reader for XML would refuse it.
pub fn xml(text: &str) -> Vec<Set> {
    static SET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)<resultset statement="([^"]*)"[^>]*>(.*?)(?:</resultset>|\z)"#).expect("the pattern is valid"));
    static ROW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<row>(.*?)</row>").expect("the pattern is valid"));
    static FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)<field name="([^"]*)"(?: xsi:nil="true" />|>(.*?)</field>)"#).expect("the pattern is valid"));
    SET.captures_iter(text)
        .map(|m| {
            let mut set = Set { statement: plain(&m[1]).trim().to_owned(), columns: Vec::new(), rows: Vec::new() };
            for row in ROW.captures_iter(&m[2]) {
                let fields: Vec<(String, Cell)> = FIELD.captures_iter(&row[1]).map(|f| (plain(&f[1]), f.get(2).map(|v| plain(v.as_str())))).collect();
                if set.columns.is_empty() {
                    set.columns = fields.iter().map(|(n, _)| n.clone()).collect();
                }
                set.rows.push(fields.into_iter().map(|(_, v)| v).collect());
            }
            set
        })
        .collect()
}

/// JSON with whole numbers that a browser would round as their digits.
pub fn exact(text: &str) -> serde_json::Result<Value> {
    fn safe(v: &mut Value) {
        match v {
            Value::Number(n) => {
                let big = n.as_i64().is_some_and(|n| n.unsigned_abs() > (1 << 53) - 1) || (n.is_u64() && n.as_i64().is_none());
                if big {
                    *v = Value::String(n.to_string());
                }
            }
            Value::Array(a) => a.iter_mut().for_each(safe),
            Value::Object(o) => o.values_mut().for_each(safe),
            _ => {}
        }
    }
    let mut v = serde_json::from_str(text)?;
    safe(&mut v);
    Ok(v)
}

/// A value as a cell: texts as they are, all else as JSON.
pub fn cell(v: &Value) -> Cell {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        // A browser writes 1 for 1.0.
        Value::Number(n) => Some(n.as_f64().filter(|f| !n.is_i64() && !n.is_u64() && f.fract() == 0.0 && f.abs() < 1e15).map_or_else(|| n.to_string(), |f| format!("{f:.0}"))),
        v => Some(v.to_string()),
    }
}
