//! QUIC endpoints: listening, dialling, and what they are tuned for.
//!
//! [`Server`] binds a UDP socket and hands out [`Incoming`] attempts, each to be
//! accepted in its own task so one slow or hostile peer cannot hold up the
//! others. [`Client`] dials one server, pinning its certificate, and reconnects
//! in zero round trips when the server still remembers it.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quinn::{IdleTimeout, TransportConfig, VarInt};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::connection::{CloseCode, Connection};
use crate::socket::EagerSocket;
use crate::tls::{self, Fingerprint, Identity, Trust};
use crate::{NetError, ServerAddr};

/// A connection with no traffic at all for this long is considered dead. Short,
/// because coming back is quick and a user should soon know they are talking to
/// nobody.
const IDLE_TIMEOUT: Duration = Duration::from_secs(12);

/// The client sends something at least this often, which keeps the connection —
/// and the hole in any NAT on the way — open. Three may be lost in a row.
const KEEP_ALIVE: Duration = Duration::from_millis(3500);

/// Time allowed for a handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Head start given to each address before also trying the next one.
const STAGGER: Duration = Duration::from_millis(300);

/// Datagrams kept per connection, waiting to leave or to be read. Real-time media
/// older than this is worthless, so the oldest are dropped.
pub(crate) const DATAGRAM_BUFFER: usize = 512 * 1024;

/// Room asked for what arrives while the program is busy: a picture of a shared screen
/// takes hundreds of packets. Systems give less if they see fit; even then, Linux gives
/// twice its usual. A server needs more (see [`EagerSocket`]).
const SOCKET_ROOM: usize = 4 * 1024 * 1024;

/// How much unread stream data a peer may have in flight towards us.
const STREAM_WINDOW: u32 = 1024 * 1024;
const CONNECTION_WINDOW: u32 = 4 * 1024 * 1024;

fn transport(keep_alive: Option<Duration>, uni_streams: u32, bi_streams: u32) -> TransportConfig {
    let mut t = TransportConfig::default();
    t.max_idle_timeout(IdleTimeout::try_from(IDLE_TIMEOUT).ok())
        .keep_alive_interval(keep_alive)
        .max_concurrent_uni_streams(VarInt::from_u32(uni_streams))
        .max_concurrent_bidi_streams(VarInt::from_u32(bi_streams))
        .stream_receive_window(VarInt::from_u32(STREAM_WINDOW))
        .receive_window(VarInt::from_u32(CONNECTION_WINDOW))
        .datagram_receive_buffer_size(Some(DATAGRAM_BUFFER))
        .datagram_send_buffer_size(DATAGRAM_BUFFER);
    t
}

/// Open a socket at `addr`, and speak QUIC over it.
fn open(
    addr: SocketAddr,
    config: quinn::EndpointConfig,
    server: Option<quinn::ServerConfig>,
) -> Result<quinn::Endpoint, NetError> {
    let socket = UdpSocket::bind(addr)?;
    // It works with less.
    let _ = socket2::SockRef::from(&socket).set_recv_buffer_size(SOCKET_ROOM);
    let runtime =
        quinn::default_runtime().ok_or_else(|| std::io::Error::other("no async runtime found"))?;
    if server.is_none() {
        return Ok(quinn::Endpoint::new(config, server, socket, runtime)?);
    }
    let socket = Arc::new(EagerSocket::new(socket)?);
    Ok(quinn::Endpoint::new_with_abstract_socket(
        config, server, socket, runtime,
    )?)
}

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
    pub fn bind(addr: SocketAddr, id: &Identity) -> Result<Self, NetError> {
        let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls::server_crypto(id)?));
        // One control stream, and no data stream until the peer has logged in
        // (see `Connection::allow_data_streams`).
        config.transport_config(Arc::new(transport(None, 0, 1)));
        let endpoint = open(addr, tls::lasting_endpoint(id)?, Some(config))?;
        Ok(Self { endpoint })
    }

    /// The bound local address (useful when binding to port 0).
    ///
    /// # Errors
    /// If the address cannot be read.
    pub fn local_addr(&self) -> Result<SocketAddr, NetError> {
        Ok(self.endpoint.local_addr()?)
    }

    /// How many connections are open or being opened.
    #[must_use]
    pub fn open_connections(&self) -> usize {
        self.endpoint.open_connections()
    }

    /// The next connection attempt, or `None` once the endpoint is closed.
    /// Returns before any handshake: accept each attempt in its own task.
    pub async fn accept(&self) -> Option<Incoming> {
        self.endpoint.accept().await.map(Incoming)
    }

    /// Tell every peer we are stopping, and give the message a moment to leave.
    pub async fn shutdown(&self) {
        self.endpoint.close(CloseCode::Shutdown.into(), b"shutdown");
        let _ = timeout(Duration::from_secs(2), self.endpoint.wait_idle()).await;
    }
}

/// Someone trying to connect.
#[derive(Debug)]
pub struct Incoming(quinn::Incoming);

impl Incoming {
    /// The claimed source address — possibly forged unless
    /// [`Incoming::is_validated`].
    #[must_use]
    pub fn remote_address(&self) -> SocketAddr {
        self.0.remote_address()
    }

    /// Whether the peer has proven it receives traffic at its address.
    #[must_use]
    pub fn is_validated(&self) -> bool {
        self.0.remote_address_validated()
    }

    /// Ask the peer to prove its address before we spend anything on it. Costs
    /// honest peers one round trip; use it when under load.
    pub fn demand_proof(self) {
        if self.0.may_retry() {
            let _ = self.0.retry();
        } else {
            self.0.refuse();
        }
    }

    /// Turn the peer away.
    pub fn refuse(self) {
        self.0.refuse();
    }

    /// Accept the connection. It is usable at once, **before** the handshake
    /// completes: until [`Handshake::completed`] says so, what it delivers could
    /// be a replay and must not change any state.
    ///
    /// # Errors
    /// If the attempt is already dead.
    pub fn accept(self) -> Result<(Connection, Handshake), NetError> {
        match self.0.accept()?.into_0rtt() {
            Ok((conn, done)) => {
                let conn = Connection::new(conn);
                Ok((conn.clone(), Handshake { conn, done }))
            }
            // quinn always grants this to servers.
            Err(_) => Err(NetError::Tls("early connection refused".into())),
        }
    }
}

/// A server-side handshake in progress.
pub struct Handshake {
    conn: Connection,
    done: quinn::ZeroRttAccepted,
}

impl std::fmt::Debug for Handshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Handshake").field(&self.conn).finish()
    }
}

impl Handshake {
    /// Wait for the handshake to finish; `false` means it failed or took too
    /// long and the connection is dead.
    pub async fn completed(self) -> bool {
        if timeout(HANDSHAKE_TIMEOUT, self.done).await.is_err() {
            self.conn.close(CloseCode::Protocol);
            return false;
        }
        // The future resolves on failure too, after recording why.
        self.conn.is_open()
    }
}

/// Whether data sent before the handshake completed was taken into account.
pub struct EarlyData(quinn::ZeroRttAccepted);

impl std::fmt::Debug for EarlyData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EarlyData")
    }
}

impl EarlyData {
    /// Resolves with the handshake. On `false` the server saw nothing of what
    /// was sent early: streams must be reopened and messages sent again.
    pub async fn accepted(self) -> bool {
        self.0.await
    }
}

/// A freshly dialled connection.
#[derive(Debug)]
pub struct Dialed {
    /// The connection, ready to use.
    pub connection: Connection,
    /// Set if the connection was opened in zero round trips; see [`EarlyData`].
    pub early: Option<EarlyData>,
}

/// Dials one server, whose certificate it pins.
#[derive(Debug)]
pub struct Client {
    config: quinn::ClientConfig,
    patience: Duration,
    v4: Mutex<Option<quinn::Endpoint>>,
    v6: Mutex<Option<quinn::Endpoint>>,
    /// The address that last worked, for zero-round-trip reconnection.
    last_good: Mutex<Option<SocketAddr>>,
}

impl Client {
    /// A client that accepts exactly the certificate with fingerprint `pin`.
    ///
    /// # Errors
    /// If the TLS config is invalid.
    pub fn new(pin: Fingerprint) -> Result<Self, NetError> {
        Self::with_trust(Trust::Pinned(pin))
    }

    fn with_trust(trust: Trust) -> Result<Self, NetError> {
        let mut config = quinn::ClientConfig::new(Arc::new(tls::client_crypto(trust)?));
        config.transport_config(Arc::new(transport(Some(KEEP_ALIVE), 16, 0)));
        Ok(Self {
            config,
            patience: HANDSHAKE_TIMEOUT,
            v4: Mutex::new(None),
            v6: Mutex::new(None),
            last_good: Mutex::new(None),
        })
    }

    /// Wait at most this long for a server to answer (10 s unless changed).
    #[must_use]
    pub fn with_patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    /// Learn the fingerprint of the server at `target`, proving it holds the
    /// matching key, without sending it anything. The result is only as
    /// trustworthy as the network: show it to the user before pinning it.
    ///
    /// # Errors
    /// If the server cannot be reached.
    pub async fn probe(target: &ServerAddr) -> Result<Fingerprint, NetError> {
        let seen = Arc::new(Mutex::new(None));
        let client = Self::with_trust(Trust::Learn(seen.clone()))?;
        let dialed = client.connect(target).await?;
        dialed.connection.close(CloseCode::Normal);
        client.shutdown().await;
        let fp = *seen.lock().unwrap_or_else(|p| p.into_inner());
        fp.ok_or_else(|| NetError::Tls("no certificate presented".into()))
    }

    /// Connect to `target`: in zero round trips where possible, otherwise by
    /// trying each of its addresses, a little apart, and keeping the first to
    /// answer.
    ///
    /// # Errors
    /// If no address answers, or the certificate is not the pinned one.
    pub async fn connect(&self, target: &ServerAddr) -> Result<Dialed, NetError> {
        let last_good = *lock(&self.last_good);
        if let Some(addr) = last_good {
            let connecting = self.endpoint_for(addr)?.connect_with(
                self.config.clone(),
                addr,
                &sni(&target.host),
            )?;
            if let Ok((conn, accepted)) = connecting.into_0rtt() {
                return Ok(Dialed {
                    connection: Connection::new(conn),
                    early: Some(EarlyData(accepted)),
                });
            }
        }

        let mut addrs = target.resolve().await?;
        // Prefer what worked last time.
        addrs.sort_by_key(|a| Some(*a) != last_good);
        let mut race = JoinSet::new();
        for (i, addr) in (0u32..).zip(addrs) {
            let endpoint = self.endpoint_for(addr);
            let (config, host) = (self.config.clone(), sni(&target.host));
            let patience = self.patience;
            race.spawn(async move {
                tokio::time::sleep(STAGGER * i).await;
                let result = match endpoint.and_then(|e| Ok(e.connect_with(config, addr, &host)?)) {
                    Ok(connecting) => handshake(connecting, patience).await,
                    Err(e) => Err(e),
                };
                (addr, result)
            });
        }
        let mut failure = None;
        while let Some(done) = race.join_next().await {
            match done {
                Ok((addr, Ok(connection))) => {
                    *lock(&self.last_good) = Some(addr);
                    return Ok(Dialed {
                        connection,
                        early: None,
                    });
                }
                Ok((_, Err(e))) => {
                    // A certificate or version problem says more than a timeout.
                    if failure.is_none() || e.is_decisive() {
                        failure = Some(e);
                    }
                }
                Err(_) => {}
            }
        }
        Err(failure.unwrap_or(NetError::Timeout))
    }

    /// Forget the remembered address, so the next connection does a full
    /// handshake (after a zero-round-trip attempt went unanswered).
    pub fn forget_route(&self) {
        *lock(&self.last_good) = None;
    }

    /// Close every connection, letting the goodbye reach the server.
    pub async fn shutdown(&self) {
        let endpoints: Vec<_> = [&self.v4, &self.v6]
            .into_iter()
            .filter_map(|e| lock(e).clone())
            .collect();
        for e in endpoints {
            e.close(CloseCode::Normal.into(), b"bye");
            let _ = timeout(Duration::from_millis(500), e.wait_idle()).await;
        }
    }

    /// The endpoint of `addr`'s family, created on first use.
    fn endpoint_for(&self, addr: SocketAddr) -> Result<quinn::Endpoint, NetError> {
        let (slot, any) = if addr.is_ipv4() {
            (&self.v4, SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
        } else {
            (&self.v6, SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)))
        };
        let mut slot = lock(slot);
        if let Some(e) = &*slot {
            return Ok(e.clone());
        }
        let endpoint = open(any, quinn::EndpointConfig::default(), None)?;
        *slot = Some(endpoint.clone());
        Ok(endpoint)
    }
}

/// Lock, ignoring poisoning: the guarded values are always whole.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The TLS server name: cosmetic, since the pin is what is enforced, but it must
/// be well formed.
fn sni(host: &str) -> String {
    // A scoped address (`fe80::1%eth0`) is not a legal name.
    host.split('%').next().unwrap_or(host).to_string()
}

async fn handshake(
    connecting: quinn::Connecting,
    patience: Duration,
) -> Result<Connection, NetError> {
    match timeout(patience, connecting).await {
        Ok(Ok(conn)) => Ok(Connection::new(conn)),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Err(NetError::Timeout),
    }
}
