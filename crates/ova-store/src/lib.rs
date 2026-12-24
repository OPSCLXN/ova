//! `ova-store` — content-addressed storage (CAS) for attachments.
//!
//! Blobs are keyed by BLAKE3 of their contents, so identical content is stored
//! once and messages merely reference the hash. A sweep with a grace period
//! reclaims blobs the database no longer mentions. The upload "skip" is gated behind a
//! proof-of-possession challenge to avoid an existence oracle (the hashing is
//! rented from `blake3`; the dedup and collection logic is ours). See
//! docs/PLAN.md §3.
#![forbid(unsafe_code)]

pub mod blob;

pub use blob::{BlobStore, BlobWriter, Challenge, Hash, StoreError};
