//! Video waiting to leave.
//!
//! A picture takes hundreds of packets. Handed to the network all at once they
//! would sit in its queue for a while, and every voice behind them. So they wait
//! here instead, and leave a few at a time: a voice, sent directly, never has more
//! than those few ahead of it.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::Notify;

use crate::{Connection, NetError};

/// Most packets that may wait: a very large picture and some more.
const CAPACITY: usize = 2048;

/// Bytes the network may have ahead: about four packets.
const AHEAD: usize = 4800;

/// How long to wait when it has more.
const BREATH: Duration = Duration::from_millis(1);

/// Packets of video on their way to one peer.
#[derive(Debug, Default)]
pub struct VideoQueue {
    packets: Mutex<VecDeque<(Instant, Bytes)>>,
    more: Notify,
}

impl VideoQueue {
    fn lock(&self) -> MutexGuard<'_, VecDeque<(Instant, Bytes)>> {
        self.packets.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Add a packet, or drop it if there is no room.
    pub fn push(&self, packet: Bytes) -> bool {
        let mut packets = self.lock();
        let room = packets.len() < CAPACITY;
        if room {
            packets.push_back((Instant::now(), packet));
            self.more.notify_one();
        }
        room
    }

    /// Take out the packet whose turn it is.
    pub fn pop(&self) -> Option<Bytes> {
        self.lock().pop_front().map(|(_, packet)| packet)
    }

    /// How many packets are waiting.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether none is.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How late video is: how long the packet whose turn it is has been waiting.
    #[must_use]
    pub fn lag(&self) -> Duration {
        let packets = self.lock();
        packets.front().map_or(Duration::ZERO, |(t, _)| t.elapsed())
    }

    /// Forget all that is waiting.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Send packets as the network takes them, for as long as the connection lasts.
    /// Returns why it ended.
    pub async fn send_on(&self, conn: &Connection) -> NetError {
        loop {
            while conn.datagrams_waiting() > AHEAD {
                if !conn.is_open() {
                    return conn.closed().await;
                }
                tokio::time::sleep(BREATH).await;
            }
            match self.pop() {
                // One that is too large for this path is lost, no more.
                Some(packet) => {
                    let _ = conn.send_datagram(packet);
                }
                None => tokio::select! {
                    () = self.more.notified() => {}
                    why = conn.closed() => return why,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_wait_in_order_and_not_without_limit() {
        let queue = VideoQueue::default();
        assert_eq!(queue.lag(), Duration::ZERO);
        for n in 0..CAPACITY + 10 {
            let taken = queue.push(Bytes::from(n.to_be_bytes().to_vec()));
            assert_eq!(taken, n < CAPACITY);
        }
        std::thread::sleep(Duration::from_millis(5));
        assert!(queue.lag() >= Duration::from_millis(5));
        assert_eq!(queue.pop().unwrap()[..], 0usize.to_be_bytes());
        assert_eq!(queue.len(), CAPACITY - 1);
        queue.clear();
        assert!(queue.is_empty() && queue.pop().is_none());
    }
}
