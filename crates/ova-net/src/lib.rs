//! `ova-net` — the application transport, over QUIC (`quinn` + `rustls`).
//!
//! QUIC is rented (TLS 1.3, stream multiplexing, congestion control, unreliable
//! datagrams — all hard to get right). What Ova writes on top is the plumbing:
//! a control-plane [`ControlStream`] that length-delimits [`ova_proto`] frames
//! over a reliable QUIC bidirectional stream, plus thin [`Server`]/[`Client`]
//! endpoints. The media plane (QUIC datagrams) arrives in M5.
//!
//! TLS is never skipped. For development the server uses a self-signed
//! certificate ([`tls::self_signed`]) and the client **pins** that exact
//! certificate ([`tls::client_config`]); there is no "accept any certificate"
//! path. A real deployment swaps in a CA-issued certificate.
#![forbid(unsafe_code)]

pub mod endpoint;
pub mod tls;

pub use endpoint::{Client, Connection, ControlReader, ControlStream, ControlWriter, Server, ALPN};
pub use tls::DevIdentity;

/// Errors from the transport layer.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    /// Certificate generation or TLS configuration failed.
    #[error("TLS/certificate error: {0}")]
    Tls(String),

    /// Socket/endpoint I/O failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The QUIC connection could not be initiated.
    #[error("connect error: {0}")]
    Connect(#[from] quinn::ConnectError),

    /// An established connection failed or was closed.
    #[error("connection error: {0}")]
    Connection(#[from] quinn::ConnectionError),

    /// Writing to a stream failed.
    #[error("stream write error: {0}")]
    Write(String),

    /// Reading from a stream failed.
    #[error("stream read error: {0}")]
    Read(String),

    /// A framing/decoding violation on the control plane.
    #[error("protocol error: {0}")]
    Proto(#[from] ova_proto::ProtoError),

    /// Sending a media datagram failed (too large, or unsupported by the peer).
    #[error("datagram error: {0}")]
    Datagram(String),
}
