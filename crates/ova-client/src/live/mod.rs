//! What is live in a call: the user's voice goes out, everyone else's comes in.
//!
//! Nothing of it runs on the thread that draws, which only gives orders and takes
//! in [`LiveEvent`]s. Dropping [`Live`] stops everything: the microphone is let go
//! at once.

mod chime;
mod voice;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use bytes::Bytes;
use ova_media::sound::{Heard, Sound, SoundStream, Wanted};
use ova_media::voice::Mixer;
use ova_media::{split_sender, MediaPacket, MediaStream};
use ova_proto::UserId;
use tokio::sync::mpsc;

use crate::app::AppEvent;
use crate::config::Audio;
use crate::remote::Remote;

pub use chime::{Chime, Ringer};

/// Received packets that may wait to be dealt with; beyond that they are late
/// anyway.
const WAITING: usize = 512;

/// Something that happened in a call.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// Who can be heard speaking, the user included.
    Speaking(BTreeSet<UserId>),
    /// Loudness of the microphone, from 0 to 1.
    Level(f32),
    /// Something the user should know about their microphone or speakers.
    Notice {
        /// What to say.
        text: String,
        /// Whether something does not work.
        bad: bool,
    },
    /// The user is speaking although their microphone is cut.
    Unheard,
}

/// Where the user's voice goes.
#[derive(Debug, Clone)]
pub enum Outlet {
    /// To the others.
    Call(Remote),
    /// To the user, a second later, to hear what the others would.
    Myself,
}

/// What is wanted of the voice of a call, looked at by the thread that takes care
/// of it.
#[derive(Debug, Default)]
struct Wishes {
    /// Goes up with every change.
    version: u64,
    muted: bool,
    deafened: bool,
    /// Whether to report the microphone's level.
    metering: bool,
    audio: Audio,
    volumes: BTreeMap<UserId, u16>,
    chimes: Vec<Chime>,
    stop: bool,
}

/// What threads share.
#[derive(Debug)]
struct Shared {
    wishes: Mutex<Wishes>,
    /// Who is there: nobody else is listened to.
    people: Mutex<BTreeSet<UserId>>,
    mixer: Mutex<Mixer>,
    /// Where time is counted from.
    epoch: Instant,
}

/// A lock is only held for short and simple work: what it protects stays sound
/// even if a thread stopped in the middle.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A call, live, until this is dropped.
#[derive(Debug)]
pub struct Live {
    /// Tells its events from those of another.
    pub id: u64,
    shared: Arc<Shared>,
    remote: Option<Remote>,
    reception: Option<tokio::task::JoinHandle<()>>,
}

impl Live {
    /// Open the microphone and the speakers, and begin. What happens is told to
    /// `events` under this `id`.
    #[must_use]
    pub fn start(
        id: u64,
        me: UserId,
        outlet: Outlet,
        sound: Arc<dyn Sound>,
        audio: Audio,
        events: mpsc::Sender<AppEvent>,
    ) -> Self {
        let shared = Arc::new(Shared {
            wishes: Mutex::new(Wishes {
                version: 1,
                audio,
                ..Wishes::default()
            }),
            people: Mutex::default(),
            mixer: Mutex::default(),
            epoch: Instant::now(),
        });
        let mut remote = None;
        let mut reception = None;
        if let Outlet::Call(r) = &outlet {
            let (sink, packets) = mpsc::channel(WAITING);
            r.set_media_sink(Some(sink));
            remote = Some(r.clone());
            reception = Some(tokio::spawn(receive(packets, shared.clone())));
        }
        voice::Engine::start(id, me, outlet, sound, shared.clone(), events);
        Self {
            id,
            shared,
            remote,
            reception,
        }
    }

    /// Whether the microphone's loudness is being told.
    #[must_use]
    pub fn is_metering(&self) -> bool {
        lock(&self.shared.wishes).metering
    }

    fn wish(&self, change: impl FnOnce(&mut Wishes)) {
        let mut wishes = lock(&self.shared.wishes);
        change(&mut wishes);
        wishes.version += 1;
    }

    /// Cut or open the microphone.
    pub fn set_muted(&self, muted: bool) {
        self.wish(|w| w.muted = muted);
    }

    /// Hear the others or not.
    pub fn set_deafened(&self, deafened: bool) {
        self.wish(|w| w.deafened = deafened);
    }

    /// Whether to tell how loud the microphone is.
    pub fn set_metering(&self, metering: bool) {
        self.wish(|w| w.metering = metering);
    }

    /// Use these devices, treat the voice this way.
    pub fn set_audio(&self, audio: Audio) {
        self.wish(|w| w.audio = audio);
    }

    /// Loudness of someone in particular, in percent.
    pub fn set_volume_of(&self, user: UserId, percent: u16) {
        self.wish(|w| {
            w.volumes.insert(user, percent);
        });
    }

    /// Play a short sound over the voices.
    pub fn chime(&self, chime: Chime) {
        self.wish(|w| w.chimes.push(chime));
    }

    /// Only these people are there.
    pub fn set_people(&self, people: &BTreeSet<UserId>) {
        lock(&self.shared.people).clone_from(people);
        lock(&self.shared.mixer).retain(|p| people.contains(&p));
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.wish(|w| w.stop = true);
        if let Some(remote) = &self.remote {
            remote.set_media_sink(None);
        }
        if let Some(reception) = &self.reception {
            reception.abort();
        }
    }
}

/// Hand out what the others send.
async fn receive(mut packets: mpsc::Receiver<Bytes>, shared: Arc<Shared>) {
    while let Some(datagram) = packets.recv().await {
        let Some((sender, packet)) = split_sender(&datagram) else {
            continue;
        };
        if !lock(&shared.people).contains(&sender) {
            continue; // from a call just left
        }
        let Some(packet) = MediaPacket::decode(packet) else {
            continue;
        };
        if packet.stream == MediaStream::Audio {
            let now = shared.epoch.elapsed();
            if let Err(e) = lock(&shared.mixer).push(sender, packet, now) {
                tracing::warn!("voix illisible : {e}");
            }
        }
    }
}

/// Open a device: the one chosen or, if it is not there any more, the system's
/// choice. Says so in the second case.
fn open(
    chosen: &str,
    mut with: impl FnMut(&str) -> Result<SoundStream, ova_media::MediaError>,
) -> (Result<SoundStream, String>, bool) {
    match with(chosen) {
        Ok(stream) => (Ok(stream), false),
        Err(e) if chosen.is_empty() => (Err(e.to_string()), false),
        Err(_) => (with("").map_err(|e| e.to_string()), true),
    }
}

/// Open the microphone.
fn open_microphone(
    sound: &dyn Sound,
    chosen: &str,
    heard: impl Fn() -> Heard,
) -> (Result<SoundStream, String>, bool) {
    open(chosen, |id| sound.listen(id, heard()))
}

/// Open the speakers, for one channel.
fn open_speakers(
    sound: &dyn Sound,
    chosen: &str,
    fill: impl Fn() -> Wanted,
) -> (Result<SoundStream, String>, bool) {
    open(chosen, |id| sound.play(id, 1, fill()))
}
