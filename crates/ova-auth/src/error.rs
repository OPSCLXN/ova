//! Authentication errors.

/// An error from a cryptographic auth operation or an input-policy check.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Password hashing or verification failed (bad PHC string, etc.).
    #[error("password hash error: {0}")]
    Hash(String),

    /// TOTP setup or verification failed.
    #[error("TOTP error: {0}")]
    Totp(String),

    /// AEAD seal/open failed (bad key, tampered ciphertext, truncated input).
    #[error("secret encryption error")]
    Crypto,

    /// A password did not meet the minimum policy.
    #[error("weak password: {0}")]
    WeakPassword(&'static str),

    /// A handle was not well-formed.
    #[error("invalid handle: {0}")]
    InvalidHandle(&'static str),

    /// An email address was not well-formed.
    #[error("invalid email address")]
    InvalidEmail,
}

impl From<argon2::password_hash::Error> for AuthError {
    fn from(e: argon2::password_hash::Error) -> Self {
        AuthError::Hash(e.to_string())
    }
}
