//! One-time recovery codes: a fallback when the authenticator is unavailable.
//!
//! Codes are drawn from the OS CSPRNG and shown to the user **once**; the server
//! stores only their `blake3` hashes (via [`crate::token`]) and marks each used.
//! The display alphabet is Crockford-style base32 without ambiguous glyphs
//! (no `I`, `L`, `O`, `U`), grouped `XXXX-XXXX-XXXX-XXXX` for easy typing.

use rand::rngs::OsRng;
use rand::RngCore;

use crate::token;

/// Unambiguous 32-symbol alphabet.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// How many recovery codes to issue by default.
pub const DEFAULT_COUNT: usize = 10;

/// Generate `count` fresh recovery codes (plaintext, to show once).
#[must_use]
pub fn generate_codes(count: usize) -> Vec<String> {
    (0..count).map(|_| one_code()).collect()
}

/// The storage hash of a recovery code (normalized, then hashed like a token).
#[must_use]
pub fn hash_code(code: &str) -> String {
    token::hash_token(&normalize(code))
}

/// Whether `code` matches a stored hash (after normalization), constant-time.
#[must_use]
pub fn verify_code(code: &str, stored_hash_hex: &str) -> bool {
    token::verify_token(&normalize(code), stored_hash_hex)
}

/// A short code to e-mail to someone: 8 symbols (40 random bits), grouped in
/// fours. Short enough to type, and safe because the server accepts only a few
/// attempts within a limited time.
#[must_use]
pub fn short_code() -> String {
    let mut bytes = [0u8; 5];
    OsRng.fill_bytes(&mut bytes);
    group(&symbols(&bytes))
}

/// One 16-symbol code: 80 random bits → base32, grouped in fours.
fn one_code() -> String {
    let mut bytes = [0u8; 10];
    OsRng.fill_bytes(&mut bytes);
    group(&symbols(&bytes))
}

/// Encode bytes (a multiple of 5) in our base32 alphabet, 8 symbols per 5 bytes.
fn symbols(bytes: &[u8]) -> String {
    let mut raw = String::with_capacity(bytes.len() / 5 * 8);
    let (groups, _) = bytes.as_chunks::<5>();
    for chunk in groups {
        let v = chunk.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b));
        for i in 0..8 {
            let idx = ((v >> (35 - 5 * i)) & 0x1f) as usize;
            raw.push(ALPHABET[idx] as char);
        }
    }
    raw
}

/// `ABCDEFGH` → `ABCD-EFGH`.
fn group(raw: &str) -> String {
    raw.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).expect("ASCII alphabet"))
        .collect::<Vec<_>>()
        .join("-")
}

/// Canonicalize user input: uppercase, drop dashes/whitespace, and read the
/// letters our alphabet leaves out as the digits they get mistaken for.
#[must_use]
pub fn normalize(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_codes_are_typeable_and_forgiving() {
        let code = short_code();
        assert_eq!(code.len(), 9, "{code}");
        assert_eq!(
            normalize(&code.to_lowercase().replace('-', " ")),
            normalize(&code)
        );
        assert_ne!(short_code(), short_code());
        assert_eq!(normalize("oO-iIlL"), "001111");
    }

    #[test]
    fn generates_distinct_wellformed_codes() {
        let codes = generate_codes(DEFAULT_COUNT);
        assert_eq!(codes.len(), DEFAULT_COUNT);
        for c in &codes {
            // 16 symbols + 3 dashes.
            assert_eq!(c.len(), 19, "code {c} wrong length");
            assert_eq!(c.matches('-').count(), 3);
        }
        // Overwhelmingly likely all distinct.
        let unique: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(unique.len(), codes.len());
    }

    #[test]
    fn hash_verify_roundtrip_and_normalization() {
        let code = generate_codes(1).pop().unwrap();
        let stored = hash_code(&code);
        assert!(verify_code(&code, &stored));
        // Lowercase, spaces and missing dashes still verify.
        let messy = code.to_lowercase().replace('-', " ");
        assert!(verify_code(&messy, &stored));
        assert!(!verify_code("0000-0000-0000-0000", &stored));
    }
}
