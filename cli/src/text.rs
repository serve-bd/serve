//! Text from a server on its way to a terminal: a log must not move the cursor, clear the screen or name the window.

/// The longest line that is shown whole.
const MOST_LINE: usize = 16 * 1024;

/// Cleans text that comes in parts. Codes of colours stay when `color` is set.
#[derive(Default)]
pub struct Cleaner {
    pub color: bool,
    length: usize,
    is_cut: bool,
}

impl Cleaner {
    pub fn new(color: bool) -> Self {
        Self { color, ..Self::default() }
    }

    pub fn clean(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            if c == '\x1b' {
                let (size, is_color) = code(rest);
                if is_color && self.color && !self.is_cut {
                    out.push_str(&rest[..size]);
                }
                rest = &rest[size..];
                continue;
            }
            rest = &rest[c.len_utf8()..];
            if c == '\n' {
                out.push(c);
                (self.length, self.is_cut) = (0, false);
            } else if self.is_cut || (c.is_control() && c != '\t') {
            } else if self.length >= MOST_LINE {
                out.push_str(" … (line cut)");
                self.is_cut = true;
            } else {
                out.push(c);
                self.length += c.len_utf8();
            }
        }
        out
    }
}

/// How long the escape code at the start of a text is, and whether it is only a colour.
fn code(text: &str) -> (usize, bool) {
    let b = text.as_bytes();
    match b.get(1) {
        None => (b.len(), false),
        Some(b'[') => {
            let inside = b[2..].iter().take_while(|c| (0x20..=0x3f).contains(*c)).count();
            let Some(last) = b.get(2 + inside) else { return (b.len(), false) };
            // The last one may be the start of a longer character.
            let size = if last.is_ascii() { 3 + inside } else { 2 + inside };
            (size, *last == b'm' && b[2..2 + inside].iter().all(|c| c.is_ascii_digit() || *c == b';'))
        }
        // A title and the like, until BEL or ESC \.
        Some(b']' | b'P' | b'_' | b'^') => {
            let end = (2..b.len()).find_map(|i| match b[i] {
                7 => Some(i + 1),
                0x1b if b.get(i + 1) == Some(&b'\\') => Some(i + 2),
                _ => None,
            });
            (end.unwrap_or(b.len()), false)
        }
        Some(c) => (if c.is_ascii() { 2 } else { 1 }, false),
    }
}

/// One line, without its end.
pub fn clean_line(text: &str, color: bool) -> String {
    Cleaner::new(color).clean(text.trim_end_matches(['\r', '\n']))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default()
}

/// A word for a command that can be copied.
pub fn quoted(s: &str) -> String {
    if s.contains([' ', '\t', '\'', '"']) { format!("'{}'", s.replace('\'', r"'\''")) } else { s.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_out_what_moves_the_cursor() {
        let cases = [
            ("hello\tworld", "hello\tworld", "hello\tworld"),
            ("\x1b[31mred\x1b[0m", "\x1b[31mred\x1b[0m", "red"),
            ("a\x1b[2Jb\x1b[Hc", "abc", "abc"),
            ("x\x1b]0;evil title\x07y", "xy", "xy"),
            ("x\x1b]8;;http://e\x1b\\link\x1b]8;;\x1b\\", "xlink", "xlink"),
            ("bell\x07 back\x08 del\x7f", "bell back del", "bell back del"),
            ("cr\rover", "crover", "crover"),
            ("end\x1b", "end", "end"),
            ("\x1b[3é", "é", "é"),
        ];
        for (text, color, plain) in cases {
            assert_eq!(clean_line(text, true), color);
            assert_eq!(clean_line(text, false), plain);
        }
    }

    #[test]
    fn cuts_a_long_line_and_goes_on_after_it() {
        let long = clean_line(&"a".repeat(MOST_LINE + 100), false);
        assert!(long.len() < MOST_LINE + 20 && long.ends_with("(line cut)"));
        let mut c = Cleaner::default();
        let all = c.clean(&"b".repeat(MOST_LINE)) + &c.clean("bbb\nnext\n");
        assert!(all.ends_with("(line cut)\nnext\n"));
    }

    #[test]
    fn quotes_for_a_shell() {
        assert_eq!((quoted("shop"), quoted("my shop"), quoted("it's")), ("shop".into(), "'my shop'".into(), r"'it'\''s'".into()));
    }
}
