//! Random names, and the ones better-auth makes.

use rand::{Rng, distr::slice::Choose};
use unicode_normalization::UnicodeNormalization;

const LOWER: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const MIXED: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

pub fn random_of(alphabet: &[u8], length: usize) -> String {
    let letters = Choose::new(alphabet).expect("an alphabet has letters");
    rand::rng().sample_iter(letters).take(length).map(|b| char::from(*b)).collect()
}

/// The id of a new row.
pub fn new_id() -> String {
    random_of(LOWER, 16)
}

/// A secret nobody can guess: a session's token, a link in an email.
pub fn token(length: usize) -> String {
    random_of(MIXED, length)
}

/// Lower case and safe for Docker and DNS.
pub fn slugify(value: &str, max: usize) -> String {
    let mut out = String::new();
    for c in value.to_lowercase().nfkd() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let slug: String = out.trim_matches('-').chars().take(max).collect();
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "app".into() } else { slug.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(slugify("My Ünïque App!", 40), "my-u-ni-que-app");
        assert_eq!(slugify("abc def", 4), "abc");
        assert_eq!(slugify("✓", 40), "app");
        assert!(new_id().len() == 16 && token(32) != token(32));
    }
}
