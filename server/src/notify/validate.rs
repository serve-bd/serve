//! A channel's settings as typed, checked.

use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use super::{
    payloads::{Config, headers, list},
    provider,
};
use crate::actions::is_email;

fn matches(value: &str, pattern: &str) -> bool {
    Regex::new(pattern).is_ok_and(|p| p.is_match(value))
}

fn check_url(value: &str, label: &str, https_only: bool) -> Result<(), String> {
    let url = Url::parse(value).map_err(|_| format!("{label} is not a valid URL."))?;
    if url.scheme() != "https" && (https_only || url.scheme() != "http") {
        return Err(format!("{label} must start with https://{}.", if https_only { "" } else { " or http://" }));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{label} must not contain a user name or password."));
    }
    Ok(())
}

/// The settings to save. `stored`: the saved ones. A secret left empty keeps the saved one, but only
/// while the address is the same, or it would be sent to the new one.
pub fn checked_config(kind: &str, input: &Config, stored: &Config) -> Result<Config, String> {
    let provider = provider(kind).ok_or("Unknown channel type.")?;
    let text = |from: &Config, key: &str| from.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    let address = |from: &Config, key: &str| text(from, key).trim_end_matches('/').to_lowercase();
    let same_target = provider.fields.iter().filter(|f| f.url && !f.secret).all(|f| address(input, &f.key) == address(stored, &f.key));
    let mut out = Config::new();
    for f in &provider.fields {
        let mut value = text(input, &f.key);
        let saved = text(stored, &f.key);
        if value.is_empty() && f.secret && !saved.is_empty() {
            if !same_target {
                return Err(format!("Enter {} again: the address changed.", f.label));
            }
            value = saved;
        }
        if value.is_empty() && f.select {
            value = f.options.first().cloned().unwrap_or_default();
        }
        if value.is_empty() {
            if f.optional {
                continue;
            }
            return Err(format!("Fill in {}.", f.label));
        }
        if f.select && !f.options.contains(&value) {
            return Err(format!("Choose a valid {}.", f.label));
        }
        if value.encode_utf16().count() > 4000 {
            return Err(format!("{} is too long.", f.label));
        }
        out.insert(f.key.clone(), json!(value));
    }
    let c = |key: &str| text(&out, key);
    let good = |key: &str, pattern: &str, message: &str| if matches(&c(key), pattern) { Ok(()) } else { Err(message.to_owned()) };
    match kind {
        "slack" | "discord" | "teams" | "googlechat" => check_url(&c("webhookUrl"), "Webhook URL", true)?,
        "mattermost" | "rocketchat" => check_url(&c("webhookUrl"), "Webhook URL", false)?,
        "telegram" => {
            good("botToken", r"^\d+:[A-Za-z0-9_-]{20,}$", "The bot token looks like 123456:ABC-DEF…, from @BotFather.")?;
            good("chatId", r"^(-?\d+|@[A-Za-z][A-Za-z0-9_]{3,})$", "The chat ID is a number like -1001234567890, or @channelname.")?;
            good("threadId", r"^\d*$", "The topic ID is a number.")?;
            let topics = c("threadMap");
            if topics.split([',', '\n']).map(str::trim).any(|p| !p.is_empty() && !matches(p, r"^[a-z.]+\s*=\s*\d+$")) {
                return Err("Topics by event: use event=topic pairs, like deploy=12, backup=15.".into());
            }
        }
        "matrix" => {
            check_url(&c("homeserver"), "Homeserver URL", false)?;
            good("roomId", r"^[!#][^:]+:.+$", "The room ID looks like !abcdef:matrix.org.")?;
        }
        "ntfy" => {
            if !c("server").is_empty() {
                check_url(&c("server"), "Server", false)?;
            }
            good("topic", r"^[-_A-Za-z0-9]{1,64}$", "The topic uses letters, numbers, - and _ (up to 64).")?;
        }
        "gotify" => check_url(&c("server"), "Server", false)?,
        "pushover" => {
            for key in ["token", "user"] {
                good(key, r"^[A-Za-z0-9]{30}$", "Pushover tokens and user keys are 30 letters and numbers.")?;
            }
        }
        "pagerduty" => good("routingKey", r"^[A-Za-z0-9]{32}$", "The integration key has 32 letters and numbers.")?,
        "twilio" => {
            good("accountSid", r"^AC[0-9a-fA-F]{32}$", "The Account SID starts with AC and has 34 characters.")?;
            good("from", r"^(\+[1-9]\d{6,14}|MG[0-9a-fA-F]{32}|[A-Za-z0-9 ]{1,11})$", "From is a phone number like +15017122661, a Messaging Service SID or a sender name.")?;
            let to = list(&c("to"), 11);
            if to.is_empty() || to.len() > 10 || to.iter().any(|n| !matches(n, r"^\+[1-9]\d{6,14}$")) {
                return Err("Enter up to 10 phone numbers like +15558675310.".into());
            }
            out.insert("to".into(), json!(to.join(", ")));
        }
        "email" => {
            let to = list(&c("to").to_lowercase(), 21);
            if to.is_empty() || to.len() > 20 || to.iter().any(|a| !is_email(a)) {
                return Err("Enter up to 20 email addresses, separated by commas.".into());
            }
            out.insert("to".into(), json!(to.join(", ")));
        }
        "webhook" => {
            check_url(&c("url"), "URL", false)?;
            headers(&c("headers"))?;
        }
        _ => {}
    }
    Ok(out)
}

pub fn is_timezone(name: &str) -> bool {
    name.parse::<chrono_tz::Tz>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(v: Value) -> Config {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn a_saved_secret_never_goes_to_a_new_address() {
        let stored = config(json!({ "server": "https://a.test", "token": "secret" }));
        let same = checked_config("gotify", &config(json!({ "server": "https://A.test/", "token": "" })), &stored).unwrap();
        assert_eq!(same["token"], "secret");
        assert!(checked_config("gotify", &config(json!({ "server": "https://b.test", "token": "" })), &stored).unwrap_err().contains("again"));
    }

    #[test]
    fn settings_are_checked() {
        let none = Config::new();
        let ok = |kind: &str, v: Value| checked_config(kind, &config(v), &none);
        assert!(ok("slack", json!({ "webhookUrl": "http://hooks.slack.com/x" })).is_err());
        assert!(ok("slack", json!({ "webhookUrl": "https://u:p@hooks.slack.com/x" })).is_err());
        assert_eq!(ok("email", json!({ "to": "A@b.co; c@d.co" })).unwrap()["to"], "a@b.co, c@d.co");
        assert_eq!(ok("webhook", json!({ "url": "http://a.test" })).unwrap()["method"], "POST");
        for headers in ["Host: x", "nope", "a b: c"] {
            assert!(ok("webhook", json!({ "url": "http://a.test", "headers": headers })).is_err(), "{headers}");
        }
        assert!(ok("smoke", json!({})).is_err() && ok("telegram", json!({ "botToken": "1:a", "chatId": "1" })).is_err());
    }
}
