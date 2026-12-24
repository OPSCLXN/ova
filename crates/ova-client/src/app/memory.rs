//! What Ova remembers from one time to the next, written behind the interface's
//! back: a busy disk may take seconds, and keys must not wait for it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{ConfigError, State};

/// The file of the program's memory, and what it should contain.
#[derive(Clone, Debug)]
pub struct Memory(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    path: PathBuf,
    /// The latest version, until it is written.
    latest: Mutex<Option<State>>,
    /// Held by whoever writes: one at a time.
    writing: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Memory {
    /// The memory kept in this file.
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        Self(Arc::new(Inner {
            path,
            latest: Mutex::new(None),
            writing: Mutex::new(()),
        }))
    }

    /// Say what should be there from now on. Does not wait for the disk.
    pub fn set(&self, state: State) {
        *lock(&self.0.latest) = Some(state);
    }

    /// Write what is not there yet. On return, everything said before the call is
    /// written, here or by another thread: this can take long.
    ///
    /// # Errors
    /// See [`ConfigError`].
    pub fn write(&self) -> Result<(), ConfigError> {
        let _turn = lock(&self.0.writing);
        let latest = lock(&self.0.latest).take();
        latest.map_or(Ok(()), |state| state.save(&self.0.path))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn louder(volume: u16) -> State {
        State {
            volume: Some(volume),
            ..State::default()
        }
    }

    #[test]
    fn a_slow_disk_makes_nobody_wait_and_the_latest_wins() {
        let folder = std::env::temp_dir().join(format!("ova-memoire-{}", std::process::id()));
        let path = folder.join("state.toml");
        let memory = Memory::at(path.clone());
        // The disk is busy with an earlier version.
        let busy = lock(&memory.0.writing);
        let writers: Vec<_> = [10, 20, 30]
            .into_iter()
            .map(|volume| {
                memory.set(louder(volume));
                let memory = memory.clone();
                std::thread::spawn(move || memory.write())
            })
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        assert!(!path.exists());
        drop(busy);
        for writer in writers {
            writer.join().unwrap().unwrap();
        }
        assert_eq!(State::load(&path).unwrap(), louder(30));

        // Nothing new: nothing is written.
        std::fs::remove_dir_all(&folder).unwrap();
        memory.write().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn what_cannot_be_written_is_said() {
        // A file where the folder should be.
        let file = std::env::temp_dir().join(format!("ova-obstacle-{}", std::process::id()));
        std::fs::write(&file, b"").unwrap();
        let memory = Memory::at(file.join("state.toml"));
        memory.set(louder(10));
        assert!(memory.write().is_err());
        std::fs::remove_file(&file).unwrap();
    }
}
