//! The Ova server: authoritative account, DM and presence logic over QUIC.
//!
//! Layering (PLAN.md §4): this crate sits above `ova-net` (transport),
//! `ova-proto` (wire types) and `ova-auth` (credentials), and owns all business
//! logic. State is split between durable storage ([`Db`], SQLite) and hot
//! in-memory routing ([`Hub`]); the [`Service`] ties them together and is the
//! single authority on every request.
//!
//! The crate is both a library (so integration tests and, later, an embedded
//! server can drive it in-process) and a binary (`main.rs`).

#![forbid(unsafe_code)]

pub mod access;
pub mod admin;
pub mod calls;
pub mod config;
pub mod db;
pub mod error;
pub mod hub;
pub mod limits;
pub mod mail;
pub mod run;
pub mod service;
pub mod state;
pub mod text;

pub use db::Db;
pub use error::ServerError;
pub use mail::{LogMailer, Mailer};
pub use run::{serve, Capacity};
pub use service::{ConnState, Service, Settings};

use std::time::{SystemTime, UNIX_EPOCH};

/// Current Unix time in milliseconds (saturating to 0 before the epoch).
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
