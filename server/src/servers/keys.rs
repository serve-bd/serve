//! SSH keys: making and reading them, and the scripts that change who may sign in to a server.

use anyhow::{anyhow, bail};
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKey, decode_secret_key, ssh_key::LineEnding};

use crate::machine::sh;

/// The type of a key made of two, ML-DSA-44 and Ed25519. A login needs both, so it stays safe while one of them holds.
/// OpenSSH 10.6 knows it.
const QUANTUM_SAFE: &str = "ssh-mldsa44-ed25519";

pub struct Pair {
    pub private: String,
    /// The line to allow.
    pub public: String,
    pub fingerprint: String,
}

impl Pair {
    fn of(private: String, public: &PublicKey) -> anyhow::Result<Self> {
        Ok(Self { private, public: public.to_openssh()?.trim().to_owned(), fingerprint: public.fingerprint(HashAlg::Sha256).to_string() })
    }
}

pub fn make(comment: &str, quantum_safe: bool) -> anyhow::Result<Pair> {
    let kind = if quantum_safe { Algorithm::MlDsa44Ed25519 } else { Algorithm::Ed25519 };
    let mut key = PrivateKey::random(&mut russh::keys::key::safe_rng(), kind)?;
    key.set_comment(comment);
    Pair::of(key.to_openssh(LineEnding::LF)?.to_string(), key.public_key())
}

/// A private key that someone pasted.
pub fn read(text: &str, comment: &str) -> anyhow::Result<Pair> {
    let text = format!("{}\n", text.trim());
    if PublicKey::from_openssh(text.trim()).is_ok() {
        bail!("This is a public key. Paste the private key.");
    }
    let key = decode_secret_key(&text, None).map_err(|e| {
        let said = e.to_string().to_lowercase();
        if said.contains("encrypted") || said.contains("passphrase") || said.contains("password") {
            anyhow!("Keys protected by a passphrase are not supported. Remove the passphrase first.")
        } else {
            anyhow!("This is not a valid private key. Paste an OpenSSH or PEM private key.")
        }
    })?;
    let mut public = key.public_key().clone();
    public.set_comment(comment);
    Pair::of(text, &public)
}

pub fn is_quantum_safe(public: &str) -> bool {
    public.starts_with(&format!("{QUANTUM_SAFE} "))
}

/// A name as the comment of a key: one word that is safe in a line.
pub fn comment(name: &str) -> String {
    let safe: String = name.trim().chars().map(|c| if c.is_ascii_alphanumeric() || "_.@+-".contains(c) { c } else { ' ' }).collect();
    let word = safe.split_whitespace().collect::<Vec<_>>().join("-");
    let word = word.trim_matches('-');
    if word.is_empty() { "key".into() } else { word.into() }
}

/* ~/.ssh/authorized_keys */

/// "<type> <base64>": what a key is known by there.
fn known_by(public: &str) -> String {
    public.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
}

const FILE: &str = r#"f="$HOME/.ssh/authorized_keys"; if [ -L "$f" ]; then f=$(readlink -f "$f"); fi"#;

/// Allows the new key, with the limits (from="…" and such) of the old one's line.
pub fn allow(old: &str, new: &str) -> String {
    let (old, mark) = (sh(&known_by(old)), sh(&known_by(new)));
    format!(
        r#"set -eu
umask 077
mkdir -p "$HOME/.ssh"
{FILE}
touch "$f"
if grep -qF {mark} "$f"; then exit 0; fi
opts=$(awk -v k={old} '!/^[ \t]*#/ {{ i = index($0, k); if (i) {{ print substr($0, 1, i - 1); exit }} }}' "$f")
if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then echo >> "$f"; fi
printf '%s%s\n' "$opts" {} >> "$f""#,
        sh(new.trim())
    )
}

/// Takes a key away. `keep`: only while that one is there, so that nobody is locked out.
pub fn forbid(key: &str, keep: Option<&str>) -> String {
    let has = |file: &str| keep.map_or_else(|| "true".into(), |k| format!("grep -qF {} \"{file}\"", sh(&known_by(k))));
    let mark = sh(&known_by(key));
    // Written beside it and moved over: a full disk leaves no half of a file.
    format!(
        r#"set -eu
{FILE}
[ -f "$f" ] || exit 0
grep -qF {mark} "$f" || exit 0
{}
t="$f.serve-$$"
trap 'rm -f "$t"' EXIT
cp -p "$f" "$t"
{{ grep -vF {mark} "$f" || [ $? -eq 1 ]; }} > "$t"
{}
mv "$t" "$f""#,
        has("$f"),
        has("$t")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn made_and_read() {
        for quantum in [false, true] {
            let made = make("my-key", quantum).unwrap();
            let read = read(&format!("  {}\n\n", made.private), "other").unwrap();
            assert_eq!((read.fingerprint.as_str(), is_quantum_safe(&made.public)), (made.fingerprint.as_str(), quantum));
            assert!(made.public.ends_with(" my-key") && read.public.ends_with(" other") && made.fingerprint.starts_with("SHA256:"));
        }
        let made = make("a", false).unwrap();
        let said = |text: &str| read(text, "x").err().map(|e| e.to_string()).unwrap_or_default();
        assert!(said("nope").contains("not a valid private key") && said(&made.public).contains("public key"));
        // ssh-keygen -t ed25519 -N secret
        let locked = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABBm\n-----END OPENSSH PRIVATE KEY-----";
        assert!(!said(locked).is_empty());
        assert_eq!((comment(" My server! (1) "), comment("é")), ("My-server-1".into(), "key".into()));
    }

    #[test]
    fn allowed_keys() {
        let home = std::env::temp_dir().join(crate::common::ids::new_id());
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let file = home.join(".ssh/authorized_keys");
        let run = |script: &str| std::process::Command::new("sh").arg("-c").arg(script).env("HOME", &home).status().unwrap().success();
        std::fs::write(&file, "# from=\"x\" ssh-ed25519 OLD\nfrom=\"10.0.0.1\" ssh-ed25519 OLD me\nssh-rsa OTHER you").unwrap();
        assert!(run(&allow("ssh-ed25519 OLD", "ssh-ed25519 NEW serve")) && run(&allow("ssh-ed25519 OLD", "ssh-ed25519 NEW serve")));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.ends_with("ssh-rsa OTHER you\nfrom=\"10.0.0.1\" ssh-ed25519 NEW serve\n") && text.matches("NEW").count() == 1, "{text}");
        // Not while the other is missing.
        assert!(!run(&forbid("ssh-ed25519 OLD", Some("ssh-ed25519 GONE"))) && std::fs::read_to_string(&file).unwrap() == text);
        assert!(run(&forbid("ssh-ed25519 OLD", Some("ssh-ed25519 NEW"))));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "ssh-rsa OTHER you\nfrom=\"10.0.0.1\" ssh-ed25519 NEW serve\n");
        std::fs::remove_dir_all(home).unwrap();
    }
}
