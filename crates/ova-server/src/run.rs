//! The connection runtime: accept QUIC connections and carry each one.
//!
//! Each connection gets its own task, which reads requests one at a time and
//! hands them to the [`Service`]. Around it, helper tasks drain the connection's
//! [`LinkEnd`](crate::hub::LinkEnd): messages, media datagrams, and files on
//! their own streams. When the main task ends, the helpers end with it.
//!
//! Protection against floods starts here, before any request is read: a cap on
//! connections per network and overall, proof of address when busy, small frames
//! until login, a steady pace for requests, and no lingering without logging in.

use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use ova_net::{
    CloseCode, Connection, ControlReader, ControlWriter, Handshake, Incoming, Server, VideoQueue,
};
use ova_proto::{decode_payload, encode_payload, ClientFrame, ServerFrameRef};
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::task::JoinSet;

use crate::error::ServerError;
use crate::hub::{Download, Link, Outgoing};
use crate::limits::network_of;
use crate::service::{ConnState, Service};

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

/// Connections above which newcomers must prove their address is theirs.
const BUSY: usize = 256;

/// Largest request accepted before login: nothing legitimate comes close.
const SMALL_FRAME: u32 = 64 * 1024;

/// Largest request accepted after login: an inline attachment fits.
const LARGE_FRAME: u32 = 1024 * 1024;

/// How long a new connection may take to open its control stream.
const OPENING: Duration = Duration::from_secs(15);

/// How long a connection may stay without logging in: enough to fetch a code
/// from a mailbox.
const ANONYMOUS_LIFETIME: Duration = Duration::from_secs(15 * 60);

/// Requests a connection may send at once, then per second.
const REQUEST_BURST: f64 = 200.0;
const REQUESTS_PER_SECOND: f64 = 50.0;

/// File transfers per connection, in each direction.
const PARALLEL_TRANSFERS: u32 = 4;

/// Pause between two rounds of housekeeping.
const HOUSEKEEPING: Duration = Duration::from_secs(3600);

/// How long stopping may take.
const FAREWELL: Duration = Duration::from_secs(3);

/// How many connections to accept.
#[derive(Debug, Clone, Copy)]
pub struct Capacity {
    /// Overall.
    pub total: usize,
    /// From one network (an IPv4 address or IPv6 /64): a home, a school, …
    pub per_network: usize,
}

impl Default for Capacity {
    fn default() -> Self {
        Self {
            total: 4096,
            per_network: 64,
        }
    }
}

/// Serve connections until `stop` resolves, then say goodbye to everyone.
///
/// # Errors
/// If the socket is lost: whoever watches over the server should start it again.
pub async fn serve(
    server: Server,
    service: Service,
    capacity: Capacity,
    stop: impl Future<Output = ()>,
) -> Result<(), ServerError> {
    let gate = Gate::new(capacity);
    let mut connections = JoinSet::new();
    let mut chores = tokio::time::interval(HOUSEKEEPING);
    tokio::pin!(stop);
    let end = loop {
        tokio::select! {
            () = &mut stop => break Ok(()),
            _ = chores.tick() => {
                let service = service.clone();
                tokio::spawn(async move { service.housekeeping().await });
            }
            incoming = server.accept() => {
                let Some(incoming) = incoming else { break Err(ServerError::SocketLost) };
                if !incoming.is_validated() && gate.is_busy() {
                    incoming.demand_proof();
                    continue;
                }
                let network = network_of(incoming.remote_address().ip());
                let Some(place) = gate.enter(network) else {
                    tracing::debug!(%network, "trop de connexions : refusée");
                    incoming.refuse();
                    continue;
                };
                connections.spawn(serve_connection(incoming, service.clone(), place));
            }
            // Collect finished connections as they end.
            Some(_) = connections.join_next() => {}
        }
    };
    service.close_all();
    let everyone_left = async { while connections.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(FAREWELL, everyone_left).await;
    server.shutdown().await;
    end
}

/// Counts connections.
#[derive(Debug, Clone)]
struct Gate {
    capacity: Capacity,
    present: Arc<Mutex<HashMap<IpAddr, usize>>>,
    total: Arc<Semaphore>,
}

/// One connection's place; dropping it frees the place.
#[derive(Debug)]
struct Place {
    gate: Gate,
    network: IpAddr,
    _total: tokio::sync::OwnedSemaphorePermit,
}

impl Gate {
    fn new(capacity: Capacity) -> Self {
        Self {
            capacity,
            present: Arc::default(),
            total: Arc::new(Semaphore::new(capacity.total)),
        }
    }

    fn is_busy(&self) -> bool {
        self.total.available_permits() + BUSY.min(self.capacity.total / 2) < self.capacity.total
    }

    fn enter(&self, network: IpAddr) -> Option<Place> {
        let total = self.total.clone().try_acquire_owned().ok()?;
        let mut g = self.present.lock().unwrap_or_else(|p| p.into_inner());
        let here = g.entry(network).or_default();
        if *here >= self.capacity.per_network {
            return None;
        }
        *here += 1;
        Some(Place {
            gate: self.clone(),
            network,
            _total: total,
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut g = self.gate.present.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(here) = g.get_mut(&self.network) {
            *here -= 1;
            if *here == 0 {
                g.remove(&self.network);
            }
        }
    }
}

/// Slows down a client that sends requests without pause.
#[derive(Debug)]
struct Pace {
    tokens: f64,
    last: Instant,
}

impl Pace {
    fn new() -> Self {
        Self {
            tokens: REQUEST_BURST,
            last: Instant::now(),
        }
    }

    /// How long to wait before processing one more request, received `now`.
    fn turn(&mut self, now: Instant) -> Duration {
        let regained = now.duration_since(self.last).as_secs_f64() * REQUESTS_PER_SECOND;
        self.tokens = (self.tokens + regained).min(REQUEST_BURST) - 1.0;
        self.last = now;
        Duration::from_secs_f64((-self.tokens).max(0.0) / REQUESTS_PER_SECOND)
    }
}

/// Serve one connection to completion.
async fn serve_connection(incoming: Incoming, service: Service, _place: Place) {
    let id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (conn, handshake) = match incoming.accept() {
        Ok(accepted) => accepted,
        Err(e) => {
            tracing::debug!(id, "connexion refusée : {e}");
            return;
        }
    };
    let control = match tokio::time::timeout(OPENING, conn.accept_control()).await {
        Ok(Ok(control)) => control,
        Ok(Err(e)) => {
            tracing::debug!(id, "connexion abandonnée : {e}");
            return;
        }
        Err(_) => {
            conn.close(CloseCode::Protocol);
            return;
        }
    };
    let (writer, mut reader) = control.into_split();
    reader.set_max_frame(SMALL_FRAME);

    let (link, end) = Link::new(id);
    let mut state = service.connect(link.clone(), conn.remote_address().ip());
    let mut helpers = JoinSet::new();
    let writing = tokio::spawn(write_messages(writer, end.messages));
    helpers.spawn(write_voice(conn.clone(), end.voice));
    helpers.spawn(write_video(conn.clone(), end.video));
    helpers.spawn(send_files(conn.clone(), service.clone(), end.downloads));

    let code = Requests {
        conn: &conn,
        service: &service,
        link: &link,
        helpers: &mut helpers,
        close: end.close,
    }
    .read(handshake, &mut reader, &mut state)
    .await;

    service.disconnect(&mut state).await;
    // With the last links gone, the writer finishes what is queued and stops.
    helpers.shutdown().await;
    drop((state, link));
    let _ = tokio::time::timeout(FAREWELL, writing).await;
    conn.close(code);
    tracing::debug!(id, ?code, "connexion terminée");
}

/// The main loop of a connection.
struct Requests<'a> {
    conn: &'a Connection,
    service: &'a Service,
    link: &'a Link,
    helpers: &'a mut JoinSet<()>,
    close: watch::Receiver<Option<CloseCode>>,
}

impl Requests<'_> {
    /// Read and process requests until the peer leaves, misbehaves, or the
    /// server wants it gone. Returns why the connection should be closed.
    async fn read(
        mut self,
        handshake: Handshake,
        reader: &mut ControlReader,
        state: &mut ConnState,
    ) -> CloseCode {
        let mut handshake = Some(handshake);
        let mut pace = Pace::new();
        let mut deadline = tokio::time::Instant::now() + ANONYMOUS_LIFETIME;
        let (mut logged_in, mut opened) = (false, false);
        loop {
            // Only the wait for a request can be interrupted. Once begun, a
            // request runs to its end: half of one (say, a ban written but not
            // yet applied) must not exist.
            let received = tokio::select! {
                code = self.close.wait_for(Option::is_some) => {
                    return code.ok().and_then(|c| *c).unwrap_or(CloseCode::Normal);
                }
                () = tokio::time::sleep_until(deadline), if !logged_in => {
                    return CloseCode::Unauthenticated;
                }
                received = reader.recv() => received,
            };
            let payload = match received {
                Ok(Some(payload)) => payload,
                Ok(None) => return CloseCode::Normal,
                Err(e) => {
                    tracing::debug!(id = self.link.id(), "lecture interrompue : {e}");
                    return CloseCode::Protocol;
                }
            };
            let Ok(frame) = decode_payload::<ClientFrame>(&payload) else {
                tracing::debug!(id = self.link.id(), "requête illisible");
                return CloseCode::Protocol;
            };
            // Until the handshake completes, a request may be a replayed copy:
            // only those that change nothing are processed.
            if !frame.msg.is_replay_safe() {
                if let Some(handshake) = handshake.take() {
                    if !handshake.completed().await {
                        return CloseCode::Protocol;
                    }
                }
            }
            let wait = pace.turn(Instant::now());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            self.service.handle(state, frame).await;

            if logged_in && !state.is_authenticated() {
                deadline = tokio::time::Instant::now() + ANONYMOUS_LIFETIME;
            }
            logged_in = state.is_authenticated();
            if logged_in && !opened {
                opened = true;
                reader.set_max_frame(LARGE_FRAME);
                self.open_to_media(state);
            }
        }
    }

    /// After login: accept media and files.
    fn open_to_media(&mut self, state: &ConnState) {
        self.conn.allow_data_streams(PARALLEL_TRANSFERS);
        self.helpers.spawn(read_media(
            self.conn.clone(),
            self.service.clone(),
            self.link.id(),
        ));
        self.helpers.spawn(receive_files(
            self.conn.clone(),
            self.service.clone(),
            state.files().clone(),
            self.link.clone(),
        ));
    }
}

async fn write_messages(mut writer: ControlWriter, mut messages: mpsc::Receiver<Outgoing>) {
    while let Some(out) = messages.recv().await {
        let frame = ServerFrameRef {
            re: out.re,
            msg: &out.msg,
        };
        match encode_payload(&frame) {
            Ok(bytes) => {
                if writer.send(&bytes).await.is_err() {
                    return;
                }
            }
            Err(e) => tracing::error!("message impossible à encoder : {e}"),
        }
    }
    writer.flush().await;
}

async fn write_voice(conn: Connection, mut voice: mpsc::Receiver<Bytes>) {
    while let Some(datagram) = voice.recv().await {
        // Best effort: what the network cannot take now is worthless later.
        let _ = conn.send_datagram(datagram);
    }
}

async fn write_video(conn: Connection, video: Arc<VideoQueue>) {
    video.send_on(&conn).await;
}

async fn read_media(conn: Connection, service: Service, id: u64) {
    while let Ok(datagram) = conn.recv_datagram().await {
        service.relay_media(id, &datagram);
    }
}

async fn receive_files(
    conn: Connection,
    service: Service,
    files: Arc<crate::service::ConnFiles>,
    link: Link,
) {
    let mut transfers = JoinSet::new();
    loop {
        tokio::select! {
            data = conn.accept_data() => {
                let Ok(data) = data else { return };
                let (service, files, link) = (service.clone(), files.clone(), link.clone());
                transfers.spawn(async move { service.receive_upload(&files, &link, data).await });
            }
            Some(_) = transfers.join_next() => {}
        }
    }
}

async fn send_files(conn: Connection, service: Service, mut downloads: mpsc::Receiver<Download>) {
    let slots = Arc::new(Semaphore::new(PARALLEL_TRANSFERS as usize));
    let mut transfers = JoinSet::new();
    while let Some(download) = downloads.recv().await {
        let Ok(slot) = slots.clone().acquire_owned().await else {
            return;
        };
        while transfers.try_join_next().is_some() {}
        let (conn, service) = (conn.clone(), service.clone());
        transfers.spawn(async move {
            send_file(&conn, &service, &download).await;
            drop(slot);
        });
    }
    while transfers.join_next().await.is_some() {}
}

/// Stream a stored file, a few pieces ahead of the network.
async fn send_file(conn: &Connection, service: &Service, download: &Download) {
    let Ok(mut stream) = conn.open_data(download.ticket).await else {
        return;
    };
    let (tx, mut pieces) = mpsc::channel::<std::io::Result<Bytes>>(4);
    let (service, hash) = (service.clone(), download.hash.clone());
    tokio::task::spawn_blocking(move || {
        let mut file = match service.open_download(&hash) {
            Ok(file) => file,
            Err(e) => {
                let _ = tx.blocking_send(Err(std::io::Error::other(e)));
                return;
            }
        };
        loop {
            let mut piece = vec![0; 64 * 1024];
            let read = file.read(&mut piece).map(|n| {
                piece.truncate(n);
                Bytes::from(piece)
            });
            let last = !matches!(&read, Ok(p) if !p.is_empty());
            if tx.blocking_send(read).is_err() || last {
                return;
            }
        }
    });
    while let Some(piece) = pieces.recv().await {
        match piece {
            Ok(piece) if piece.is_empty() => {
                let _ = stream.finish().await;
                return;
            }
            Ok(piece) => {
                if stream.write(piece).await.is_err() {
                    return; // the client changed its mind
                }
            }
            Err(e) => {
                tracing::error!("lecture d'un fichier impossible : {e}");
                break;
            }
        }
    }
    stream.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_counts_per_network_and_overall() {
        let gate = Gate::new(Capacity {
            total: 3,
            per_network: 2,
        });
        let (a, b): (IpAddr, IpAddr) = ("10.0.0.1".parse().unwrap(), "10.0.0.2".parse().unwrap());
        let first = gate.enter(a).unwrap();
        let _second = gate.enter(a).unwrap();
        assert!(gate.enter(a).is_none(), "one network cannot take it all");
        let _third = gate.enter(b).unwrap();
        assert!(gate.enter(b).is_none(), "full");
        drop(first);
        assert!(
            gate.enter(a).is_some(),
            "a place freed is a place available"
        );
        assert!(gate.is_busy());
    }

    #[test]
    fn requests_settle_to_a_steady_pace() {
        let mut pace = Pace::new();
        let mut now = pace.last;
        for _ in 0..REQUEST_BURST as usize {
            assert_eq!(pace.turn(now), Duration::ZERO, "a burst passes freely");
        }
        let start = now;
        for _ in 0..100 {
            now += pace.turn(now);
        }
        let per_second = 100.0 / (now - start).as_secs_f64();
        assert!(
            (per_second - REQUESTS_PER_SECOND).abs() < 1.0,
            "{per_second}"
        );
        now += Duration::from_secs(60);
        assert_eq!(pace.turn(now), Duration::ZERO, "rest is rewarded");
    }
}
