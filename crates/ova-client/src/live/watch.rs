//! The films of the others: one thread for each that is on the screen.

use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ova_media::video::{Assembler, Decoder, Received, Yuv};
use ova_media::{MediaError, MediaPacket};
use ova_proto::{ClientMsg, UserId, VideoSource};
use tokio::sync::mpsc;

use super::view::View;
use crate::app::AppEvent;
use crate::remote::Remote;

/// Packets that may wait for the thread: a very large picture.
const WAITING: usize = 2048;

/// How often to look for what is missing, and otherwise for a change of size.
const LOOK: Duration = Duration::from_millis(10);
const GLANCE: Duration = Duration::from_millis(100);

/// Largest picture accepted, in pixels: what a screen in ultra-high definition takes.
const LARGEST: u32 = 3840 * 2176;

/// How long the journey to the server and back is supposed to be, for want of
/// better knowledge.
const USUAL_JOURNEY: Duration = Duration::from_millis(60);

/// Someone's film, watched until this is dropped.
#[derive(Debug)]
pub struct Watching {
    user: UserId,
    source: VideoSource,
    remote: Remote,
    packets: SyncSender<MediaPacket>,
    view: Arc<View>,
}

impl Watching {
    /// Ask for someone's film.
    pub fn start(
        user: UserId,
        source: VideoSource,
        remote: &Remote,
        events: mpsc::Sender<AppEvent>,
    ) -> Self {
        let (packets, incoming) = sync_channel(WAITING);
        let view = Arc::new(View::default());
        let work = Work {
            user,
            source,
            remote: remote.clone(),
            view: view.clone(),
            events,
        };
        let started = std::thread::Builder::new()
            .name("projection".into())
            .spawn(move || work.run(&incoming));
        if let Err(e) = started {
            tracing::error!("fil d'exécution refusé : {e}");
        }
        let watching = Self {
            user,
            source,
            remote: remote.clone(),
            packets,
            view,
        };
        watching.ask();
        watching
    }

    /// Tell the server that it is wanted.
    pub fn ask(&self) {
        let (user, source, on) = (self.user, self.source, true);
        let _ = self.remote.send(ClientMsg::WatchVideo { user, source, on });
    }

    /// What it shows.
    pub fn view(&self) -> &Arc<View> {
        &self.view
    }

    /// Take in a packet; it is lost if the thread is overwhelmed.
    pub fn push(&self, packet: MediaPacket) {
        let _ = self.packets.try_send(packet);
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        let (user, source) = (self.user, self.source);
        let on = false;
        let _ = self.remote.send(ClientMsg::WatchVideo { user, source, on });
    }
}

struct Work {
    user: UserId,
    source: VideoSource,
    remote: Remote,
    view: Arc<View>,
    events: mpsc::Sender<AppEvent>,
}

impl Work {
    fn run(&self, incoming: &Receiver<MediaPacket>) {
        let begun = Instant::now();
        let mut assembler = Assembler::new(Duration::ZERO);
        let mut decoder = None;
        let mut last: Option<Yuv> = None;
        let mut journey = USUAL_JOURNEY;
        let mut measure_at = Duration::ZERO;
        loop {
            let patience = if assembler.is_waiting() { LOOK } else { GLANCE };
            let now = match incoming.recv_timeout(patience) {
                Ok(packet) => {
                    let now = begun.elapsed();
                    assembler.push(packet, now);
                    while let Ok(packet) = incoming.try_recv() {
                        assembler.push(packet, now);
                    }
                    now
                }
                Err(RecvTimeoutError::Timeout) => begun.elapsed(),
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let pictures: Vec<Received> = std::iter::from_fn(|| assembler.take()).collect();
            match Self::latest(&mut decoder, &pictures) {
                Ok(None) => {}
                Ok(picture) => {
                    last = picture;
                    self.show(last.as_ref());
                }
                Err(e) => {
                    tracing::debug!("vidéo de {} illisible : {e}", self.user);
                    decoder = None;
                    assembler.is_damaged();
                }
            }
            if self.view.is_stale() {
                self.show(last.as_ref());
            }
            if now >= measure_at {
                measure_at = now + Duration::from_secs(1);
                journey = self.remote.stats().map_or(USUAL_JOURNEY, |s| s.rtt);
            }
            let needs = assembler.needs(now, journey);
            let (user, source) = (self.user, self.source);
            if needs.key {
                let _ = self
                    .remote
                    .send(ClientMsg::RequestKeyframe { user, source });
            }
            if !needs.packets.is_empty() {
                let _ = self.remote.send(ClientMsg::ResendVideo {
                    user,
                    source,
                    packets: needs.packets,
                });
            }
        }
    }

    fn show(&self, picture: Option<&Yuv>) {
        if let Some(picture) = picture {
            self.view.put(&picture.view(), false, &self.events);
        }
    }

    /// Decompress pictures; only the last one is worth showing.
    fn latest(
        decoder: &mut Option<Decoder>,
        pictures: &[Received],
    ) -> Result<Option<Yuv>, MediaError> {
        let mut last = None;
        for (i, picture) in pictures.iter().enumerate() {
            let decoder = match decoder {
                Some(decoder) => decoder,
                None => decoder.insert(Decoder::new(LARGEST)?),
            };
            let seen = decoder.decode(&picture.data)?;
            let is_last = i + 1 == pictures.len();
            last = seen.filter(|_| is_last).map(|s| s.view().to_yuv());
        }
        Ok(last)
    }
}
