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

/// The time step a `code` belongs to, if it is valid at `unix_secs` (within
/// skew). A caller that remembers the last step it accepted, and refuses any that
/// is not newer, makes every code single-use — otherwise a code seen over
/// someone's shoulder stays good for up to a minute and a half.
///
/// # Errors
/// If the secret is not valid base32.
pub fn matching_step(
    secret_b32: &str,
    code: &str,
    unix_secs: u64,
) -> Result<Option<u64>, AuthError> {
    let totp = build(secret_b32)?;
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if code.len() != DIGITS || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let now = unix_secs / STEP;
    let skew = u64::from(SKEW);
    let mut found = None;
    for step in now.saturating_sub(skew)..=now + skew {
        // Compare every candidate in full: no early exit to time.
        let expected = totp.generate(step * STEP);
        let same = blake3::hash(expected.as_bytes()) == blake3::hash(code.as_bytes());
        if same {
            found = Some(step);
        }
    }
    Ok(found)
}

/// The code an authenticator app shows at `unix_secs`.
///
/// # Errors
/// If the secret is not valid base32.
pub fn code_at(secret_b32: &str, unix_secs: u64) -> Result<String, AuthError> {
    Ok(build(secret_b32)?.generate(unix_secs))
}

/// Build a `TOTP` from a base32 secret with Ova's fixed parameters.
fn build(secret_b32: &str) -> Result<TOTP, AuthError> {
    let bytes = Secret::Encoded(secret_b32.to_string())
        .to_bytes()
        .map_err(|_| AuthError::Totp("secret base32 invalide".into()))?;
    TOTP::new(ALGORITHM, DIGITS, SKEW, STEP, bytes).map_err(|e| AuthError::Totp(e.to_string()))
}

/// Build the `otpauth://totp/...` provisioning URI by hand (so we need no extra
/// URL dependency); issuer and account are percent-encoded. SHA-1, six digits and
/// thirty seconds are what applications assume: not repeating it makes a smaller
/// code to scan, which fits in more terminals.
fn provisioning_uri(secret_b32: &str, issuer: &str, account: &str) -> String {
    format!(
        "otpauth://totp/{issuer_enc}:{account_enc}?secret={secret_b32}&issuer={issuer_enc}",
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
    fn enrolment_gives_an_app_what_it_needs() {
        let setup = generate("Ova", "sano");
        assert!(setup.uri.starts_with("otpauth://totp/Ova:sano?secret="));
        assert!(setup.uri.contains("&issuer=Ova"));
        // The defaults of the format, which the link leaves unsaid.
        assert_eq!((DIGITS, STEP), (6, 30));
        assert!(matches!(ALGORITHM, Algorithm::SHA1));
        assert!(code_at("not valid base32!!!", 0).is_err());
    }

    #[test]
    fn provisioning_uri_percent_encodes() {
        let uri = provisioning_uri("AAAA", "Ova Chat", "a b@c");
        assert!(uri.contains("Ova%20Chat"));
        assert!(uri.contains("a%20b%40c"));
    }

    #[test]
    fn a_code_belongs_to_one_step_and_expires() {
        let secret = generate("Ova", "sano").secret_b32;
        let at = 1_700_000_010u64;
        let step = at / STEP;
        let code = code_at(&secret, at).unwrap();
        assert_eq!(matching_step(&secret, &code, at).unwrap(), Some(step));
        assert_eq!(
            matching_step(&secret, &code, at + STEP).unwrap(),
            Some(step)
        );
        assert_eq!(matching_step(&secret, &code, at + 3 * STEP).unwrap(), None);
        let spaced = format!("{} {}", &code[..3], &code[3..]);
        assert_eq!(matching_step(&secret, &spaced, at).unwrap(), Some(step));
        for bad in ["", "12345", "1234567", "abcdef"] {
            assert_eq!(matching_step(&secret, bad, at).unwrap(), None);
        }
        assert!(matching_step("pas du base32 !", &code, at).is_err());
    }
}
