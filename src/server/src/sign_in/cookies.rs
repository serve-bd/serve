//! better-auth's cookies: `better-auth.<name>`, with `__Secure-` in front over HTTPS; signed ones hold
//! `<value>.<base64 HMAC-SHA256>`, percent-encoded.

use axum::http::{HeaderMap, HeaderValue, header};
use base64::{Engine, engine::general_purpose::STANDARD};
use cookie::{Cookie, SameSite, time::Duration};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::{
    access::session::{is_https, open},
    variables::vars::encoded,
};

pub const SESSION: &str = "session_token";
/// Node's copy of the session, for a minute. Not read here; only removed.
pub const SESSION_COPY: &str = "session_data";
/// The session ends with the browser.
pub const SHORT: &str = "dont_remember";

/// The cookies of a request, and those the answer sets.
#[derive(Debug, Clone)]
pub struct Jar {
    secure: bool,
    secret: String,
    sent: Vec<(String, String)>,
    set: Vec<Cookie<'static>>,
}

impl Jar {
    pub fn new(headers: &HeaderMap, secret: &str) -> Self {
        let sent = headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| Cookie::split_parse(v.to_owned()).filter_map(Result::ok));
        Self { secure: is_https(headers), secret: secret.into(), sent: sent.map(|c| (c.name().to_owned(), c.value().to_owned())).collect(), set: Vec::new() }
    }

    fn name(&self, name: &str) -> String {
        format!("{}better-auth.{name}", if self.secure { "__Secure-" } else { "" })
    }

    /// A signed cookie's value; None when it is missing or not ours.
    pub fn get(&self, name: &str) -> Option<String> {
        let full = self.name(name);
        let (_, raw) = self.sent.iter().find(|(n, _)| *n == full)?;
        open(raw, &self.secret)
    }

    /// Node keeps a copy of the session for a minute: gone, so a change counts at once.
    pub fn forget_copy(&mut self) {
        self.remove(SESSION_COPY);
    }

    fn put(&mut self, name: String, value: String, max_age: Option<i64>) {
        self.set.retain(|c| c.name() != name);
        let mut cookie = Cookie::build((name, value)).path("/").http_only(true).same_site(SameSite::Lax).secure(self.secure);
        if let Some(seconds) = max_age {
            cookie = cookie.max_age(Duration::seconds(seconds));
        }
        self.set.push(cookie.build());
    }

    /// Sets a signed cookie. Without `max_age` it goes when the browser closes.
    pub fn sign(&mut self, name: &str, value: &str, max_age: Option<i64>) {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.secret.as_bytes()).expect("a key of any length");
        mac.update(value.as_bytes());
        let signed = format!("{value}.{}", STANDARD.encode(mac.finalize().into_bytes()));
        self.put(self.name(name), encoded(&signed), max_age);
    }

    pub fn remove(&mut self, name: &str) {
        self.put(self.name(name), String::new(), Some(0));
    }

    /// The session's cookies, for a visitor who is signed out.
    pub fn sign_out(&mut self) {
        for name in [SESSION, SESSION_COPY, SHORT] {
            self.remove(name);
        }
    }

    pub fn write(&self, headers: &mut HeaderMap) {
        for cookie in &self.set {
            if let Ok(value) = HeaderValue::from_str(&cookie.to_string()) {
                headers.append(header::SET_COOKIE, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_what_it_signs() {
        let mut jar = Jar::new(&HeaderMap::new(), "test-secret");
        jar.sign("session_token", "abcDEF123", Some(60));
        jar.remove("two_factor");
        let mut out = HeaderMap::new();
        jar.write(&mut out);
        let set: Vec<&str> = out.get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap()).collect();
        // As better-call's signCookieValue makes it.
        assert!(set[0].starts_with("better-auth.session_token=abcDEF123.VCLIyb70rbweuP0Dk8rzUr64%2B5FR56lX0%2BaIHFz0Zj0%3D; "), "{}", set[0]);
        assert!(set[1].contains("better-auth.two_factor=; ") && set[1].contains("Max-Age=0"));
        let mut back = HeaderMap::new();
        back.insert(header::COOKIE, HeaderValue::from_str(set[0].split(';').next().unwrap()).unwrap());
        assert_eq!(Jar::new(&back, "test-secret").get("session_token").as_deref(), Some("abcDEF123"));
        assert_eq!(Jar::new(&back, "other").get("session_token"), None);
    }
}
