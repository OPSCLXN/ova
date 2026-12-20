//! `ova-store` — content-addressed storage (CAS) for attachments.
//!
//! Blobs are keyed by BLAKE3 of their contents, so identical content is stored
//! once and messages merely reference the hash. Refcounting + grace-period GC
//! reclaim unreferenced blobs. The upload "skip" is gated behind a
//! proof-of-possession challenge to avoid an existence oracle (the hashing is
//! rented from `blake3`; the dedup/refcount/GC logic is ours). See
//! docs/PLAN.md §3.
//!
//! Stub for M0; implemented in M3.
#![forbid(unsafe_code)]
