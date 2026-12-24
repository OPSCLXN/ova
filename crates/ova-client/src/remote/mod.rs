//! The link to the server: connecting, staying connected, asking, listening.
//!
//! [`Remote::start`] hands the connection to a background task that keeps it
//! alive for as long as the program runs: it reconnects by itself, waits a
//! little longer after each failure, resumes the session, and fetches the whole
//! state again — so that nothing missed while offline stays missing.
//!
//! The user interface talks to it without ever waiting: [`Remote::send`] returns
//! at once, and replies come through the same channel as events, **in the order
//! the server sent them**. Code that has several exchanges to conduct in a row
//! (a file transfer, a test) can use [`Remote::request`] instead.

mod transfer;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use ova_net::{
    Client, CloseCode, Connection, ControlReader, ControlWriter, DataReader, Dialed, Fingerprint,
    NetError, ServerAddr, VideoQueue,
};
use ova_proto::{
    decode_payload, encode_payload, ClientFrame, ClientMsg, ErrorCode, Secret, ServerFrame,
    ServerInfo, ServerMsg, Ticket,
};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinSet;
use tokio::time::timeout;

pub use transfer::{free_path, mime_of, TransferError};

/// Identifies a request made with [`Remote::send`] until its reply.
pub type RequestId = u32;

/// How long the server may take to answer the first requests.
const GREETING: Duration = Duration::from_secs(10);

/// How long a reply may take. Logging in can wait its turn on a busy server.
const REPLY: Duration = Duration::from_secs(60);

/// Pauses between attempts to reconnect.
const BACKOFF: [Duration; 7] = [
    Duration::from_millis(300),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
    Duration::from_secs(30),
];

/// Downloads the server may start at once.
const PARALLEL_DOWNLOADS: u32 = 4;

/// What the background task reports.
#[derive(Debug)]
pub enum NetEvent {
    /// Trying to reach the server.
    Connecting,
    /// Connected.
    Connected {
        /// What the server says about itself.
        info: ServerInfo,
        /// The whole state ([`ServerMsg::Synced`]) if the session was resumed;
        /// otherwise the user must log in.
        sync: Option<Box<ServerMsg>>,
    },
    /// The answer to a request made with [`Remote::send`].
    Reply {
        /// Which request.
        id: RequestId,
        /// Its answer.
        msg: ServerMsg,
    },
    /// Something happened.
    Event(ServerMsg),
    /// Not connected, or no longer. Requests still waiting have failed.
    Disconnected {
        /// Why.
        why: NetError,
        /// When the next attempt will be made; `None` if trying again would not
        /// help, until [`Remote::reconnect_now`].
        retry: Option<Duration>,
    },
    /// The session is no longer valid: the user must log in again.
    SessionExpired,
}

/// The connection was lost before an answer came: the request may or may not
/// have been carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("connexion perdue")]
pub struct Lost;

/// Figures about the current connection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkStats {
    /// Round-trip time.
    pub rtt: Duration,
    /// Packets sent since connecting.
    pub sent: u64,
    /// Of those, how many were lost.
    pub lost: u64,
}

/// A handle on the connection. Clones share it.
#[derive(Debug, Clone)]
pub struct Remote {
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    live: Mutex<Option<Arc<Live>>>,
    token: Mutex<Option<Secret>>,
    media: Mutex<Option<mpsc::Sender<Bytes>>>,
    /// Video on its way out.
    video: VideoQueue,
    /// Never used twice, even across connections: an id left over from a lost
    /// connection must not pass for a new one.
    last_id: Arc<AtomicU32>,
    /// Cuts short the wait before the next attempt.
    nudge: Notify,
    /// Asks the background task to end.
    stop: Notify,
    done: Notify,
    /// Contents on their way to the server, by hash.
    sending: transfer::Sending,
}

/// One established connection.
#[derive(Debug)]
struct Live {
    conn: Connection,
    outbox: mpsc::UnboundedSender<ClientFrame>,
    last_id: Arc<AtomicU32>,
    /// Requests awaited by code rather than by the interface.
    awaited: Mutex<HashMap<RequestId, oneshot::Sender<ServerMsg>>>,
    /// Uploads whose verdict is awaited, by content hash.
    uploads: Mutex<HashMap<String, oneshot::Sender<Result<(), String>>>>,
    downloads: Mutex<Downloads>,
}

/// Files on their way: the announcement and the stream can come in any order.
#[derive(Debug, Default)]
struct Downloads {
    expected: HashMap<Ticket, oneshot::Sender<DataReader>>,
    early: HashMap<Ticket, DataReader>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Live {
    fn post(&self, msg: ClientMsg) -> Option<RequestId> {
        let id = self.last_id.fetch_add(1, Ordering::Relaxed);
        self.outbox.send(ClientFrame { id, msg }).ok().map(|()| id)
    }
}

impl Remote {
    /// Connect to `addr`, which must present the certificate `pin`, and stay
    /// connected. With a `token`, resume that session each time.
    ///
    /// # Errors
    /// If the network cannot be used at all.
    pub fn start(
        addr: ServerAddr,
        pin: Fingerprint,
        token: Option<Secret>,
        events: mpsc::Sender<NetEvent>,
    ) -> Result<Self, NetError> {
        let client = Client::new(pin)?;
        let shared = Arc::new(Shared::default());
        *lock(&shared.token) = token;
        let keeper = Keeper {
            client,
            addr,
            shared: shared.clone(),
            events,
        };
        tokio::spawn(keeper.run());
        Ok(Self { shared })
    }

    fn live(&self) -> Option<Arc<Live>> {
        lock(&self.shared.live).clone()
    }

    /// Make a request; its reply comes as [`NetEvent::Reply`]. `None` if not
    /// connected.
    #[must_use = "without the id, the reply cannot be recognised"]
    pub fn send(&self, msg: ClientMsg) -> Option<RequestId> {
        self.live()?.post(msg)
    }

    /// Make a request and wait for its reply.
    ///
    /// # Errors
    /// If the connection is lost first.
    pub async fn request(&self, msg: ClientMsg) -> Result<ServerMsg, Lost> {
        let live = self.live().ok_or(Lost)?;
        let (tx, rx) = oneshot::channel();
        let id = live.last_id.fetch_add(1, Ordering::Relaxed);
        lock(&live.awaited).insert(id, tx);
        live.outbox
            .send(ClientFrame { id, msg })
            .map_err(|_| Lost)?;
        drop(live); // or the answer could never fail to come
        match timeout(REPLY, rx).await {
            Ok(Ok(msg)) => Ok(msg),
            _ => Err(Lost),
        }
    }

    /// The session to resume after a reconnection (`None`: none).
    pub fn set_token(&self, token: Option<Secret>) {
        *lock(&self.shared.token) = token;
    }

    /// Try to connect now rather than later.
    pub fn reconnect_now(&self) {
        self.shared.nudge.notify_one();
    }

    /// Where received media goes from now on.
    pub fn set_media_sink(&self, sink: Option<mpsc::Sender<Bytes>>) {
        *lock(&self.shared.media) = sink;
    }

    /// Send a piece of voice, if the network can take it.
    pub fn send_voice(&self, datagram: Bytes) -> bool {
        self.live()
            .is_some_and(|l| l.conn.send_datagram(datagram).is_ok())
    }

    /// Video on its way out, which leaves as the network takes it, behind the
    /// voices.
    #[must_use]
    pub fn video(&self) -> &VideoQueue {
        &self.shared.video
    }

    /// Figures about the connection, if there is one.
    #[must_use]
    pub fn stats(&self) -> Option<LinkStats> {
        let live = self.live()?;
        let (sent, lost) = live.conn.packet_counts();
        Some(LinkStats {
            rtt: live.conn.rtt(),
            sent,
            lost,
        })
    }

    /// Say goodbye to the server and stop.
    pub async fn close(&self) {
        let done = self.shared.done.notified();
        self.shared.stop.notify_one();
        let _ = timeout(Duration::from_secs(2), done).await;
    }
}

/// The background task.
struct Keeper {
    client: Client,
    addr: ServerAddr,
    shared: Arc<Shared>,
    events: mpsc::Sender<NetEvent>,
}

/// A connection ready for use, and what was learnt while greeting.
struct Greeted {
    writer: ControlWriter,
    reader: ControlReader,
    info: ServerInfo,
    sync: Option<Box<ServerMsg>>,
    expired: bool,
    /// Events that arrived before the state did.
    events: Vec<ServerMsg>,
}

/// Request ids used while greeting.
const HELLO: RequestId = 1;
const RESUME: RequestId = 2;
const SYNC: RequestId = 3;

impl Keeper {
    async fn run(self) {
        let stop = self.shared.stop.notified();
        tokio::pin!(stop);
        let mut failures = 0;
        loop {
            let why = tokio::select! {
                () = &mut stop => break,
                why = self.connection(&mut failures) => why,
            };
            *lock(&self.shared.live) = None;
            if matches!(why, NetError::Closed(CloseCode::SessionEnded)) {
                *lock(&self.shared.token) = None;
                self.tell(NetEvent::SessionExpired).await;
            }
            let retry = pause(&why, failures);
            failures += 1;
            self.tell(NetEvent::Disconnected { why, retry }).await;
            let wait = async {
                match retry {
                    Some(pause) => tokio::time::sleep(pause).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = &mut stop => break,
                () = self.events.closed() => break,
                () = wait => {}
                () = self.shared.nudge.notified() => {}
            }
        }
        *lock(&self.shared.live) = None;
        self.client.shutdown().await;
        self.shared.done.notify_waiters();
    }

    async fn tell(&self, event: NetEvent) {
        // Nobody listening any more: `run` notices.
        let _ = self.events.send(event).await;
    }

    /// Establish one connection and serve it until it ends. Returns why it did.
    async fn connection(&self, failures: &mut usize) -> NetError {
        self.tell(NetEvent::Connecting).await;
        let (conn, greeted) = match self.establish().await {
            Ok(established) => established,
            Err(e) => return e,
        };
        *failures = 0;
        if greeted.expired {
            *lock(&self.shared.token) = None;
            self.tell(NetEvent::SessionExpired).await;
        }
        let (outbox, to_send) = mpsc::unbounded_channel();
        // The first ones were for the greeting.
        self.shared.last_id.fetch_max(SYNC + 1, Ordering::Relaxed);
        let live = Arc::new(Live {
            conn: conn.clone(),
            outbox,
            last_id: self.shared.last_id.clone(),
            awaited: Mutex::default(),
            uploads: Mutex::default(),
            downloads: Mutex::default(),
        });
        *lock(&self.shared.live) = Some(live.clone());
        self.tell(NetEvent::Connected {
            info: greeted.info,
            sync: greeted.sync,
        })
        .await;
        for event in greeted.events {
            self.tell(NetEvent::Event(event)).await;
        }

        conn.allow_data_streams(PARALLEL_DOWNLOADS);
        let mut helpers = JoinSet::new();
        helpers.spawn(write_requests(greeted.writer, to_send));
        helpers.spawn(receive_media(conn.clone(), self.shared.clone()));
        helpers.spawn(send_video(conn.clone(), self.shared.clone()));
        helpers.spawn(receive_files(conn.clone(), Arc::downgrade(&live)));
        let why = self.listen(greeted.reader, &live).await;
        // The server's own words, if it gave any, say more than a read error.
        if conn.is_open() {
            conn.close(CloseCode::Protocol);
            return why;
        }
        conn.closed().await
    }

    /// Connect and greet: say hello, resume the session, ask for everything —
    /// all at once, so that a returning user waits for one round trip, or none.
    async fn establish(&self) -> Result<(Connection, Greeted), NetError> {
        let Dialed { connection, early } = self.client.connect(&self.addr).await?;
        let Some(early) = early else {
            let greeted = self.greet(&connection).await?;
            return Ok((connection, greeted));
        };
        match self.greet(&connection).await {
            Ok(greeted) => Ok((connection, greeted)),
            Err(e) => {
                // The server may have restarted and forgotten us: then nothing
                // sent so far was read, but the connection is good.
                let accepted = timeout(GREETING, early.accepted()).await;
                if accepted == Ok(false) && connection.is_open() {
                    let greeted = self.greet(&connection).await?;
                    return Ok((connection, greeted));
                }
                // Or it may have moved: look its address up again next time.
                self.client.forget_route();
                connection.close(CloseCode::Normal);
                Err(e)
            }
        }
    }

    async fn greet(&self, conn: &Connection) -> Result<Greeted, NetError> {
        timeout(GREETING, self.exchange_greetings(conn))
            .await
            .unwrap_or(Err(NetError::Timeout))
    }

    async fn exchange_greetings(&self, conn: &Connection) -> Result<Greeted, NetError> {
        let (mut writer, mut reader) = conn.open_control().await?.into_split();
        let token = lock(&self.shared.token).clone();
        let mut requests = vec![(HELLO, ClientMsg::Hello)];
        if let Some(token) = token {
            requests.push((RESUME, ClientMsg::ResumeSession { token }));
            requests.push((SYNC, ClientMsg::Sync));
        }
        let mut awaited = requests.len();
        for (id, msg) in requests {
            writer
                .send(&encode_payload(&ClientFrame { id, msg })?)
                .await?;
        }
        let (mut info, mut sync) = (None, None);
        let mut expired = false;
        let mut events = Vec::new();
        while awaited > 0 {
            let payload = reader
                .recv()
                .await?
                .ok_or(NetError::Closed(CloseCode::Normal))?;
            let ServerFrame { re, msg } = decode_payload(&payload)?;
            awaited -= usize::from(re.is_some());
            match (re, msg) {
                (Some(HELLO), ServerMsg::Welcome { info: i }) => info = Some(i),
                (Some(RESUME), ServerMsg::SessionResumed { .. }) => {}
                (
                    Some(RESUME),
                    ServerMsg::Error {
                        code: ErrorCode::BadCredentials,
                        ..
                    },
                ) => expired = true,
                (Some(SYNC), msg @ ServerMsg::Synced { .. }) => sync = Some(Box::new(msg)),
                (Some(SYNC), _) if expired => {}
                // It may or may not be part of the state being sent. Counting a
                // message twice is harmless; missing it would not be.
                (None, event) => events.push(event),
                (Some(_), other) => {
                    tracing::warn!("accueil inattendu : {}", kind(&other));
                    return Err(NetError::Closed(CloseCode::Busy));
                }
            }
        }
        Ok(Greeted {
            writer,
            reader,
            info: info.ok_or(NetError::Closed(CloseCode::Protocol))?,
            sync,
            expired,
            events,
        })
    }

    /// Pass on everything the server says, until the connection ends.
    async fn listen(&self, mut reader: ControlReader, live: &Live) -> NetError {
        loop {
            let frame = match reader.recv().await {
                Ok(Some(payload)) => decode_payload::<ServerFrame>(&payload),
                Ok(None) => return NetError::Closed(CloseCode::Normal),
                Err(e) => return e,
            };
            let ServerFrame { re, msg } = match frame {
                Ok(frame) => frame,
                Err(e) => return e.into(),
            };
            let Some(id) = re else {
                if let Some(msg) = live.absorb(msg) {
                    self.tell(NetEvent::Event(msg)).await;
                }
                continue;
            };
            let waiting = lock(&live.awaited).remove(&id);
            match waiting {
                Some(tx) => {
                    let _ = tx.send(msg);
                }
                None => self.tell(NetEvent::Reply { id, msg }).await,
            }
        }
    }
}

impl Live {
    /// Handle events about transfers, which their own code awaits. Returns the
    /// others.
    fn absorb(&self, msg: ServerMsg) -> Option<ServerMsg> {
        let (hash, verdict) = match msg {
            ServerMsg::AttachReady { hash } => (hash, Ok(())),
            ServerMsg::AttachFailed { hash, detail } => (hash, Err(detail)),
            other => return Some(other),
        };
        if let Some(tx) = lock(&self.uploads).remove(&hash) {
            let _ = tx.send(verdict);
        }
        None
    }
}

/// How long to wait before trying again after `why`, or `None` if only the user
/// can do something about it.
fn pause(why: &NetError, failures: usize) -> Option<Duration> {
    let usual = BACKOFF[failures.min(BACKOFF.len() - 1)];
    match why {
        // The server is there and well: come back at once.
        NetError::Closed(
            CloseCode::SessionEnded | CloseCode::Unauthenticated | CloseCode::Lagging,
        ) => Some(BACKOFF[0]),
        NetError::Closed(CloseCode::Busy) => Some(usual.max(Duration::from_secs(10))),
        NetError::WrongCertificate | NetError::IncompatibleVersion => None,
        // Not everybody at the same instant when a server comes back.
        _ => Some(usual.mul_f64(rand::random::<f64>() * 0.5 + 0.75)),
    }
}

async fn write_requests(
    mut writer: ControlWriter,
    mut to_send: mpsc::UnboundedReceiver<ClientFrame>,
) {
    while let Some(frame) = to_send.recv().await {
        match encode_payload(&frame) {
            Ok(bytes) => {
                if writer.send(&bytes).await.is_err() {
                    return; // the reader notices too
                }
            }
            Err(e) => tracing::error!("requête impossible à encoder : {e}"),
        }
    }
}

async fn send_video(conn: Connection, shared: Arc<Shared>) {
    // What was filmed before the connection was lost is of no use now.
    shared.video.clear();
    shared.video.send_on(&conn).await;
}

async fn receive_media(conn: Connection, shared: Arc<Shared>) {
    while let Ok(datagram) = conn.recv_datagram().await {
        if let Some(sink) = &*lock(&shared.media) {
            // Late media is useless: drop rather than queue.
            let _ = sink.try_send(datagram);
        }
    }
}

async fn receive_files(conn: Connection, live: std::sync::Weak<Live>) {
    while let Ok(mut data) = conn.accept_data().await {
        let Ok(Ok(ticket)) = timeout(GREETING, data.ticket()).await else {
            continue;
        };
        let Some(live) = live.upgrade() else { return };
        let mut downloads = lock(&live.downloads);
        match downloads.expected.remove(&ticket) {
            Some(tx) => {
                let _ = tx.send(data);
            }
            // Ahead of its announcement: keep it for a moment.
            None => {
                downloads.early.insert(ticket, data);
            }
        }
    }
}

/// What a message is, without what it says: logs are no place for that.
fn kind(msg: &ServerMsg) -> String {
    let text = format!("{msg:?}");
    let end = text.find(|c: char| !c.is_alphanumeric());
    text[..end.unwrap_or(text.len())].into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_do_not_say_what_messages_do() {
        let msg = ServerMsg::Error {
            code: ova_proto::ErrorCode::Internal,
            detail: "secret".into(),
        };
        assert_eq!(kind(&msg), "Error");
    }

    #[test]
    fn waits_grow_but_never_when_the_server_is_fine() {
        let gone = NetError::Timeout;
        let mut last = Duration::ZERO;
        for failures in [0, 2, 4, 6] {
            let wait = pause(&gone, failures).unwrap();
            assert!(wait > last, "{wait:?} after {failures} failures");
            last = wait;
        }
        assert!(pause(&gone, 1000).unwrap() < Duration::from_secs(40));
        let lagging = NetError::Closed(CloseCode::Lagging);
        assert_eq!(pause(&lagging, 5), Some(BACKOFF[0]));
        assert_eq!(
            pause(&NetError::WrongCertificate, 0),
            None,
            "trying again would change nothing"
        );
    }
}
