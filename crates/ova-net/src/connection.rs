//! An established connection and what travels on it.
//!
//! Three planes share one QUIC connection:
//!
//! - **control**: one bidirectional stream of length-delimited [`ova_proto`]
//!   frames ([`ControlStream`]), reliable and ordered;
//! - **files**: one unidirectional stream per transfer ([`DataWriter`] /
//!   [`DataReader`]), at lower priority so a big file never delays a message;
//! - **media**: unreliable datagrams, where a late packet is worse than a lost
//!   one.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use ova_proto::frame::{self, FrameDecoder, FrameKind};
use ova_proto::Ticket;
use quinn::VarInt;

use crate::endpoint::DATAGRAM_BUFFER;
use crate::NetError;

/// Read chunk size when pulling from a recv stream.
const READ_CHUNK: usize = 16 * 1024;

/// Priority of file streams relative to the control stream (0).
const DATA_PRIORITY: i32 = -10;

/// Why a connection was closed, as told to the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseCode {
    /// Finished.
    Normal,
    /// The server is stopping or restarting: come back shortly.
    Shutdown,
    /// The peer broke the protocol.
    Protocol,
    /// Too many connections or requests from this address: come back later.
    Busy,
    /// The peer read too slowly and must resynchronise.
    Lagging,
    /// The session was ended from another device.
    SessionEnded,
    /// The connection stayed idle without logging in.
    Unauthenticated,
}

impl CloseCode {
    const ALL: [CloseCode; 7] = [
        CloseCode::Normal,
        CloseCode::Shutdown,
        CloseCode::Protocol,
        CloseCode::Busy,
        CloseCode::Lagging,
        CloseCode::SessionEnded,
        CloseCode::Unauthenticated,
    ];

    fn number(self) -> u32 {
        Self::ALL.iter().position(|c| *c == self).unwrap_or(0) as u32
    }

    /// The code for a number received from the peer.
    #[must_use]
    pub fn from_number(n: u64) -> Option<Self> {
        Self::ALL.get(usize::try_from(n).ok()?).copied()
    }
}

impl From<CloseCode> for VarInt {
    fn from(c: CloseCode) -> Self {
        VarInt::from_u32(c.number())
    }
}

/// An established QUIC connection. Cheap to clone; clones share it.
#[derive(Debug, Clone)]
pub struct Connection(quinn::Connection);

impl Connection {
    pub(crate) fn new(conn: quinn::Connection) -> Self {
        Self(conn)
    }

    /// The peer's address.
    #[must_use]
    pub fn remote_address(&self) -> SocketAddr {
        self.0.remote_address()
    }

    /// Open the control stream (the dialer side).
    ///
    /// # Errors
    /// If the connection is lost.
    pub async fn open_control(&self) -> Result<ControlStream, NetError> {
        let (send, recv) = self.0.open_bi().await?;
        Ok(ControlStream::new(send, recv))
    }

    /// Accept the peer's control stream (the listener side).
    ///
    /// # Errors
    /// If the connection is lost.
    pub async fn accept_control(&self) -> Result<ControlStream, NetError> {
        let (send, recv) = self.0.accept_bi().await?;
        Ok(ControlStream::new(send, recv))
    }

    /// Let the peer have up to `n` file streams open at once (none until this is
    /// called on a server).
    pub fn allow_data_streams(&self, n: u32) {
        self.0.set_max_concurrent_uni_streams(VarInt::from_u32(n));
    }

    /// Open a file stream announcing `ticket`.
    ///
    /// # Errors
    /// If the connection is lost.
    pub async fn open_data(&self, ticket: Ticket) -> Result<DataWriter, NetError> {
        let mut send = self.0.open_uni().await?;
        let _ = send.set_priority(DATA_PRIORITY);
        send.write_all(&ticket.to_be_bytes())
            .await
            .map_err(|e| NetError::Write(e.to_string()))?;
        Ok(DataWriter { send })
    }

    /// Accept the next file stream. Its ticket has not been read yet, so a peer
    /// that opens a stream and stays silent delays nobody.
    ///
    /// # Errors
    /// If the connection is lost.
    pub async fn accept_data(&self) -> Result<DataReader, NetError> {
        Ok(DataReader {
            recv: self.0.accept_uni().await?,
        })
    }

    /// Send one media datagram. Not retransmitted if lost, and dropped in favour
    /// of newer ones when the network cannot keep up.
    ///
    /// # Errors
    /// [`NetError::Datagram`] if it exceeds what the path carries.
    pub fn send_datagram(&self, payload: Bytes) -> Result<(), NetError> {
        self.0
            .send_datagram(payload)
            .map_err(|e| NetError::Datagram(e.to_string()))
    }

    /// Bytes of datagrams handed over that have not left yet.
    #[must_use]
    pub fn datagrams_waiting(&self) -> usize {
        DATAGRAM_BUFFER.saturating_sub(self.0.datagram_send_buffer_space())
    }

    /// Receive the next media datagram from the peer.
    ///
    /// # Errors
    /// [`NetError::Connection`] if the connection closed.
    pub async fn recv_datagram(&self) -> Result<Bytes, NetError> {
        Ok(self.0.read_datagram().await?)
    }

    /// The largest datagram payload the current path accepts, if the peer
    /// supports datagrams at all.
    #[must_use]
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.0.max_datagram_size()
    }

    /// Current estimate of the round-trip time.
    #[must_use]
    pub fn rtt(&self) -> Duration {
        self.0.rtt()
    }

    /// `(sent, lost)` packet counts on this path so far.
    #[must_use]
    pub fn packet_counts(&self) -> (u64, u64) {
        let path = self.0.stats().path;
        (path.sent_packets, path.lost_packets)
    }

    /// Whether the connection is still usable.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.0.close_reason().is_none()
    }

    /// Wait until the connection is closed, returning why.
    pub async fn closed(&self) -> NetError {
        NetError::from(self.0.closed().await)
    }

    /// Close the connection, telling the peer why. Anything still in flight is
    /// lost; see [`ControlWriter::flush`].
    pub fn close(&self, code: CloseCode) {
        self.0.close(code.into(), b"");
    }

    /// A process-unique id, for logging.
    #[must_use]
    pub fn stable_id(&self) -> usize {
        self.0.stable_id()
    }
}

/// The reliable, length-delimited control channel.
#[derive(Debug)]
pub struct ControlStream {
    writer: ControlWriter,
    reader: ControlReader,
}

impl ControlStream {
    fn new(send: quinn::SendStream, recv: quinn::RecvStream) -> Self {
        Self {
            writer: ControlWriter { send },
            reader: ControlReader {
                recv,
                decoder: FrameDecoder::new(),
            },
        }
    }

    /// Frame and send a control-message payload.
    ///
    /// # Errors
    /// If the stream write fails.
    pub async fn send(&mut self, payload: &[u8]) -> Result<(), NetError> {
        self.writer.send(payload).await
    }

    /// Receive the next control-message payload, or `None` at end of stream.
    ///
    /// # Errors
    /// If the stream read fails or a frame is malformed.
    pub async fn recv(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        self.reader.recv().await
    }

    /// Split into independent read and write halves, so one task can read
    /// while another writes.
    #[must_use]
    pub fn into_split(self) -> (ControlWriter, ControlReader) {
        (self.writer, self.reader)
    }
}

/// The write half of a [`ControlStream`].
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
        let framed = frame::encode_to_vec(FrameKind::Control, payload);
        self.send
            .write_all(&framed)
            .await
            .map_err(|e| NetError::Write(e.to_string()))
    }

    /// Say nothing more will be sent, and wait (within reason) until the peer
    /// has received everything.
    pub async fn flush(mut self) {
        if self.send.finish().is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.send.stopped()).await;
        }
    }
}

/// The read half of a [`ControlStream`].
#[derive(Debug)]
pub struct ControlReader {
    recv: quinn::RecvStream,
    decoder: FrameDecoder,
}

impl ControlReader {
    /// Refuse frames longer than `max` bytes from now on.
    pub fn set_max_frame(&mut self, max: u32) {
        self.decoder.set_max_len(max);
    }

    /// Receive the next control-message payload, or `None` at end of stream.
    /// Cancel-safe: dropping the future loses nothing.
    ///
    /// # Errors
    /// If the stream read fails or a frame is malformed.
    pub async fn recv(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        loop {
            if let Some((_kind, payload)) = self.decoder.next_frame()? {
                return Ok(Some(payload));
            }
            match self.recv.read_chunk(READ_CHUNK, true).await {
                Ok(Some(chunk)) => self.decoder.push(&chunk.bytes),
                Ok(None) => return Ok(None),
                Err(e) => return Err(NetError::Read(e.to_string())),
            }
        }
    }
}

/// The sending side of one file transfer.
#[derive(Debug)]
pub struct DataWriter {
    send: quinn::SendStream,
}

impl DataWriter {
    /// Send a piece of the file. Waits when the peer reads slowly.
    ///
    /// # Errors
    /// If the peer refused the transfer or the connection is lost.
    pub async fn write(&mut self, piece: Bytes) -> Result<(), NetError> {
        self.send
            .write_chunk(piece)
            .await
            .map_err(|e| NetError::Write(e.to_string()))
    }

    /// Declare the file complete and wait until the peer has all of it.
    ///
    /// # Errors
    /// If the peer refused the transfer or the connection is lost.
    pub async fn finish(mut self) -> Result<(), NetError> {
        self.send
            .finish()
            .map_err(|e| NetError::Write(e.to_string()))?;
        match self.send.stopped().await {
            Ok(None) => Ok(()),
            Ok(Some(_)) => Err(NetError::Write("transfer refused".into())),
            Err(e) => Err(NetError::Write(e.to_string())),
        }
    }

    /// Give up: the peer sees an error rather than a short file.
    pub fn abort(mut self) {
        let _ = self.send.reset(VarInt::from_u32(1));
    }
}

/// The receiving side of one file transfer.
#[derive(Debug)]
pub struct DataReader {
    recv: quinn::RecvStream,
}

impl DataReader {
    /// Read the ticket that opens the stream.
    ///
    /// # Errors
    /// If the stream ends or fails first.
    pub async fn ticket(&mut self) -> Result<Ticket, NetError> {
        let mut buf = [0u8; 8];
        self.recv
            .read_exact(&mut buf)
            .await
            .map_err(|e| NetError::Read(e.to_string()))?;
        Ok(Ticket::from_be_bytes(buf))
    }

    /// The next piece of the file, or `None` once complete.
    ///
    /// # Errors
    /// If the sender gave up or the connection is lost.
    pub async fn read(&mut self) -> Result<Option<Bytes>, NetError> {
        self.recv
            .read_chunk(64 * 1024, true)
            .await
            .map(|c| c.map(|c| c.bytes))
            .map_err(|e| NetError::Read(e.to_string()))
    }

    /// Refuse the rest of the transfer.
    pub fn refuse(mut self) {
        let _ = self.recv.stop(VarInt::from_u32(1));
    }
}
