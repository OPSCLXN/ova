//! QUIC endpoints and the control-plane stream.
//!
//! [`Server`] binds a UDP socket and accepts connections; [`Client`] dials one,
//! pinning the server certificate. A [`Connection`] opens or accepts one
//! [`ControlStream`], which length-delimits [`ova_proto`] control frames over a
//! reliable QUIC bidirectional stream.

use std::net::SocketAddr;

use bytes::Bytes;
use ova_proto::frame::{self, FrameDecoder, FrameKind};
use rustls::pki_types::CertificateDer;

use crate::tls::{self, DevIdentity};
use crate::NetError;

pub use crate::tls::ALPN;

/// Read chunk size when pulling from a recv stream.
const READ_CHUNK: usize = 16 * 1024;

/// A QUIC server endpoint.
#[derive(Debug)]
pub struct Server {
    endpoint: quinn::Endpoint,
}

impl Server {
    /// Bind a server to `addr`, presenting `id`'s certificate.
    ///
    /// # Errors
    /// If the socket cannot be bound or the TLS config is invalid.
    pub fn bind(addr: SocketAddr, id: &DevIdentity) -> Result<Self, NetError> {
        let endpoint = quinn::Endpoint::server(tls::server_config(id)?, addr)?;
        Ok(Self { endpoint })
    }

    /// The bound local address (useful when binding to port 0).
    ///
    /// # Errors
    /// If the address cannot be read.
    pub fn local_addr(&self) -> Result<SocketAddr, NetError> {
        Ok(self.endpoint.local_addr()?)
    }

    /// Accept the next incoming connection, completing its handshake.
    ///
    /// Returns `None` when the endpoint is closed.
    pub async fn accept(&self) -> Option<Result<Connection, NetError>> {
        let incoming = self.endpoint.accept().await?;
        Some(incoming.await.map(Connection).map_err(NetError::from))
    }

    /// Stop accepting and close the endpoint.
    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"shutdown");
    }
}

/// A QUIC client endpoint.
#[derive(Debug)]
pub struct Client {
    endpoint: quinn::Endpoint,
}

impl Client {
    /// Create a client that pins `pinned_cert_der` (raw certificate DER bytes,
    /// e.g. from [`DevIdentity::pin`]) as the only acceptable server cert.
    ///
    /// # Errors
    /// If the client socket cannot be bound or the TLS config is invalid.
    pub fn new(pinned_cert_der: Vec<u8>) -> Result<Self, NetError> {
        let pinned = CertificateDer::from(pinned_cert_der);
        let mut endpoint = quinn::Endpoint::client("0.0.0.0:0".parse().unwrap())?;
        endpoint.set_default_client_config(tls::client_config(pinned)?);
        Ok(Self { endpoint })
    }

    /// Dial `addr`, offering `server_name` for SNI (the pin is what's enforced).
    ///
    /// # Errors
    /// If the connection cannot be established.
    pub async fn connect(
        &self,
        addr: SocketAddr,
        server_name: &str,
    ) -> Result<Connection, NetError> {
        let conn = self.endpoint.connect(addr, server_name)?.await?;
        Ok(Connection(conn))
    }

    /// Close the client endpoint.
    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"bye");
    }
}

/// An established QUIC connection.
#[derive(Debug, Clone)]
pub struct Connection(quinn::Connection);

impl Connection {
    /// The peer's address.
    #[must_use]
    pub fn remote_address(&self) -> SocketAddr {
        self.0.remote_address()
    }

    /// Open a new control stream (the dialer side).
    ///
    /// # Errors
    /// If the stream cannot be opened.
    pub async fn open_control(&self) -> Result<ControlStream, NetError> {
        let (send, recv) = self.0.open_bi().await?;
        Ok(ControlStream::new(send, recv))
    }

    /// Accept the peer's control stream (the listener side).
    ///
    /// # Errors
    /// If the stream cannot be accepted.
    pub async fn accept_control(&self) -> Result<ControlStream, NetError> {
        let (send, recv) = self.0.accept_bi().await?;
        Ok(ControlStream::new(send, recv))
    }

    /// Send one media datagram (the unreliable, unordered media plane). QUIC
    /// datagrams are not retransmitted — exactly the semantics real-time audio
    /// wants, since a late packet is worse than a lost one. Fails if the payload
    /// exceeds the path's [`Self::max_datagram_size`] or the peer disabled them.
    ///
    /// # Errors
    /// [`NetError::Datagram`] if the datagram cannot be queued.
    pub fn send_datagram(&self, payload: Vec<u8>) -> Result<(), NetError> {
        self.0
            .send_datagram(Bytes::from(payload))
            .map_err(|e| NetError::Datagram(e.to_string()))
    }

    /// Receive the next media datagram from the peer.
    ///
    /// # Errors
    /// [`NetError::Connection`] if the connection closed.
    pub async fn recv_datagram(&self) -> Result<Vec<u8>, NetError> {
        let bytes = self.0.read_datagram().await?;
        Ok(bytes.to_vec())
    }

    /// The largest datagram payload the current path accepts, if the peer
    /// supports datagrams at all.
    #[must_use]
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.0.max_datagram_size()
    }

    /// Wait until the connection is closed, returning why.
    pub async fn closed(&self) -> NetError {
        NetError::from(self.0.closed().await)
    }

    /// Close the connection.
    pub fn close(&self) {
        self.0.close(0u32.into(), b"bye");
    }

    /// A clone of the underlying handle's shared id, for logging.
    #[must_use]
    pub fn stable_id(&self) -> usize {
        self.0.stable_id()
    }
}

/// A reliable, length-delimited control channel over one QUIC bi-stream.
#[derive(Debug)]
pub struct ControlStream {
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    decoder: FrameDecoder,
}

impl ControlStream {
    fn new(send: quinn::SendStream, recv: quinn::RecvStream) -> Self {
        Self {
            send,
            recv,
            decoder: FrameDecoder::new(),
        }
    }

    /// Frame and send a control-message payload.
    ///
    /// # Errors
    /// If the stream write fails.
    pub async fn send(&mut self, payload: &[u8]) -> Result<(), NetError> {
        write_framed(&mut self.send, payload).await
    }

    /// Receive the next control-message payload, or `None` at end of stream.
    ///
    /// # Errors
    /// If the stream read fails or a frame is malformed.
    pub async fn recv(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        read_framed(&mut self.recv, &mut self.decoder).await
    }

    /// Finish the send side cleanly (no more messages will be sent).
    ///
    /// # Errors
    /// Never currently; shaped as `Result` for symmetry.
    pub fn finish(&mut self) -> Result<(), NetError> {
        let _ = self.send.finish();
        Ok(())
    }

    /// Split into independent read and write halves, so one task can read
    /// client messages while another writes server pushes to the same peer.
    #[must_use]
    pub fn into_split(self) -> (ControlWriter, ControlReader) {
        (
            ControlWriter { send: self.send },
            ControlReader {
                recv: self.recv,
                decoder: self.decoder,
            },
        )
    }
}

/// The write half of a split [`ControlStream`].
#[derive(Debug)]
pub struct ControlWriter {
    send: quinn::SendStream,
}

impl ControlWriter {
    /// Frame and send a control-message payload.
    ///
    /// # Errors
    /// If the stream write fails.
    pub async fn send(&mut self, payload: &[u8]) -> Result<(), NetError> {
        write_framed(&mut self.send, payload).await
    }

    /// Finish the send side cleanly.
    ///
    /// # Errors
    /// Never currently; shaped as `Result` for symmetry.
    pub fn finish(&mut self) -> Result<(), NetError> {
        let _ = self.send.finish();
        Ok(())
    }
}

/// The read half of a split [`ControlStream`].
#[derive(Debug)]
pub struct ControlReader {
    recv: quinn::RecvStream,
    decoder: FrameDecoder,
}

impl ControlReader {
    /// Receive the next control-message payload, or `None` at end of stream.
    ///
    /// # Errors
    /// If the stream read fails or a frame is malformed.
    pub async fn recv(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        read_framed(&mut self.recv, &mut self.decoder).await
    }
}

/// Frame `payload` and write it to a QUIC send stream.
async fn write_framed(send: &mut quinn::SendStream, payload: &[u8]) -> Result<(), NetError> {
    let framed = frame::encode_to_vec(FrameKind::Control, payload);
    send.write_all(&framed)
        .await
        .map_err(|e| NetError::Write(e.to_string()))
}

/// Pull the next complete frame payload from a QUIC recv stream.
async fn read_framed(
    recv: &mut quinn::RecvStream,
    decoder: &mut FrameDecoder,
) -> Result<Option<Vec<u8>>, NetError> {
    loop {
        if let Some((_kind, payload)) = decoder.next_frame()? {
            return Ok(Some(payload));
        }
        let mut buf = [0u8; READ_CHUNK];
        match recv
            .read(&mut buf)
            .await
            .map_err(|e| NetError::Read(e.to_string()))?
        {
            Some(n) if n > 0 => decoder.push(&buf[..n]),
            _ => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loopback_control_roundtrip() {
        let id = tls::self_signed(vec!["localhost".into()]).unwrap();
        let pin = id.pin();
        let server = Server::bind("127.0.0.1:0".parse().unwrap(), &id).unwrap();
        let addr = server.local_addr().unwrap();

        let srv = tokio::spawn(async move {
            let conn = server.accept().await.unwrap().unwrap();
            let mut ctrl = conn.accept_control().await.unwrap();
            // Echo one message back, upper-cased, then finish.
            let msg = ctrl.recv().await.unwrap().unwrap();
            let reply: Vec<u8> = msg.iter().map(u8::to_ascii_uppercase).collect();
            ctrl.send(&reply).await.unwrap();
            ctrl.finish().unwrap();
            // Keep the connection alive until the client has read the reply.
            conn.closed().await;
        });

        let client = Client::new(pin).unwrap();
        let conn = client.connect(addr, "localhost").await.unwrap();
        let mut ctrl = conn.open_control().await.unwrap();
        ctrl.send(b"ping").await.unwrap();
        let reply = ctrl.recv().await.unwrap().unwrap();
        assert_eq!(reply, b"PING");
        conn.close();
        let _ = srv.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wrong_pin_is_rejected() {
        let server_id = tls::self_signed(vec!["localhost".into()]).unwrap();
        let other_id = tls::self_signed(vec!["localhost".into()]).unwrap();
        let server = Server::bind("127.0.0.1:0".parse().unwrap(), &server_id).unwrap();
        let addr = server.local_addr().unwrap();

        tokio::spawn(async move {
            // Accept attempts; the handshake will fail on the client's pin.
            let _ = server.accept().await;
        });

        // Pin the *other* certificate → handshake must fail.
        let client = Client::new(other_id.pin()).unwrap();
        let result = client.connect(addr, "localhost").await;
        assert!(
            result.is_err(),
            "a mismatched certificate pin must be rejected"
        );
    }
}
