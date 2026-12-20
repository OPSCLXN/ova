//! `ova-net` — application transport over QUIC (`quinn` + `rustls`).
//!
//! One connection per client; reliable multiplexed streams for the control
//! plane (no head-of-line blocking between channels); QUIC datagrams for the
//! media plane; 0-RTT reconnect; bounded backpressure. The QUIC/TLS stack is
//! rented; the multiplexing, backpressure and reconnection logic is ours. See
//! docs/PLAN.md §8.
//!
//! Stub for M0; implemented in M2.
#![forbid(unsafe_code)]
