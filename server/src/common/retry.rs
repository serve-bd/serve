//! Trying again after trouble with the network that passes by itself

use std::{sync::LazyLock, time::Duration};

use futures_util::future::BoxFuture;
use regex::Regex;

/// Whether an error looks like that. A wrong branch, no access or a bad token does not get better.
pub fn passes(e: &anyhow::Error) -> bool {
    static TEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            // Two fetches of the same layers at a time: the one that ends first can take them away from the other ("lease").
            r"(?i)lease does not exist|content digest|server misbehaving|timed? ?out|did not answer|did not finish|reset by peer|broken pipe|unreachable|could not resolve host|temporary failure in name resolution|dns error|failed to connect|connection (was )?(reset|refused|closed)|early eof|rpc failed|unexpected disconnect|remote end hung up|requested url returned error: (5[0-9][0-9]|429)|\bhttp (5[0-9][0-9]|429)\b|server error|bad gateway|service unavailable|gateway time-?out",
        )
        .expect("the pattern is valid")
    });
    // A registry says no with a "server error" as well.
    static NO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("(?i)denied|unauthorized|forbidden|manifest unknown|no matching manifest|not found: not found").expect("the pattern is valid"));
    let text = format!("{e:#}");
    TEXT.is_match(&text) && !NO.is_match(&text)
}

/// Runs it, and again after each of these seconds while such trouble goes on. `what` names it in the log.
pub async fn retry<'a, T>(what: &str, waits: &[u64], say: &mut impl FnMut(String), mut run: impl FnMut() -> BoxFuture<'a, anyhow::Result<T>>) -> anyhow::Result<T> {
    let mut tries = 0;
    loop {
        let error = match run().await {
            Ok(done) => return Ok(done),
            Err(e) => e,
        };
        let Some(wait) = waits.get(tries).filter(|_| passes(&error)) else { return Err(error) };
        tries += 1;
        let why: String = format!("{error:#}").lines().next().unwrap_or_default().chars().take(160).collect();
        say(format!("{what} failed ({why}). Trying again in {wait}s (attempt {} of {}).", tries + 1, waits.len() + 1));
        tokio::time::sleep(Duration::from_secs(*wait)).await;
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;

    #[test]
    fn what_passes() {
        for text in [
            "fatal: unable to access: Could not resolve host: x",
            "GitHub: HTTP 502",
            "error: RPC failed; curl 56",
            "The server did not answer in time.",
            "(HTTP code 500) server error - dial tcp: lookup x on 127.0.0.53:53: server misbehaving",
            "(HTTP code 404) unexpected - lease does not exist: not found",
        ] {
            assert!(passes(&anyhow!(text)), "{text}");
        }
        for text in ["Remote branch x not found in upstream origin", "HTTP 404", "Authentication failed", "(HTTP code 500) server error - Head https://ghcr.io/v2/a/b: denied"] {
            assert!(!passes(&anyhow!(text)), "{text}");
        }
    }
}
