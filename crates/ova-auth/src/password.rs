//! Argon2id password hashing and verification.
//!
//! Passwords are never stored in any form but an Argon2id PHC string (which
//! embeds the algorithm, parameters, salt and hash). `argon2::Argon2::default()`
//! is Argon2id with the crate's recommended parameters.

use std::sync::OnceLock;

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;

use crate::error::AuthError;

/// Hash a plaintext password, returning a self-describing PHC string to store.
///
/// A fresh random salt is drawn per call, so identical passwords hash
/// differently.
///
/// # Errors
/// If hashing fails (e.g. the input is pathologically large).
pub fn hash_password(plain: &str) -> Result<String, AuthError> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default().hash_password(plain.as_bytes(), &salt)?;
    Ok(hash.to_string())
}

/// Verify a plaintext password against a stored PHC string.
///
/// Returns `Ok(false)` for a well-formed hash that does not match, and `Err`
/// only if the stored string is not a valid PHC hash.
///
/// # Errors
/// If `phc` cannot be parsed as a PHC hash.
pub fn verify_password(plain: &str, phc: &str) -> Result<bool, AuthError> {
    let parsed = PasswordHash::new(phc)?;
    Ok(Argon2::default()
        .verify_password(plain.as_bytes(), &parsed)
        .is_ok())
}

/// Spend exactly the time a real verification takes, for an account that does
/// not exist: otherwise the response time would tell which addresses have one.
pub fn verify_nothing(plain: &str) {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let phc = DUMMY.get_or_init(|| hash_password("no such account").unwrap_or_default());
    let _ = std::hint::black_box(verify_password(plain, phc));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_then_verify_roundtrip() {
        let phc = hash_password("coring-horse-battery").unwrap();
        assert!(phc.starts_with("$argon2id$"), "must be Argon2id PHC: {phc}");
        assert!(verify_password("coring-horse-battery", &phc).unwrap());
        assert!(!verify_password("wrong", &phc).unwrap());
    }

    #[test]
    fn same_password_hashes_differ_by_salt() {
        let a = hash_password("same-password").unwrap();
        let b = hash_password("same-password").unwrap();
        assert_ne!(a, b, "random salt must make hashes differ");
        assert!(verify_password("same-password", &a).unwrap());
        assert!(verify_password("same-password", &b).unwrap());
    }

    #[test]
    fn malformed_hash_is_an_error_not_a_false() {
        assert!(verify_password("x", "not-a-phc-string").is_err());
    }
}
