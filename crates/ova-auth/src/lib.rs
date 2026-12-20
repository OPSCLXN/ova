//! `ova-auth` — authentication primitives for the Ova server.
//!
//! Argon2id password hashing (`argon2`), TOTP 2FA (`totp-rs`, no phone number)
//! with single-use recovery codes, opaque revocable session tokens, and email
//! verification / password-reset tokens. Crypto is always rented — this crate
//! orchestrates it, it never implements primitives. See docs/PLAN.md §1.1, §11.
//!
//! Stub for M0; implemented in M2.
#![forbid(unsafe_code)]
