//! Ignore files, read as git and Docker read them. The `ignore` crate knows neither the [:classes:] of git nor how a
//! .dockerignore brings things back, and a rule that is not kept can send a secret.

use regex::Regex;

/// One line of an ignore file.
pub struct Rule {
    /// The folder of the file, from the root of its rules. Empty: the root.
    base: String,
    brings_back: bool,
    only_dirs: bool,
    /// Of a .dockerignore: it also covers all that is below what it names.
    docker: bool,
    regex: Regex,
}

/// Reads an ignore file. The second list has the lines that are no pattern: they are said, and never dropped in silence.
pub fn parse(text: &str, base: &str, docker: bool, any_case: bool) -> (Vec<Rule>, Vec<String>) {
    let (mut rules, mut bad) = (Vec::new(), Vec::new());
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = if docker { line.trim() } else { without_end_spaces(line.trim_end_matches('\r')) };
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let brings_back = line.starts_with('!');
        let mut p = if brings_back || line.starts_with(r"\!") || line.starts_with(r"\#") { &line[1..] } else { line };
        if docker {
            p = p.strip_prefix("./").unwrap_or(p);
            p = p.strip_prefix('/').unwrap_or(p);
        }
        let only_dirs = p.ends_with('/');
        p = p.trim_end_matches('/');
        if p.is_empty() {
            continue;
        }
        let from_root = docker || p.contains('/');
        let glob = regex_of(p.strip_prefix('/').unwrap_or(p));
        let start = if from_root { "^" } else { "(^|/)" };
        match Regex::new(&format!("{}{start}{glob}$", if any_case { "(?i)" } else { "" })) {
            Ok(regex) => rules.push(Rule { base: base.into(), brings_back, only_dirs, docker, regex }),
            Err(_) => bad.push(line.to_owned()),
        }
    }
    (rules, bad)
}

/// Spaces at the end count only after a backslash.
fn without_end_spaces(mut s: &str) -> &str {
    while s.ends_with(' ') && !s.ends_with(r"\ ") {
        s = &s[..s.len() - 1];
    }
    s
}

fn regex_of(glob: &str) -> String {
    let c: Vec<char> = glob.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '*' if c.get(i + 1) == Some(&'*') => {
                let at_start = i == 0 || c[i - 1] == '/';
                // More than two are as two.
                while c.get(i + 1) == Some(&'*') {
                    i += 1;
                }
                if at_start && c.get(i + 1) == Some(&'/') {
                    // Any number of folders, also none.
                    out += "(?:.*/)?";
                    i += 1;
                } else if at_start && i + 1 == c.len() {
                    out += ".*";
                } else {
                    out += "[^/]*";
                }
            }
            '*' => out += "[^/]*",
            '?' => out += "[^/]",
            '[' => match class(&c, i) {
                Some((class, end)) => {
                    out += &class;
                    i = end;
                }
                None => out += r"\[",
            },
            '\\' => {
                i += 1;
                if let Some(next) = c.get(i) {
                    out += &regex::escape(&next.to_string());
                }
            }
            other => out += &regex::escape(&other.to_string()),
        }
        i += 1;
    }
    out
}

/// A class in brackets that starts at `i`, and where it ends. None: it does not end, so the bracket is only a bracket.
fn class(c: &[char], i: usize) -> Option<(String, usize)> {
    const KNOWN: [&str; 12] = ["alnum", "alpha", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space", "upper", "xdigit"];
    let mut out = "[".to_owned();
    let mut j = i + 1;
    if matches!(c.get(j), Some('!' | '^')) {
        out.push('^');
        j += 1;
    }
    let start = j;
    while j < c.len() {
        match c[j] {
            // A slash only ever fits a slash.
            ']' if j > start => return Some((format!("[{out}]&&[^/]]"), j)),
            '[' if c.get(j + 1) == Some(&':') => {
                let Some(size) = c[j + 2..].windows(2).position(|w| w == [':', ']']) else {
                    out += r"\[";
                    j += 1;
                    continue;
                };
                let name: String = c[j + 2..j + 2 + size].iter().collect();
                if !KNOWN.contains(&name.as_str()) {
                    // Git does not know it. An open bracket does not compile, so the line is reported.
                    return Some(("(".into(), j + size + 4));
                }
                out += &format!("[:{name}:]");
                j += size + 3;
            }
            '\\' if j + 1 < c.len() => {
                j += 1;
                out += &escaped(c[j]);
            }
            // Two of them would take one class out of another.
            '-' => out += if out.ends_with('-') { r"\-" } else { "-" },
            other => out += &escaped(other),
        }
        j += 1;
    }
    None
}

/// A character that means itself in a class.
fn escaped(c: char) -> String {
    if c.is_alphanumeric() || c == '_' || c.is_whitespace() { c.to_string() } else { format!("\\{c}") }
}

impl Rule {
    fn fits(&self, path: &str, is_dir: bool) -> bool {
        let inner = if self.base.is_empty() { Some(path) } else { path.strip_prefix(&self.base).and_then(|p| p.strip_prefix('/')) };
        let Some(inner) = inner else { return false };
        (self.regex.is_match(inner) && (!self.only_dirs || is_dir)) || (self.docker && inner.match_indices('/').any(|(i, _)| i > 0 && self.regex.is_match(&inner[..i])))
    }
}

/// Two gates: what git ignores, and what Docker ignores. A path has to pass both, so a `!` in a .dockerignore never brings
/// back what git keeps out.
#[derive(Default)]
pub struct Rules {
    /// The .gitignore files from the repository's root down, .git/info/exclude and the person's own file, or the
    /// .serveignore files in their place.
    pub git: Vec<Rule>,
    pub docker: Option<Vec<Rule>>,
    /// The folder, from the repository's root.
    pub prefix: String,
}

fn last(rules: &[Rule], path: &str, is_dir: bool) -> bool {
    rules.iter().rev().find(|r| r.fits(path, is_dir)).is_some_and(|r| !r.brings_back)
}

impl Rules {
    /// Whether git and Docker ignore a path.
    pub fn of(&self, path: &str, is_dir: bool) -> (bool, bool) {
        let full = if self.prefix.is_empty() { path.to_owned() } else { format!("{}/{path}", self.prefix) };
        (last(&self.git, &full, is_dir), self.docker.as_ref().is_some_and(|d| last(d, path, is_dir)))
    }

    /// Whether something in a folder that only Docker ignores may come back.
    pub fn can_bring_back(&self) -> bool {
        self.docker.iter().flatten().any(|r| r.brings_back)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_as_git_does() {
        let cases = [
            ("*.js", "a/b/c.js", false, true),
            ("/*.js", "a/c.js", false, false),
            ("a/**/z", "a/z", true, true),
            ("a/**/z", "a/b/c/z", true, true),
            ("**/foo", "x/y/foo", false, true),
            ("foo/**", "foo/bar/baz", false, true),
            ("doc/*.txt", "doc/x/y.txt", false, false),
            ("file[0-9].txt", "file7.txt", false, true),
            ("file[!0-9].txt", "file7.txt", false, false),
            ("?.md", "a.md", false, true),
            ("logs/", "logs", false, false),
            ("logs/", "logs", true, true),
            (r"\#hash", "#hash", false, true),
            (r"a\ ", "a ", false, true),
            ("a[", "a[", false, true),
            ("x[]a]", "x]", false, true),
            ("***/foo", "foo", false, true),
            ("a[^b]c", "a/c", false, false),
            ("a[b/]c", "a/c", false, false),
            ("k[[:digit:]_]", "k_", false, true),
            ("foo**bar", "fooxbar", false, true),
            ("foo**bar", "foo/x/bar", false, false),
            ("é*", "été", false, true),
        ];
        for (pattern, path, is_dir, want) in cases {
            let rules = Rules { git: parse(pattern, "", false, false).0, ..Rules::default() };
            assert_eq!(rules.of(path, is_dir).0, want, "{pattern} on {path}");
        }
    }
}
