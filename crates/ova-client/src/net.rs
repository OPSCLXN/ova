//! Client transport: a pinned QUIC endpoint and a live [`Session`].
//!
//! [`Transport`] holds the client endpoint and the server's pinned certificate;
//! it can open a fresh [`Session`] at any time (the basis of reconnection).
//! A `Session` owns one control stream, split into a background **writer** task
//! (drains queued [`ClientMsg`]s to the wire) and a **reader** task (decodes
//! [`ServerMsg`]s into an inbox). The application is an event loop over
//! [`Session::recv`]: both direct replies and server pushes (new messages,
//! presence) arrive on the same ordered stream, which matches how a TUI
//! consumes them.

use std::net::SocketAddr;

use ova_net::{Client, Connection};
use ova_proto::{decode_payload, encode_payload, ClientMsg, ServerMsg};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Capacity of the client's in/out queues.
const QUEUE: usize = 256;

/// Errors from the client transport.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Transport failure.
    #[error(transparent)]
    Net(#[from] ova_net::NetError),
    /// Encoding/decoding failure.
    #[error("protocol: {0}")]
    Proto(#[from] ova_proto::ProtoError),
    /// The session's stream has closed.
    #[error("connection closed")]
    Closed,
}

/// A reusable client endpoint pinned to one server.
#[derive(Debug)]
pub struct Transport {
    client: Client,
    addr: SocketAddr,
    server_name: String,
}

impl Transport {
    /// Create a transport that will dial `addr` (offering `server_name` for
    /// SNI) and pin exactly `pin_cert_der`.
    ///
    /// # Errors
    /// If the client endpoint cannot be created.
    pub fn new(
        addr: SocketAddr,
        server_name: impl Into<String>,
        pin_cert_der: Vec<u8>,
    ) -> Result<Self, ClientError> {
        Ok(Self {
            client: Client::new(pin_cert_der)?,
            addr,
            server_name: server_name.into(),
        })
    }

    /// Open a fresh session to the server.
    ///
    /// # Errors
    /// If the connection or its control stream cannot be established.
    pub async fn connect(&self) -> Result<Session, ClientError> {
        let conn = self.client.connect(self.addr, &self.server_name).await?;
        Session::start(conn).await
    }
}

/// One live session over a control stream.
#[derive(Debug)]
pub struct Session {
    conn: Connection,
    out_tx: mpsc::Sender<ClientMsg>,
    in_rx: mpsc::Receiver<ServerMsg>,
    writer: JoinHandle<()>,
    reader: JoinHandle<()>,
}

impl Session {
    async fn start(conn: Connection) -> Result<Self, ClientError> {
        let ctrl = conn.open_control().await?;
        let (mut w, mut r) = ctrl.into_split();
        let (out_tx, mut out_rx) = mpsc::channel::<ClientMsg>(QUEUE);
        let (in_tx, in_rx) = mpsc::channel::<ServerMsg>(QUEUE);

        let writer = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                match encode_payload(&msg) {
                    Ok(bytes) => {
                        if w.send(&bytes).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = w.finish();
        });

        let reader = tokio::spawn(async move {
            while let Ok(Some(payload)) = r.recv().await {
                match decode_payload::<ServerMsg>(&payload) {
                    Ok(msg) => {
                        if in_tx.send(msg).await.is_err() {
                            break; // application dropped the session
                        }
                    }
                    Err(_) => break, // malformed frame: give up on this stream
                }
            }
        });

        Ok(Self {
            conn,
            out_tx,
            in_rx,
            writer,
            reader,
        })
    }

    /// Enqueue a message to the server.
    ///
    /// # Errors
    /// If the session has closed.
    pub async fn send(&self, msg: ClientMsg) -> Result<(), ClientError> {
        self.out_tx.send(msg).await.map_err(|_| ClientError::Closed)
    }

    /// Await the next server message (reply or push), or `None` when the
    /// session ends.
    pub async fn recv(&mut self) -> Option<ServerMsg> {
        self.in_rx.recv().await
    }

    /// Send a message then await the very next reply.
    ///
    /// Only use this during the pre-login handshake, when the server sends no
    /// unsolicited pushes; afterwards use [`Session::recv`] or
    /// [`Session::recv_until`].
    ///
    /// # Errors
    /// If the session closes before a reply arrives.
    pub async fn request(&mut self, msg: ClientMsg) -> Result<ServerMsg, ClientError> {
        self.send(msg).await?;
        self.recv().await.ok_or(ClientError::Closed)
    }

    /// Receive until a message satisfies `pred`, collecting the ones skipped
    /// (e.g. presence pushes) into `skipped`. Returns `None` if the session
    /// ends first.
    pub async fn recv_until<F>(
        &mut self,
        pred: F,
        skipped: &mut Vec<ServerMsg>,
    ) -> Option<ServerMsg>
    where
        F: Fn(&ServerMsg) -> bool,
    {
        while let Some(m) = self.recv().await {
            if pred(&m) {
                return Some(m);
            }
            skipped.push(m);
        }
        None
    }

    /// Send one media datagram over the voice/media plane (unreliable and
    /// unordered — exactly what real-time audio wants, since a late packet is
    /// worse than a lost one).
    ///
    /// # Errors
    /// If the datagram cannot be queued (too large for the path, or the peer
    /// disabled datagrams).
    pub fn send_datagram(&self, payload: Vec<u8>) -> Result<(), ClientError> {
        self.conn.send_datagram(payload)?;
        Ok(())
    }

    /// Await the next inbound media datagram (e.g. relayed voice).
    ///
    /// # Errors
    /// If the connection closed.
    pub async fn recv_datagram(&self) -> Result<Vec<u8>, ClientError> {
        Ok(self.conn.recv_datagram().await?)
    }

    /// The server's address.
    #[must_use]
    pub fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    /// Close the session and stop its background tasks.
    pub fn close(self) {
        self.conn.close();
        self.writer.abort();
        self.reader.abort();
    }
}
