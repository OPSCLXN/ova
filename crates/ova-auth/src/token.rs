//! Opaque, revocable tokens: session tokens and email-verification tokens.
//!
//! A token is 256 bits of CSPRNG output, hex-encoded for transport. The server
//! stores only its `blake3` hash, so a database leak does not reveal usable
//! tokens; verification recomputes the hash and compares it in **constant time**
//! (`blake3::Hash`'s `PartialEq` is constant-time).

use rand::rngs::OsRng;
use rand::RngCore;

/// Generate a fresh opaque token (64 lowercase hex chars = 256 bits).
#[must_use]
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    to_hex(&bytes)
}

/// The storage hash of a token (blake3, hex).
#[must_use]
pub fn hash_token(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

/// Whether `token` matches a stored hash, compared in constant time.
#[must_use]
pub fn verify_token(token: &str, stored_hash_hex: &str) -> bool {
    match blake3::Hash::from_hex(stored_hash_hex) {
        Ok(expected) => blake3::hash(token.as_bytes()) == expected,
        Err(_) => false,
    }
}

/// Lowercase hex encoding (local helper; not a cryptographic primitive).
fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_unique_and_sized() {
        let a = generate_token();
        let b = generate_token();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn hash_then_verify() {
        let token = generate_token();
        let stored = hash_token(&token);
        assert!(verify_token(&token, &stored));
        assert!(!verify_token("deadbeef", &stored));
    }

    #[test]
    fn stored_hash_is_not_the_token() {
        let token = generate_token();
        assert_ne!(hash_token(&token), token);
    }

    #[test]
    fn garbage_stored_hash_rejected() {
        assert!(!verify_token("anything", "not-hex"));
    }
}
