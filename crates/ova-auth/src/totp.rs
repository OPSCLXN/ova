//! RFC 6238 TOTP two-factor authentication (no phone number), via `totp-rs`.
//!
//! The server stores the base32 secret **encrypted at rest** (see
//! [`crate::secretbox`]); this module turns a secret into a provisioning URI for
//! the user's authenticator app and verifies the 6-digit codes it produces.

use totp_rs::{Algorithm, Secret, TOTP};

use crate::error::AuthError;

/// 6-digit codes, 30-second step, ±1 step of clock skew — the ubiquitous
/// defaults every authenticator app uses.
const DIGITS: usize = 6;
const STEP: u64 = 30;
const SKEW: u8 = 1;
const ALGORITHM: Algorithm = Algorithm::SHA1;

/// A new TOTP enrollment: the secret to store and the URI to show the user.
#[derive(Clone, Debug)]
pub struct TotpSetup {
    /// Base32-encoded secret (to encrypt and persist).
    pub secret_b32: String,
    /// `otpauth://` provisioning URI (render as a QR or show the secret).
    pub uri: String,
}

/// Generate a fresh TOTP secret and a provisioning URI for `issuer`/`account`.
#[must_use]
pub fn generate(issuer: &str, account: &str) -> TotpSetup {
    let secret_b32 = match Secret::generate_secret().to_encoded() {
        Secret::Encoded(s) => s,
        Secret::Raw(_) => unreachable!("to_encoded always yields Encoded"),
    };
    let uri = provisioning_uri(&secret_b32, issuer, account);
    TotpSetup { secret_b32, uri }
}

/// Verify a `code` (current time, within skew) against a base32 secret.
///
/// # Errors
/// If the secret is not valid base32 or the system clock is unavailable.
pub fn verify(secret_b32: &str, code: &str) -> Result<bool, AuthError> {
    let totp = build(secret_b32)?;
    totp.check_current(code)
        .map_err(|e| AuthError::Totp(e.to_string()))
}

/// The current code for a secret (used by the client to confirm enrollment).
///
/// # Errors
/// If the secret is invalid or the system clock is unavailable.
pub fn current_code(secret_b32: &str) -> Result<String, AuthError> {
    let totp = build(secret_b32)?;
    totp.generate_current()
        .map_err(|e| AuthError::Totp(e.to_string()))
}

/// Build a `TOTP` from a base32 secret with Ova's fixed parameters.
fn build(secret_b32: &str) -> Result<TOTP, AuthError> {
    let bytes = Secret::Encoded(secret_b32.to_string())
        .to_bytes()
        .map_err(|_| AuthError::Totp("secret base32 invalide".into()))?;
    TOTP::new(ALGORITHM, DIGITS, SKEW, STEP, bytes).map_err(|e| AuthError::Totp(e.to_string()))
}

/// Build the `otpauth://totp/...` provisioning URI by hand (so we need no extra
/// URL dependency); issuer and account are percent-encoded.
fn provisioning_uri(secret_b32: &str, issuer: &str, account: &str) -> String {
    format!(
        "otpauth://totp/{issuer_enc}:{account_enc}?secret={secret_b32}&issuer={issuer_enc}&algorithm=SHA1&digits={DIGITS}&period={STEP}",
        issuer_enc = percent_encode(issuer),
        account_enc = percent_encode(account),
    )
}

/// Percent-encode everything but the RFC 3986 unreserved set.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0xf));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    char::from(if nibble < 10 {
        b'0' + nibble
    } else {
        b'A' + (nibble - 10)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_known_answer() {
        // RFC 6238 Appendix B: SHA1, 8 digits, 30s, secret = ASCII
        // "12345678901234567890"; at T = 59s the code is 94287082.
        let secret = b"12345678901234567890".to_vec();
        let totp = TOTP::new(Algorithm::SHA1, 8, 1, 30, secret).unwrap();
        assert_eq!(totp.generate(59), "94287082");
    }

    #[test]
    fn generate_then_verify_current() {
        let setup = generate("Ova", "sano");
        assert!(setup.uri.starts_with("otpauth://totp/Ova:sano?secret="));
        assert!(setup.uri.contains("digits=6"));
        let code = current_code(&setup.secret_b32).unwrap();
        assert!(verify(&setup.secret_b32, &code).unwrap());
        assert!(!verify(&setup.secret_b32, "000000").unwrap());
    }

    #[test]
    fn invalid_secret_is_error() {
        assert!(verify("not valid base32!!!", "123456").is_err());
    }

    #[test]
    fn provisioning_uri_percent_encodes() {
        let uri = provisioning_uri("AAAA", "Ova Chat", "a b@c");
        assert!(uri.contains("Ova%20Chat"));
        assert!(uri.contains("a%20b%40c"));
    }
}
