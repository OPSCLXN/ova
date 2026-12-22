//! `ova-auth` — authentication primitives, all built on **rented** crypto.
//!
//! Per the project policy (PLAN.md §0) we never home-grow cryptography: this
//! crate orchestrates well-reviewed crates into the exact operations the server
//! needs, and owns none of the maths.
//!
//! - [`password`]: Argon2id password hashing/verification (`argon2`).
//! - [`totp`]: RFC 6238 TOTP 2FA — secret generation, provisioning URI, code
//!   verification (`totp-rs`).
//! - [`secretbox`]: XChaCha20-Poly1305 AEAD to encrypt the TOTP secret **at
//!   rest** (`chacha20poly1305`), per §11.
//! - [`token`]: opaque, revocable session/email tokens — CSPRNG-generated
//!   (`rand`), stored only as a `blake3` hash and compared in constant time.
//! - [`recovery`]: one-time recovery codes (human-typeable, stored hashed).
//! - [`policy`]: password/handle/email input validation.
//!
//! This crate performs no I/O and knows nothing of the database or network; the
//! server persists what these functions return.
#![forbid(unsafe_code)]

pub mod error;
pub mod password;
pub mod policy;
pub mod recovery;
pub mod secretbox;
pub mod token;
pub mod totp;

pub use error::AuthError;
pub use secretbox::SecretKey;
pub use totp::TotpSetup;
