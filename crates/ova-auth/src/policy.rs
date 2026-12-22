//! Input policies for credentials and identifiers.
//!
//! Minimal but real: enough to reject obviously bad input before it reaches the
//! database, without being a nuisance. The server is still the authority.

use crate::error::AuthError;

/// Minimum password length (count of Unicode scalar values).
pub const MIN_PASSWORD_LEN: usize = 8;
/// Maximum password length, to bound Argon2 work.
pub const MAX_PASSWORD_LEN: usize = 1024;
/// Handle length bounds.
pub const MIN_HANDLE_LEN: usize = 3;
/// Handle length bounds.
pub const MAX_HANDLE_LEN: usize = 32;

/// Validate a password against the minimum policy.
///
/// # Errors
/// If the password is too short or too long.
pub fn validate_password(password: &str) -> Result<(), AuthError> {
    let len = password.chars().count();
    if len < MIN_PASSWORD_LEN {
        return Err(AuthError::WeakPassword("au moins 8 caractères"));
    }
    if len > MAX_PASSWORD_LEN {
        return Err(AuthError::WeakPassword("mot de passe trop long"));
    }
    Ok(())
}

/// Validate a handle: 3–32 chars, lowercase ASCII letters/digits/underscore,
/// starting with a letter.
///
/// # Errors
/// If the handle is the wrong length or contains disallowed characters.
pub fn validate_handle(handle: &str) -> Result<(), AuthError> {
    let len = handle.chars().count();
    if !(MIN_HANDLE_LEN..=MAX_HANDLE_LEN).contains(&len) {
        return Err(AuthError::InvalidHandle("longueur 3 à 32"));
    }
    let mut chars = handle.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() {
        return Err(AuthError::InvalidHandle(
            "doit commencer par une lettre minuscule",
        ));
    }
    if !handle
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(AuthError::InvalidHandle(
            "lettres minuscules, chiffres ou _ uniquement",
        ));
    }
    Ok(())
}

/// Validate an email address shape (not deliverability): one `@`, non-empty
/// local part, and a domain containing a dot with non-empty labels.
///
/// # Errors
/// If the address is not plausibly well-formed.
pub fn validate_email(email: &str) -> Result<(), AuthError> {
    if email.len() > 254 {
        return Err(AuthError::InvalidEmail);
    }
    let (local, domain) = email.split_once('@').ok_or(AuthError::InvalidEmail)?;
    if local.is_empty() || domain.is_empty() || email.matches('@').count() != 1 {
        return Err(AuthError::InvalidEmail);
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|l| l.is_empty()) {
        return Err(AuthError::InvalidEmail);
    }
    if email.chars().any(char::is_whitespace) {
        return Err(AuthError::InvalidEmail);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_length_policy() {
        assert!(validate_password("1234567").is_err());
        assert!(validate_password("12345678").is_ok());
        assert!(validate_password(&"x".repeat(MAX_PASSWORD_LEN + 1)).is_err());
    }

    #[test]
    fn handle_rules() {
        assert!(validate_handle("sano").is_ok());
        assert!(validate_handle("s4no_2").is_ok());
        assert!(validate_handle("ab").is_err()); // too short
        assert!(validate_handle("2cool").is_err()); // must start with letter
        assert!(validate_handle("Sano").is_err()); // uppercase
        assert!(validate_handle("sa no").is_err()); // space
        assert!(validate_handle("sa-no").is_err()); // dash
    }

    #[test]
    fn email_shape() {
        assert!(validate_email("alice.doe@example.com").is_ok());
        assert!(validate_email("a@b.co").is_ok());
        assert!(validate_email("no-at-sign").is_err());
        assert!(validate_email("@nolocal.com").is_err());
        assert!(validate_email("nodomain@").is_err());
        assert!(validate_email("a@b").is_err()); // no dot in domain
        assert!(validate_email("a@b..com").is_err()); // empty label
        assert!(validate_email("a b@c.com").is_err()); // whitespace
    }
}
