//! Live connections: how the rest of the server reaches them.
//!
//! A [`Link`] is the sending end of one connection — messages, media, file
//! transfers, and the order to close — whatever carries it: QUIC in production,
//! plain channels in tests. The [`Hub`] knows which user is behind which link,
//! which is also what presence is: online means at least one link.
//!
//! Queues are bounded. A client too slow to drain its **messages** is
//! disconnected rather than left with a silent hole in its state: it reconnects
//! and resynchronises. **Media** is simply dropped; late audio is useless.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ova_net::{CloseCode, VideoQueue};
use ova_proto::{ServerMsg, SessionId, Ticket, UserId};
use tokio::sync::{mpsc, watch};

/// A unique id for one live connection.
pub type ConnId = u64;

/// Messages queued towards one client before it is considered stuck.
const OUTBOX_CAPACITY: usize = 1024;

/// Voice packets queued towards one client.
const VOICE_CAPACITY: usize = 256;

/// File downloads queued towards one client.
const DOWNLOAD_CAPACITY: usize = 16;

/// How long a reply may wait for room before the client is considered stuck.
const REPLY_PATIENCE: Duration = Duration::from_secs(20);

/// A message on its way to a client. Shared, because an event often goes to
/// hundreds of them.
#[derive(Debug, Clone)]
pub struct Outgoing {
    /// The request it answers, if any.
    pub re: Option<u32>,
    /// The message.
    pub msg: Arc<ServerMsg>,
}

/// A file to stream to a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    /// The ticket announced to the client.
    pub ticket: Ticket,
    /// The blob to send.
    pub hash: String,
}

/// The sending end of one connection.
#[derive(Debug, Clone)]
pub struct Link {
    id: ConnId,
    messages: mpsc::Sender<Outgoing>,
    voice: mpsc::Sender<Bytes>,
    video: Arc<VideoQueue>,
    downloads: mpsc::Sender<Download>,
    close: Arc<watch::Sender<Option<CloseCode>>>,
}

/// The receiving end of a [`Link`], drained by whatever carries the connection.
#[derive(Debug)]
pub struct LinkEnd {
    /// Messages to send, in order.
    pub messages: mpsc::Receiver<Outgoing>,
    /// Voices to send, at once.
    pub voice: mpsc::Receiver<Bytes>,
    /// Video to send, as the network takes it.
    pub video: Arc<VideoQueue>,
    /// Files to stream.
    pub downloads: mpsc::Receiver<Download>,
    /// Set when the connection must be closed.
    pub close: watch::Receiver<Option<CloseCode>>,
}

impl Link {
    /// A link for connection `id`, and its receiving end.
    #[must_use]
    pub fn new(id: ConnId) -> (Self, LinkEnd) {
        let (messages, messages_rx) = mpsc::channel(OUTBOX_CAPACITY);
        let (voice, voice_rx) = mpsc::channel(VOICE_CAPACITY);
        let video = Arc::new(VideoQueue::default());
        let (downloads, downloads_rx) = mpsc::channel(DOWNLOAD_CAPACITY);
        let (close, close_rx) = watch::channel(None);
        (
            Self {
                id,
                messages,
                voice,
                video: video.clone(),
                downloads,
                close: Arc::new(close),
            },
            LinkEnd {
                messages: messages_rx,
                voice: voice_rx,
                video,
                downloads: downloads_rx,
                close: close_rx,
            },
        )
    }

    /// The connection's id.
    #[must_use]
    pub fn id(&self) -> ConnId {
        self.id
    }

    /// Send an event. Never waits: a client that lets its queue fill up is
    /// disconnected.
    pub fn push(&self, msg: &Arc<ServerMsg>) {
        let out = Outgoing {
            re: None,
            msg: msg.clone(),
        };
        if let Err(mpsc::error::TrySendError::Full(_)) = self.messages.try_send(out) {
            tracing::info!(conn = self.id, "client trop lent, déconnecté");
            self.close(CloseCode::Lagging);
        }
    }

    /// Answer request `re`, waiting for room if need be — which also slows down
    /// a client that asks faster than it reads.
    pub async fn reply(&self, re: u32, msg: ServerMsg) {
        let out = Outgoing {
            re: Some(re),
            msg: Arc::new(msg),
        };
        let sent = self.messages.send_timeout(out, REPLY_PATIENCE).await;
        if let Err(mpsc::error::SendTimeoutError::Timeout(_)) = sent {
            self.close(CloseCode::Lagging);
        }
    }

    /// Forward a piece of voice, or drop it if the client is behind.
    pub fn send_voice(&self, datagram: Bytes) -> bool {
        self.voice.try_send(datagram).is_ok()
    }

    /// Video on its way to the client.
    #[must_use]
    pub fn video(&self) -> &VideoQueue {
        &self.video
    }

    /// Queue a file; `false` if too many are waiting already.
    pub fn send_file(&self, download: Download) -> bool {
        self.downloads.try_send(download).is_ok()
    }

    /// Ask for the connection to be closed. The first reason given stands.
    pub fn close(&self, code: CloseCode) {
        self.close.send_if_modified(|c| {
            let first = c.is_none();
            if first {
                *c = Some(code);
            }
            first
        });
    }
}

/// The live-connection registry.
#[derive(Debug, Default)]
pub struct Hub {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    conns: HashMap<ConnId, Online>,
    by_user: HashMap<UserId, Vec<ConnId>>,
}

#[derive(Debug)]
struct Online {
    user: UserId,
    session: SessionId,
    link: Link,
}

impl Hub {
    /// A fresh, empty hub.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Register an authenticated connection. Returns `true` if the user was
    /// offline until now.
    pub fn register(&self, link: Link, user: UserId, session: SessionId) -> bool {
        let mut g = self.lock();
        let conns = g.by_user.entry(user).or_default();
        let was_offline = conns.is_empty();
        conns.push(link.id);
        g.conns.insert(
            link.id,
            Online {
                user,
                session,
                link,
            },
        );
        was_offline
    }

    /// Remove a connection. Returns the user if this was their last one.
    pub fn unregister(&self, conn: ConnId) -> Option<UserId> {
        let mut g = self.lock();
        let user = g.conns.remove(&conn)?.user;
        let conns = g.by_user.get_mut(&user)?;
        conns.retain(|c| *c != conn);
        if conns.is_empty() {
            g.by_user.remove(&user);
            return Some(user);
        }
        None
    }

    /// Whether a user has any live connection.
    #[must_use]
    pub fn is_online(&self, user: UserId) -> bool {
        self.lock().by_user.contains_key(&user)
    }

    /// Those of `users` who are online.
    pub fn online_among(&self, users: impl IntoIterator<Item = UserId>) -> Vec<UserId> {
        let g = self.lock();
        users
            .into_iter()
            .filter(|u| g.by_user.contains_key(u))
            .collect()
    }

    /// How many connections are authenticated, and how many users they are.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        let g = self.lock();
        (g.conns.len(), g.by_user.len())
    }

    /// Send an event to every connection of each of `users`, except `except`
    /// (typically the one whose request caused the event, which gets a reply
    /// instead).
    pub fn push(
        &self,
        users: impl IntoIterator<Item = UserId>,
        except: Option<ConnId>,
        msg: ServerMsg,
    ) {
        let msg = Arc::new(msg);
        let g = self.lock();
        for user in users {
            for conn in g.by_user.get(&user).into_iter().flatten() {
                if Some(*conn) != except {
                    if let Some(online) = g.conns.get(conn) {
                        online.link.push(&msg);
                    }
                }
            }
        }
    }

    /// Close every authenticated connection.
    pub fn close_all(&self, code: CloseCode) {
        for online in self.lock().conns.values() {
            online.link.close(code);
        }
    }

    /// Disconnect whoever is using one of `sessions`, telling them why.
    pub fn end_sessions(&self, sessions: &[SessionId]) {
        let g = self.lock();
        let bye = Arc::new(ServerMsg::SessionEnded);
        for online in g.conns.values() {
            if sessions.contains(&online.session) {
                online.link.push(&bye);
                online.link.close(CloseCode::SessionEnded);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_follows_the_first_and_last_connection() {
        let hub = Hub::new();
        let ((a, _ea), (b, _eb)) = (Link::new(1), Link::new(2));
        assert!(!hub.is_online(7));
        assert!(hub.register(a, 7, 100), "first connection → came online");
        assert!(!hub.register(b, 7, 101), "second → already online");
        assert_eq!(hub.unregister(1), None);
        assert!(hub.is_online(7));
        assert_eq!(hub.unregister(2), Some(7));
        assert!(!hub.is_online(7));
        assert_eq!(hub.unregister(99), None);
    }

    #[test]
    fn events_reach_every_device_but_the_one_excluded() {
        let hub = Hub::new();
        let ((a, mut ea), (b, mut eb)) = (Link::new(1), Link::new(2));
        hub.register(a, 7, 100);
        hub.register(b, 7, 101);
        hub.push([7, 8], Some(1), ServerMsg::Pong);
        assert!(ea.messages.try_recv().is_err());
        let got = eb.messages.try_recv().unwrap();
        assert_eq!((got.re, &*got.msg), (None, &ServerMsg::Pong));
    }

    #[test]
    fn a_client_that_stops_reading_is_disconnected() {
        let (link, end) = Link::new(1);
        let msg = Arc::new(ServerMsg::Pong);
        for _ in 0..OUTBOX_CAPACITY {
            link.push(&msg);
        }
        assert_eq!(*end.close.borrow(), None);
        link.push(&msg);
        assert_eq!(*end.close.borrow(), Some(CloseCode::Lagging));
        link.close(CloseCode::Shutdown);
        assert_eq!(
            *end.close.borrow(),
            Some(CloseCode::Lagging),
            "the first reason stands"
        );
    }

    #[test]
    fn ending_a_session_only_closes_that_session() {
        let hub = Hub::new();
        let ((a, mut ea), (b, eb)) = (Link::new(1), Link::new(2));
        hub.register(a, 7, 100);
        hub.register(b, 7, 101);
        hub.end_sessions(&[100]);
        assert_eq!(*ea.close.borrow(), Some(CloseCode::SessionEnded));
        assert_eq!(
            *ea.messages.try_recv().unwrap().msg,
            ServerMsg::SessionEnded
        );
        assert_eq!(*eb.close.borrow(), None);
    }
}
