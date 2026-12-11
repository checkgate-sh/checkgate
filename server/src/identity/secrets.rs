//! Client secrets at rest (decision D-02).
//!
//! A stored OpenID Connect client secret is sealed with AES-256-GCM (`ring`,
//! the same library rustls uses) under `CHECKGATE_SECRET_KEY`:
//!
//! ```text
//! 0x01 ‖ key_id (8 bytes) ‖ nonce (12 random bytes) ‖ ciphertext ‖ tag (16 bytes)
//! ```
//!
//! The additional authenticated data binds the ciphertext to its row and
//! column, so a sealed value copied to another provider row does not open.
//! `key_id` (a hash prefix of the key) turns "encrypted under another key"
//! into a clear message instead of a generic decryption failure. Nothing here
//! is a new primitive: only composition of `ring::aead`.
//!
//! Plaintext secrets live in [`SecretString`], which never prints its value
//! and is wiped on drop (best effort: Rust does not guarantee that `Drop`
//! runs, and copies made by the HTTP stack are outside our control).

use base64::Engine as _;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom as _, SystemRandom};
use sha2::{Digest as _, Sha256};
use zeroize::{Zeroize as _, Zeroizing};

const VERSION: u8 = 1;
const KEY_ID_LEN: usize = 8;
const HEADER_LEN: usize = 1 + KEY_ID_LEN + NONCE_LEN;
/// Longest client secret accepted (bytes).
pub(crate) const MAX_SECRET_LEN: usize = 1024;

/// A string that is never printed and is zeroed when dropped.
#[derive(Clone)]
pub(crate) struct SecretString(Zeroizing<String>);

impl SecretString {
    pub(crate) fn new(s: String) -> Self {
        Self(Zeroizing::new(s))
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// The 256-bit key from `CHECKGATE_SECRET_KEY`.
#[derive(Clone)]
pub(crate) struct SecretKey {
    bytes: Zeroizing<[u8; 32]>,
    id: [u8; KEY_ID_LEN],
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretKey(<redacted>)")
    }
}

/// Why a sealed secret could not be opened. The messages are safe to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenError {
    /// Sealed under a different `CHECKGATE_SECRET_KEY`.
    WrongKey,
    /// Damaged, or copied from another row.
    Corrupt,
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            OpenError::WrongKey => {
                "the stored client secret was encrypted with a different CHECKGATE_SECRET_KEY; \
                 enter the client secret again"
            }
            OpenError::Corrupt => "the stored client secret cannot be decrypted; enter it again",
        })
    }
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(text))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text))
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(text))
        .ok()
}

impl SecretKey {
    /// 32 random bytes, base64-encoded (`openssl rand -base64 32`).
    pub(crate) fn from_base64(text: &str) -> Result<Self, String> {
        let mut raw = Zeroizing::new(decode_base64(text).ok_or_else(|| {
            "CHECKGATE_SECRET_KEY must be base64 (generate one with `openssl rand -base64 32`)"
                .to_string()
        })?);
        let bytes: [u8; 32] = raw.as_slice().try_into().map_err(|_| {
            format!(
                "CHECKGATE_SECRET_KEY must decode to exactly 32 bytes, got {} (generate one with \
                 `openssl rand -base64 32`)",
                raw.len()
            )
        })?;
        raw.zeroize();
        Ok(Self::from_bytes(bytes))
    }

    pub(crate) fn from_bytes(bytes: [u8; 32]) -> Self {
        let mut h = Sha256::new();
        h.update(b"checkgate secret key id\0");
        h.update(bytes);
        let digest = h.finalize();
        let mut id = [0u8; KEY_ID_LEN];
        for (dst, src) in id.iter_mut().zip(digest.iter()) {
            *dst = *src;
        }
        Self {
            bytes: Zeroizing::new(bytes),
            id,
        }
    }

    /// Whether `text` (a `SESSION_SECRET` value) is this key, as raw text or
    /// in base64.
    pub(crate) fn matches_text(&self, text: &str) -> bool {
        let raw = text.as_bytes() == self.bytes.as_slice();
        let decoded = decode_base64(text).is_some_and(|d| d.as_slice() == self.bytes.as_slice());
        raw || decoded
    }

    fn aead(&self) -> Result<LessSafeKey, ()> {
        UnboundKey::new(&AES_256_GCM, self.bytes.as_slice())
            .map(LessSafeKey::new)
            .map_err(|_| ())
    }

    /// Seals `plaintext` for the row and column `context` names.
    pub(crate) fn seal(&self, context: &[u8], plaintext: &str) -> Result<Vec<u8>, ()> {
        let key = self.aead()?;
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| ())?;
        let mut body = Zeroizing::new(plaintext.as_bytes().to_vec());
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(context),
            &mut *body,
        )
        .map_err(|_| ())?;
        let mut out = Vec::with_capacity(HEADER_LEN.saturating_add(body.len()));
        out.push(VERSION);
        out.extend_from_slice(&self.id);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Opens a value [`Self::seal`] produced for the same `context`.
    pub(crate) fn open(&self, context: &[u8], sealed: &[u8]) -> Result<SecretString, OpenError> {
        let (header, body) = sealed
            .split_at_checked(HEADER_LEN)
            .ok_or(OpenError::Corrupt)?;
        let (version, rest) = header.split_first().ok_or(OpenError::Corrupt)?;
        let (key_id, nonce) = rest
            .split_at_checked(KEY_ID_LEN)
            .ok_or(OpenError::Corrupt)?;
        if *version != VERSION {
            return Err(OpenError::Corrupt);
        }
        if key_id != self.id {
            return Err(OpenError::WrongKey);
        }
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| OpenError::Corrupt)?;
        let key = self.aead().map_err(|()| OpenError::Corrupt)?;
        let mut buf = Zeroizing::new(body.to_vec());
        let plain = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(context),
                &mut buf,
            )
            .map_err(|_| OpenError::Corrupt)?;
        let text = std::str::from_utf8(plain).map_err(|_| OpenError::Corrupt)?;
        Ok(SecretString::new(text.to_string()))
    }
}

/// The authenticated context of `identity_providers.client_secret_enc`: the
/// row, the issuer and the client id. A secret sealed for one issuer and
/// client never opens for another (review M-1: an edited issuer must not
/// receive a secret that was entered for the old one).
pub(crate) fn client_secret_context(provider_id: i64, issuer: &str, client_id: &str) -> Vec<u8> {
    let mut ctx =
        format!("checkgate:identity_providers.client_secret_enc:{provider_id}\0").into_bytes();
    ctx.extend_from_slice(issuer.as_bytes());
    ctx.push(0);
    ctx.extend_from_slice(client_id.as_bytes());
    ctx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(b: u8) -> SecretKey {
        SecretKey::from_bytes([b; 32])
    }

    #[test]
    fn round_trip_and_binding() {
        let k = key(7);
        let sealed = k
            .seal(&client_secret_context(1, "https://a", "c"), "s3cr3t")
            .unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"s3cr3t"));
        assert_eq!(
            k.open(&client_secret_context(1, "https://a", "c"), &sealed)
                .unwrap()
                .expose(),
            "s3cr3t"
        );
        // Another issuer or client id for the same row.
        assert_eq!(
            k.open(&client_secret_context(1, "https://evil", "c"), &sealed)
                .unwrap_err(),
            OpenError::Corrupt
        );
        assert_eq!(
            k.open(&client_secret_context(1, "https://a", "other"), &sealed)
                .unwrap_err(),
            OpenError::Corrupt
        );
        // Another row, another key, damage, truncation.
        assert_eq!(
            k.open(&client_secret_context(2, "https://a", "c"), &sealed)
                .unwrap_err(),
            OpenError::Corrupt
        );
        assert_eq!(
            key(8)
                .open(&client_secret_context(1, "https://a", "c"), &sealed)
                .unwrap_err(),
            OpenError::WrongKey
        );
        let mut damaged = sealed.clone();
        if let Some(last) = damaged.last_mut() {
            *last ^= 1;
        }
        assert_eq!(
            k.open(&client_secret_context(1, "https://a", "c"), &damaged)
                .unwrap_err(),
            OpenError::Corrupt
        );
        assert_eq!(
            k.open(&client_secret_context(1, "https://a", "c"), &sealed[..10])
                .unwrap_err(),
            OpenError::Corrupt
        );
        assert_eq!(
            k.open(&client_secret_context(1, "https://a", "c"), &[])
                .unwrap_err(),
            OpenError::Corrupt
        );
        // Two seals of one value differ (random nonce).
        assert_ne!(
            sealed,
            k.seal(&client_secret_context(1, "https://a", "c"), "s3cr3t")
                .unwrap()
        );
    }

    #[test]
    fn secrets_never_print() {
        let s = SecretString::new("hunter2".to_string());
        assert_eq!(format!("{s:?}"), "<redacted>");
        assert!(!format!("{:?}", key(1)).contains('1'));
    }

    #[test]
    fn key_text_forms() {
        let b64 = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
        let k = SecretKey::from_base64(&b64).unwrap();
        assert!(k.matches_text(&b64));
        assert!(!k.matches_text("something else entirely, 32 bytes+"));
    }
}
