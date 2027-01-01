//! The formats are those of the Node version of Serve: installs have values it wrote.

use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub fn sha256_hex(value: &str) -> String {
    sha256_hex_of(value.as_bytes())
}

pub fn sha256_hex_of(value: &[u8]) -> String {
    hex::encode(Sha256::digest(value))
}

/// Whether two texts are the same, in a time that does not tell how much of them is.
pub fn same(a: &str, b: &str) -> bool {
    subtle::ConstantTimeEq::ct_eq(a.as_bytes(), b.as_bytes()).into()
}

pub struct Cipher {
    aes: Aes256Gcm,
    secret: Vec<u8>,
}

impl Cipher {
    pub fn new(secret: &str) -> Self {
        let key: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
        Self { aes: Aes256Gcm::new(&key.into()), secret: secret.into() }
    }

    /// 32 hex digits for a text that only this instance can work out.
    pub fn keyed(&self, text: &str) -> String {
        let mut mac = <Hmac<Sha256> as hmac::Mac>::new_from_slice(&self.secret).expect("a key of any length is fine");
        mac.update(text.as_bytes());
        hex::encode(&mac.finalize().into_bytes()[..16])
    }

    /// Proves that this instance wrote a text.
    pub fn sign(&self, text: &str) -> String {
        let key: [u8; 32] = Sha256::digest(&self.secret).into();
        let mut mac = <Hmac<Sha256> as hmac::Mac>::new_from_slice(&key).expect("a key of any length is fine");
        mac.update(text.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    /// A key of its own for something else.
    pub fn derived(&self, purpose: &str) -> [u8; 32] {
        Sha256::new().chain_update(purpose).chain_update(&self.secret).finalize().into()
    }

    /// Seals a value the way `decrypt` opens it.
    pub fn encrypt(&self, value: &str) -> String {
        let iv: [u8; 12] = rand::random();
        let mut data = self.aes.encrypt(&iv.into(), value.as_bytes()).expect("text is short enough for AES-GCM");
        let tag = data.split_off(data.len() - 16);
        format!("v1:{}:{}:{}", URL_SAFE_NO_PAD.encode(iv), URL_SAFE_NO_PAD.encode(tag), URL_SAFE_NO_PAD.encode(data))
    }

    /// Opens `v1:<iv>:<tag>:<ciphertext>` (base64url). None for anything Serve did not write.
    pub fn decrypt(&self, payload: &str) -> Option<String> {
        let mut parts = payload.strip_prefix("v1:")?.split(':').map(|p| URL_SAFE_NO_PAD.decode(p).ok());
        let iv: [u8; 12] = parts.next()??.try_into().ok()?;
        let tag: [u8; 16] = parts.next()??.try_into().ok()?;
        let mut data = parts.next()??;
        data.extend_from_slice(&tag);
        String::from_utf8(self.aes.decrypt(&iv.into(), data.as_slice()).ok()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Written by the Node version of Serve with SERVE_ENCRYPTION_KEY=test-key.
    const FROM_NODE: &str = "v1:cIq_yLLtIOCANYK7:s40PVTdX_DburXm3RDW2SA:mNNSR1kyl-9GDkuf3Q";

    #[test]
    fn opens_what_node_wrote() {
        assert_eq!(Cipher::new("test-key").decrypt(FROM_NODE).as_deref(), Some("pässword ✓"));
    }

    #[test]
    fn opens_what_it_sealed() {
        let cipher = Cipher::new("test-key");
        for text in ["", "pässword ✓"] {
            assert_eq!(cipher.decrypt(&cipher.encrypt(text)).as_deref(), Some(text));
        }
        assert_ne!(cipher.encrypt("a"), cipher.encrypt("a"));
    }

    #[test]
    fn refuses_another_key_changed_data_and_plain_text() {
        assert_eq!(Cipher::new("other").decrypt(FROM_NODE), None);
        let (head, tail) = FROM_NODE.split_at(FROM_NODE.len() - 4);
        assert_eq!(Cipher::new("test-key").decrypt(&format!("{head}{}", if tail == "AAAA" { "BBBB" } else { "AAAA" })), None);
        assert_eq!(Cipher::new("test-key").decrypt("plain"), None);
        assert_eq!(Cipher::new("test-key").decrypt("v1:a:b"), None);
    }
}
