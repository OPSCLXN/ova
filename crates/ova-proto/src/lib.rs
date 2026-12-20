//! `ova-proto` — the Ova wire protocol (shared by client and server).
//!
//! Frame layout `[u32 len][u16 ver][u16 type][payload]`, bounded against DoS,
//! with `postcard` for the message bodies (the framing is ours — it is a hot
//! path — the serialization is rented). Two logical planes: **control**
//! (reliable QUIC streams) and **media** (QUIC datagrams). See docs/PLAN.md §7.
//!
//! Stub for M0; implemented in M2.
#![forbid(unsafe_code)]
