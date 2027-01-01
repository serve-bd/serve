//! .env files, read and written.

use std::collections::BTreeMap;

use anyhow::bail;

use crate::errors::Result;

pub fn is_key(k: &str) -> bool {
    k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// KEY=value lines, with comments, `export `, '…' as it is, "…" with \n, \t, \" and \\, and quoted text of several lines.
pub fn parse(text: &str) -> Result<Vec<(String, String)>> {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let mut all = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (at, line) = (i, lines[i].trim());
        i += 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, rest)) = line.strip_prefix("export ").unwrap_or(line).split_once('=').map(|(k, v)| (k.trim(), v.trim_start_matches([' ', '\t']))).filter(|(k, _)| is_key(k))
        else {
            bail!("line {} is not KEY=value: \"{}\"", at + 1, lines[at]);
        };
        let value = match rest.chars().next().filter(|c| matches!(c, '"' | '\'')) {
            Some(quote) => {
                let mut body = rest[1..].to_owned();
                let end = loop {
                    if let Some(end) = closing(&body, quote) {
                        break end;
                    }
                    if i >= lines.len() {
                        bail!("line {}: the quote is never closed", at + 1);
                    }
                    body += "\n";
                    body += lines[i];
                    i += 1;
                };
                if quote == '"' { unescape(&body[..end]) } else { body[..end].to_owned() }
            }
            None => rest.split_once(" #").map_or(rest, |(v, _)| v).trim().to_owned(),
        };
        all.push((key.to_owned(), value));
    }
    Ok(all)
}

fn closing(s: &str, quote: char) -> Option<usize> {
    let mut is_escaped = false;
    s.char_indices().find_map(|(i, c)| {
        if is_escaped {
            is_escaped = false;
        } else if quote == '"' && c == '\\' {
            is_escaped = true;
        } else if c == quote {
            return Some(i);
        }
        None
    })
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some(other) => other,
                None => '\\',
            },
            c => c,
        });
    }
    out
}

/// A value as `parse` reads it back.
pub fn quote(v: &str) -> String {
    if v.chars().all(|c| c.is_ascii_alphanumeric() || "_./:@%+,=-".contains(c)) {
        v.to_owned()
    } else if !v.contains(['\'', '\n', '\r']) {
        format!("'{v}'")
    } else {
        format!("\"{}\"", v.replace('\\', r"\\").replace('"', "\\\"").replace('\n', r"\n").replace('\r', r"\r"))
    }
}

pub fn format(vars: &BTreeMap<String, String>) -> String {
    vars.iter().map(|(k, v)| format!("{k}={}\n", quote(v))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_kind_of_line() {
        let text = "# note\nexport A=1 # one\r\nB='as $is\\n'\nC=\"two\\nlines \\\"x\\\"\"\nD=\"over\nlines\"\n\nE=\nF = a=b\n";
        let all = parse(text).unwrap();
        let want = [("A", "1"), ("B", "as $is\\n"), ("C", "two\nlines \"x\""), ("D", "over\nlines"), ("E", ""), ("F", "a=b")];
        assert_eq!(all, want.map(|(k, v)| (k.to_owned(), v.to_owned())));
        assert!(parse("A=1\nnonsense").unwrap_err().to_string().starts_with("line 2 is not KEY=value"));
        assert!(parse("1A=1").is_err() && parse("A='open").is_err());
    }

    #[test]
    fn writes_what_it_reads_back() {
        let vars: BTreeMap<String, String> =
            [("A", "plain-1.2"), ("B", "two words"), ("C", "it's \"both\" \\ and\nlines\r"), ("D", ""), ("E", "a#b $x")].map(|(k, v)| (k.into(), v.into())).into();
        assert_eq!(parse(&format(&vars)).unwrap().into_iter().collect::<BTreeMap<_, _>>(), vars);
    }
}
