//! Attachments: offering, proving, uploading, downloading.
//!
//! The control stream only carries intentions; content travels on its own data
//! streams, each opened by a one-shot ticket. An upload is verified as it
//! arrives, and only what a connection has itself uploaded — or proven it holds
//! — can be attached to its messages.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bytes::Bytes;
use ova_net::DataReader;
use ova_proto::{ErrorCode, MessageId, ServerMsg, Ticket, MAX_INLINE_ATTACHMENT};
use ova_store::{BlobStore, BlobWriter, Challenge, StoreError};
use tokio::sync::mpsc;

use super::{fail, internal, limited, ConnState, Fail, Reply, Service};
use crate::hub::{Download, Link};

/// Uploads one connection may have been granted at once.
const MAX_PENDING: usize = 20;

/// Files one connection may hold ready to attach.
const MAX_READY: usize = 200;

/// An upload that sends nothing for this long is abandoned.
const STALLED: Duration = Duration::from_secs(60);

/// An upload that has not begun after this long never will, if room is needed.
const FORGOTTEN: Duration = Duration::from_secs(3600);

/// A connection's file transfers.
#[derive(Debug, Default)]
pub struct ConnFiles {
    inner: Mutex<Files>,
}

#[derive(Debug, Default)]
struct Files {
    last_ticket: Ticket,
    /// Uploads granted and not started.
    granted: HashMap<Ticket, Grant>,
    /// Possession challenges awaiting their answer.
    challenges: HashMap<String, Challenge>,
    /// Content received or proven.
    ready: HashSet<String>,
}

#[derive(Debug)]
struct Grant {
    hash: String,
    size: u64,
    since: Instant,
}

impl ConnFiles {
    fn lock(&self) -> std::sync::MutexGuard<'_, Files> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether the connection may attach this content.
    pub(super) fn is_ready(&self, hash: &str) -> bool {
        self.lock().ready.contains(hash)
    }

    fn set_ready(&self, hash: String) {
        let mut g = self.lock();
        if g.ready.len() >= MAX_READY {
            g.ready.clear(); // the client offers again what it still needs
        }
        g.ready.insert(hash);
    }

    fn next_ticket(&self) -> Ticket {
        let mut g = self.lock();
        g.last_ticket += 1;
        g.last_ticket
    }

    fn grant(&self, hash: String, size: u64, now: Instant) -> Result<Ticket, Fail> {
        let ticket = self.next_ticket();
        let mut g = self.lock();
        // Asking twice for the same file replaces the first grant.
        g.granted.retain(|_, g| g.hash != hash);
        if g.granted.len() >= MAX_PENDING {
            // Someone who changed their mind at once may not have been heard.
            g.granted.retain(|_, g| now < g.since + FORGOTTEN);
        }
        if g.granted.len() >= MAX_PENDING {
            return Err(fail(
                ErrorCode::RateLimited,
                "trop d'envois de fichiers à la fois",
            ));
        }
        let since = now;
        g.granted.insert(ticket, Grant { hash, size, since });
        Ok(ticket)
    }

    fn take_grant(&self, ticket: Ticket) -> Option<Grant> {
        self.lock().granted.remove(&ticket)
    }

    fn take_grant_for(&self, hash: &str, size: u64) -> bool {
        let mut g = self.lock();
        let before = g.granted.len();
        g.granted
            .retain(|_, g| (g.hash.as_str(), g.size) != (hash, size));
        g.granted.len() < before
    }
}

impl Service {
    /// Work on the stored files, on a thread that may wait for the disk: those of
    /// the network must not, or every voice would wait with them.
    pub(super) async fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce(&BlobStore) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, Fail> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || work(&store))
            .await
            .map_err(|e| internal("stockage", &e))?
            .map_err(Fail::from)
    }

    pub(super) async fn attach_offer(&self, st: &ConnState, hash: String, size: u64) -> Reply {
        let me = st.caller()?;
        limited(self.limits.uploads.take(&me.user))?;
        if !BlobStore::is_valid_hash(&hash) {
            return Err(StoreError::InvalidHash(String::new()).into());
        }
        if size == 0 {
            return Err(fail(ErrorCode::Invalid, "ce fichier est vide"));
        }
        let max = self.settings.max_attachment_bytes;
        if size > max {
            return Err(fail(
                ErrorCode::TooLarge,
                format!("fichier trop volumineux ({} Mo au plus)", max >> 20),
            ));
        }
        let name = hash.clone();
        let here = self
            .on_disk(move |store| match store.issue_challenge(&name) {
                Ok(challenge) => Ok(Some(challenge)),
                Err(StoreError::NotFound(_)) => Ok(None),
                Err(e) => Err(e),
            })
            .await?;
        let Some(challenge) = here else {
            let ticket = st.files.grant(hash.clone(), size, Instant::now())?;
            return Ok(ServerMsg::AttachNeedUpload { hash, ticket });
        };
        if st.files.is_ready(&hash) {
            return Ok(ServerMsg::AttachReady { hash });
        }
        let mut g = st.files.lock();
        if g.challenges.len() >= MAX_PENDING {
            g.challenges.clear();
        }
        g.challenges.insert(hash.clone(), challenge);
        Ok(ServerMsg::AttachChallenge {
            hash,
            offset: challenge.offset,
            len: challenge.len,
        })
    }

    pub(super) async fn attach_proof(
        &self,
        st: &ConnState,
        hash: String,
        window: Vec<u8>,
    ) -> Reply {
        st.caller()?;
        // One try per challenge: a wrong answer means starting over.
        let challenge = st.files.lock().challenges.remove(&hash);
        let name = hash.clone();
        let proven = self
            .on_disk(move |store| {
                let proven = challenge.is_some_and(|c| store.verify_possession(&name, c, &window));
                if proven {
                    store.touch(&name)?;
                }
                Ok(proven)
            })
            .await?;
        if !proven {
            return Err(fail(
                ErrorCode::Forbidden,
                "le fichier a changé pendant l'envoi : recommencez",
            ));
        }
        st.files.set_ready(hash.clone());
        Ok(ServerMsg::AttachReady { hash })
    }

    pub(super) async fn attach_upload(
        &self,
        st: &ConnState,
        hash: String,
        bytes: Vec<u8>,
    ) -> Reply {
        st.caller()?;
        if bytes.len() > MAX_INLINE_ATTACHMENT
            || !st.files.take_grant_for(&hash, bytes.len() as u64)
        {
            return Err(fail(ErrorCode::Protocol, "envoi non demandé"));
        }
        let name = hash.clone();
        self.on_disk(move |store| store.write(&name, &bytes))
            .await?;
        st.files.set_ready(hash.clone());
        Ok(ServerMsg::AttachReady { hash })
    }

    pub(super) async fn attach_fetch(
        &self,
        st: &ConnState,
        message: MessageId,
        hash: String,
    ) -> Reply {
        let me = st.caller()?;
        let unknown = || fail(ErrorCode::NotFound, "fichier introuvable");
        let (target, attachment) = self
            .db
            .attachment(message, hash.clone())
            .await?
            .ok_or_else(unknown)?;
        self.place(me.user, target).await.map_err(|_| unknown())?;
        let name = hash.clone();
        self.on_disk(move |store| store.size(&name)).await?; // still there?
        let ticket = st.files.next_ticket();
        if !st.link.send_file(Download {
            ticket,
            hash: hash.clone(),
        }) {
            return Err(fail(
                ErrorCode::RateLimited,
                "trop de téléchargements à la fois",
            ));
        }
        Ok(ServerMsg::AttachStream {
            hash,
            size: attachment.size,
            ticket,
        })
    }

    /// Receive a file on a data stream, and report the outcome to the client.
    pub async fn receive_upload(&self, files: &ConnFiles, link: &Link, mut data: DataReader) {
        let grant = match tokio::time::timeout(STALLED, data.ticket()).await {
            Ok(Ok(ticket)) => files.take_grant(ticket),
            _ => None,
        };
        let Some(Grant { hash, size, .. }) = grant else {
            data.refuse();
            return;
        };
        let report = match self.store_upload(&hash, size, &mut data).await {
            Ok(()) => {
                files.set_ready(hash.clone());
                ServerMsg::AttachReady { hash }
            }
            Err(why) => {
                data.refuse();
                let detail = Fail::from(why).detail.into_owned();
                ServerMsg::AttachFailed { hash, detail }
            }
        };
        link.push(&std::sync::Arc::new(report));
    }

    async fn store_upload(
        &self,
        hash: &str,
        size: u64,
        data: &mut DataReader,
    ) -> Result<(), StoreError> {
        // The disk works on its own thread, a few pieces behind the network.
        let (tx, rx) = mpsc::channel::<Bytes>(8);
        let (store, name) = (self.store.clone(), hash.to_owned());
        let writing =
            tokio::task::spawn_blocking(move || write_pieces(store.begin(&name, size)?, rx));
        while let Ok(Ok(Some(piece))) = tokio::time::timeout(STALLED, data.read()).await {
            if tx.send(piece).await.is_err() {
                break; // the disk gave up: its error follows
            }
        }
        drop(tx);
        // An interrupted transfer shows up as a wrong size.
        writing
            .await
            .unwrap_or_else(|e| Err(StoreError::Io(std::io::Error::other(e))))
    }

    /// Open a stored file for sending.
    ///
    /// # Errors
    /// If it is gone.
    pub(crate) fn open_download(&self, hash: &str) -> Result<std::fs::File, StoreError> {
        Ok(self.store.open_blob(hash)?.0)
    }

    /// Delete files no message refers to any more.
    pub(super) async fn sweep_blobs(&self, grace: Duration) -> Result<usize, String> {
        let live = self.db.live_blobs().await.map_err(|e| e.to_string())?;
        let store = self.store.clone();
        let live: HashSet<String> = live.into_iter().collect();
        tokio::task::spawn_blocking(move || store.sweep(&live, grace))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }
}

fn write_pieces(mut writer: BlobWriter, mut rx: mpsc::Receiver<Bytes>) -> Result<(), StoreError> {
    while let Some(piece) = rx.blocking_recv() {
        writer.write(&piece)?;
    }
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_that_never_begin_do_not_take_the_place_of_others_for_ever() {
        let files = ConnFiles::default();
        let begin = Instant::now();
        let later = begin + FORGOTTEN / 2;
        let first = files.grant("0".into(), 1, begin).unwrap();
        for i in 1..MAX_PENDING {
            files.grant(i.to_string(), 1, later).unwrap();
        }
        assert!(files.grant("trop".into(), 1, later).is_err());
        // Asking again for one of them takes no more room.
        files.grant("5".into(), 1, later).unwrap();

        files.grant("encore".into(), 1, begin + FORGOTTEN).unwrap();
        assert!(files.take_grant(first).is_none());
    }
}
