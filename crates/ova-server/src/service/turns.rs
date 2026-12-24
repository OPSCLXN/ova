//! Telling things in the order they happen.
//!
//! What is told of a conversation, a server or a person is first read from the database.
//! Of two descriptions of the same thing prepared at once, the older could be heard last,
//! and believed until the next change. Each is therefore read and told in one go, when
//! its turn comes.

use tokio::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Things that can be described at the same time. Two that fall together only wait for
/// each other.
const PLACES: usize = 32;

/// See the module's documentation.
#[derive(Debug, Default)]
pub(super) struct Turns {
    names: RwLock<()>,
    places: [Mutex<()>; PLACES],
}

impl Turns {
    /// The turn of a conversation or a server, until the result is dropped. Never to be
    /// asked for during another.
    pub(super) async fn of(&self, id: u64) -> (MutexGuard<'_, ()>, RwLockReadGuard<'_, ()>) {
        let names = self.names.read().await;
        let place = self.places[(id % PLACES as u64) as usize].lock().await;
        (place, names)
    }

    /// The turn of someone's name. It appears in every description, so there is none
    /// meanwhile.
    pub(super) async fn of_a_name(&self) -> RwLockWriteGuard<'_, ()> {
        self.names.write().await
    }
}
