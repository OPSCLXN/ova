//! Authenticated encryption of small secrets **at rest** (the TOTP seed).
//!
//! XChaCha20-Poly1305 with a 24-byte random nonce prepended to the ciphertext.
//! The 32-byte key is the server's master key (generated once, stored in a
//! file with tight permissions). Tampering or a wrong key fails `open`.

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::rngs::OsRng;
use rand::RngCore;

use crate::error::AuthError;

/// Nonce size for XChaCha20-Poly1305.
const NONCE_LEN: usize = 24;

/// A 32-byte symmetric master key.
#[derive(Clone)]
pub struct SecretKey([u8; 32]);

impl SecretKey {
    /// Generate a fresh random key from the OS CSPRNG.
    #[must_use]
    pub fn generate() -> Self {
        let mut k = [0u8; 32];
        OsRng.fill_bytes(&mut k);
        Self(k)
    }

    /// Wrap raw key bytes.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The raw key bytes (for persisting to the key file).
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// A keyed hash (hex) of `data` for one `purpose`. Used to store short codes:
    /// unlike a plain hash, it cannot be brute-forced from a stolen database
    /// without this key.
    #[must_use]
    pub fn tag(&self, purpose: &str, data: &[u8]) -> String {
        let subkey = blake3::derive_key(&format!("ova 2026 tag {purpose}"), &self.0);
        blake3::keyed_hash(&subkey, data).to_hex().to_string()
    }
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print key material.
        f.write_str("SecretKey(**redacted**)")
    }
}

/// Encrypt `plaintext`, returning `nonce || ciphertext+tag`.
///
/// # Errors
/// If the AEAD fails (should not happen for valid inputs).
pub fn seal(key: &SecretKey, plaintext: &[u8]) -> Result<Vec<u8>, AuthError> {
    let cipher = XChaCha20Poly1305::new_from_slice(&key.0).map_err(|_| AuthError::Crypto)?;
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let ct = cipher
        .encrypt(XNonce::from_slice(&nonce), plaintext)
        .map_err(|_| AuthError::Crypto)?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypt a `nonce || ciphertext+tag` blob produced by [`seal`].
///
/// # Errors
/// If the input is truncated, the key is wrong, or the ciphertext was tampered.
pub fn open(key: &SecretKey, sealed: &[u8]) -> Result<Vec<u8>, AuthError> {
    if sealed.len() < NONCE_LEN {
        return Err(AuthError::Crypto);
    }
    let (nonce, ct) = sealed.split_at(NONCE_LEN);
    let cipher = XChaCha20Poly1305::new_from_slice(&key.0).map_err(|_| AuthError::Crypto)?;
    cipher
        .decrypt(XNonce::from_slice(nonce), ct)
        .map_err(|_| AuthError::Crypto)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip() {
        let key = SecretKey::generate();
        let sealed = seal(&key, b"JBSWY3DPEHPK3PXP").unwrap();
        assert_ne!(&sealed[24..], b"JBSWY3DPEHPK3PXP", "must be encrypted");
        assert_eq!(open(&key, &sealed).unwrap(), b"JBSWY3DPEHPK3PXP");
    }

    #[test]
    fn wrong_key_fails() {
        let sealed = seal(&SecretKey::generate(), b"secret").unwrap();
        assert!(open(&SecretKey::generate(), &sealed).is_err());
    }

    #[test]
    fn tamper_is_detected() {
        let key = SecretKey::generate();
        let mut sealed = seal(&key, b"secret").unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0x01;
        assert!(open(&key, &sealed).is_err());
    }

    #[test]
    fn truncated_input_fails() {
        let key = SecretKey::generate();
        assert!(open(&key, &[0u8; 10]).is_err());
    }

    #[test]
    fn nonce_randomized_per_call() {
        let key = SecretKey::generate();
        assert_ne!(seal(&key, b"x").unwrap(), seal(&key, b"x").unwrap());
    }

    #[test]
    fn debug_redacts_key() {
        assert_eq!(
            format!("{:?}", SecretKey::from_bytes([7; 32])),
            "SecretKey(**redacted**)"
        );
    }

    #[test]
    fn tags_depend_on_key_purpose_and_data() {
        let (k1, k2) = (SecretKey::generate(), SecretKey::generate());
        let t = k1.tag("mail", b"ABCD");
        assert_eq!(t, k1.tag("mail", b"ABCD"));
        assert_ne!(t, k2.tag("mail", b"ABCD"));
        assert_ne!(t, k1.tag("reset", b"ABCD"));
        assert_ne!(t, k1.tag("mail", b"ABCE"));
    }
}
