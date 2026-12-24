//! `ova-net` — the application transport, over QUIC (`quinn` + `rustls`).
//!
//! QUIC is rented (TLS 1.3, stream multiplexing, congestion control, unreliable
//! datagrams — all hard to get right). What Ova writes on top is the plumbing:
//! thin [`Server`]/[`Client`] endpoints tuned for a chat with calls, and a
//! [`Connection`] carrying a control stream, file streams and media datagrams
//! side by side.
//!
//! TLS is never skipped. A server presents a self-signed certificate and the
//! client pins its [`Fingerprint`], learned from an invitation link or confirmed
//! by the user on first contact. There is no "accept any certificate" path for
//! application data.
#![forbid(unsafe_code)]

mod address;
mod connection;
mod endpoint;
mod socket;
pub mod tls;
pub mod update;
mod video;

pub use address::{ServerAddr, DEFAULT_PORT};
pub use connection::{
    CloseCode, Connection, ControlReader, ControlStream, ControlWriter, DataReader, DataWriter,
};
pub use endpoint::{Client, Dialed, EarlyData, Handshake, Incoming, Server};
pub use tls::{Fingerprint, Identity, ALPN};
pub use video::VideoQueue;

/// TLS alert `no_application_protocol`, as QUIC reports it (RFC 9001 §4.8).
const NO_COMMON_PROTOCOL: u64 = 0x100 + 120;

/// Errors from the transport layer.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    /// Certificate generation or TLS configuration failed.
    #[error("TLS/certificate error: {0}")]
    Tls(String),

    /// The server presented another certificate than the pinned one.
    #[error("the server's certificate does not match the known fingerprint")]
    WrongCertificate,

    /// The peer speaks another version of the protocol.
    #[error("the peer speaks an incompatible protocol version")]
    IncompatibleVersion,

    /// A server address could not be understood.
    #[error("invalid address {0:?}: {1}")]
    Address(String, String),

    /// A certificate fingerprint could not be understood.
    #[error("invalid fingerprint {0:?}: 64 hexadecimal digits expected")]
    Fingerprint(String),

    /// The host name did not resolve.
    #[error("cannot resolve {0:?}: {1}")]
    Resolve(String, String),

    /// Nobody answered in time.
    #[error("no answer")]
    Timeout,

    /// Socket/endpoint I/O failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The QUIC connection could not be initiated.
    #[error("connect error: {0}")]
    Connect(#[from] quinn::ConnectError),

    /// The peer closed the connection, saying why.
    #[error("closed by the peer: {0:?}")]
    Closed(CloseCode),

    /// An established connection failed.
    #[error("connection error: {0}")]
    Connection(quinn::ConnectionError),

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

impl NetError {
    /// Whether trying another address of the same server could not help.
    #[must_use]
    pub fn is_decisive(&self) -> bool {
        matches!(
            self,
            NetError::WrongCertificate | NetError::IncompatibleVersion | NetError::Closed(_)
        )
    }
}

impl From<quinn::ConnectionError> for NetError {
    fn from(e: quinn::ConnectionError) -> Self {
        use quinn::ConnectionError as E;
        match &e {
            E::TimedOut => NetError::Timeout,
            E::VersionMismatch => NetError::IncompatibleVersion,
            E::ApplicationClosed(c) => match CloseCode::from_number(c.error_code.into_inner()) {
                Some(code) => NetError::Closed(code),
                None => NetError::Connection(e),
            },
            E::LocallyClosed => NetError::Closed(CloseCode::Normal),
            E::ConnectionClosed(c) if u64::from(c.error_code) == NO_COMMON_PROTOCOL => {
                NetError::IncompatibleVersion
            }
            E::TransportError(t) if t.reason.contains(tls::MISMATCH) => NetError::WrongCertificate,
            _ => NetError::Connection(e),
        }
    }
}
