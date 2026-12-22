//! In-memory presence and message routing (hot state, PLAN.md §8).
//!
//! Maps live connections to users and back, so a message can be pushed to all
//! of a user's connections, and so presence (online ⇔ at least one live
//! connection) can be derived without touching the database. Outbound delivery
//! uses a **bounded** per-connection channel: if a consumer falls too far
//! behind, the push is dropped rather than letting memory grow unbounded — the
//! message is still persisted, so the client recovers it from history on
//! reconnect.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use ova_proto::{ServerMsg, UserId};
use tokio::sync::mpsc::Sender;

/// A unique id for one live connection.
pub type ConnId = u64;

/// The bounded outbound channel to one connection's writer task.
pub type Outbox = Sender<ServerMsg>;

/// Capacity of a connection's outbound queue before pushes are dropped.
pub const OUTBOX_CAPACITY: usize = 1024;

/// The live-connection registry.
#[derive(Debug, Default)]
pub struct Hub {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    conns: HashMap<ConnId, (UserId, Outbox)>,
    by_user: HashMap<UserId, HashSet<ConnId>>,
}

impl Hub {
    /// A fresh, empty hub.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a live connection. Returns `true` if the user was previously
    /// offline (so the caller should broadcast that they came online).
    pub fn register(&self, conn: ConnId, user: UserId, tx: Outbox) -> bool {
        let mut g = self.inner.lock().expect("hub poisoned");
        g.conns.insert(conn, (user, tx));
        let set = g.by_user.entry(user).or_default();
        let was_offline = set.is_empty();
        set.insert(conn);
        was_offline
    }

    /// Remove a connection. Returns `(user, now_offline)` if it was registered.
    pub fn unregister(&self, conn: ConnId) -> Option<(UserId, bool)> {
        let mut g = self.inner.lock().expect("hub poisoned");
        let (user, _) = g.conns.remove(&conn)?;
        let now_offline = match g.by_user.get_mut(&user) {
            Some(set) => {
                set.remove(&conn);
                set.is_empty()
            }
            None => true,
        };
        if now_offline {
            g.by_user.remove(&user);
        }
        Some((user, now_offline))
    }

    /// Whether a user has any live connection.
    #[must_use]
    pub fn is_online(&self, user: UserId) -> bool {
        let g = self.inner.lock().expect("hub poisoned");
        g.by_user.get(&user).is_some_and(|s| !s.is_empty())
    }

    /// Push a message to every live connection of `user` (bounded; drops on a
    /// full queue). Returns the number of connections it reached.
    pub fn send_to_user(&self, user: UserId, msg: &ServerMsg) -> usize {
        let g = self.inner.lock().expect("hub poisoned");
        let Some(set) = g.by_user.get(&user) else {
            return 0;
        };
        let mut delivered = 0;
        for conn in set {
            if let Some((_, tx)) = g.conns.get(conn) {
                if tx.try_send(msg.clone()).is_ok() {
                    delivered += 1;
                }
            }
        }
        delivered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chan() -> Outbox {
        tokio::sync::mpsc::channel(OUTBOX_CAPACITY).0
    }

    #[test]
    fn presence_tracks_connection_count() {
        let hub = Hub::new();
        assert!(!hub.is_online(1));
        assert!(hub.register(1, 1, chan()), "first conn → came online");
        assert!(!hub.register(2, 1, chan()), "second conn → already online");
        assert!(hub.is_online(1));

        // One of two closes → still online.
        assert_eq!(hub.unregister(1), Some((1, false)));
        assert!(hub.is_online(1));
        // Last closes → now offline.
        assert_eq!(hub.unregister(2), Some((1, true)));
        assert!(!hub.is_online(1));
        assert_eq!(hub.unregister(99), None);
    }

    #[tokio::test]
    async fn send_to_user_reaches_live_connections() {
        let hub = Hub::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(OUTBOX_CAPACITY);
        hub.register(1, 7, tx);
        assert_eq!(hub.send_to_user(7, &ServerMsg::Pong), 1);
        assert_eq!(hub.send_to_user(8, &ServerMsg::Pong), 0);
        assert!(matches!(rx.recv().await, Some(ServerMsg::Pong)));
    }
}
