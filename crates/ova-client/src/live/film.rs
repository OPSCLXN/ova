//! What the user shows: their camera or a screen.
//!
//! A [`Film`] first only shows the user what it sees. Nothing leaves the computer
//! until [`Film::share`]. A thread takes the pictures, compresses them and queues
//! their packets; when the network does not keep up, it makes fewer and coarser ones
//! rather than let the others see the past.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use ova_media::sight::{self, Sight, Wish};
use ova_media::video::{fitted, Cutter, Encoder, Footage, Recent, Yuv};
use ova_media::{MediaError, MediaStream};
use ova_proto::VideoSource;
use tokio::sync::mpsc;

use super::lock;
use super::view::View;
use crate::app::AppEvent;
use crate::config::{Quality, Video};
use crate::remote::Remote;

/// How long to wait for a picture before looking at what is wanted.
const PATIENCE: Duration = Duration::from_millis(150);

/// Even if nothing moves, a picture is sent this often: whoever watches knows that
/// the film goes on.
const STILL: Duration = Duration::from_secs(1);

/// Beyond this delay, the network does not keep up.
const LATE: Duration = Duration::from_millis(250);

/// Ticks per second of the time written on pictures.
const CLOCK: u64 = 90_000;

/// Size, pictures per second and kilobits per second of a film.
#[must_use]
pub fn figures(source: VideoSource, quality: Quality) -> (Wish, u32) {
    let (size, rate, kbps) = match (source, quality) {
        (VideoSource::Camera, Quality::Econome) => ((320, 180), 12, 180),
        (VideoSource::Camera, Quality::Normale) => ((640, 360), 15, 600),
        (VideoSource::Camera, Quality::Haute) => ((1280, 720), 20, 1800),
        (VideoSource::Screen, Quality::Econome) => ((960, 540), 6, 500),
        (VideoSource::Screen, Quality::Normale) => ((1280, 720), 10, 1600),
        (VideoSource::Screen, Quality::Haute) => ((1920, 1080), 12, 3200),
    };
    (Wish { size, rate }, kbps)
}

/// A camera or a screen at work, until this is dropped.
#[derive(Debug)]
pub struct Film {
    /// Tells its events from those of another.
    pub id: u64,
    /// Which of the two.
    pub source: VideoSource,
    control: Arc<Control>,
}

/// What the thread and its owner share.
#[derive(Debug, Default)]
struct Control {
    view: Arc<View>,
    stop: AtomicBool,
    quality: Mutex<Quality>,
    /// Whether the user sees themselves as in a mirror.
    mirrored: AtomicBool,
    /// Where it is sent, with the most it may take (kbit/s), once shared.
    outlet: Mutex<Option<(Remote, u32)>>,
    /// That is new: begin from the beginning.
    outlet_changed: AtomicBool,
    key_wanted: AtomicBool,
    /// The last packets sent, in case some get lost.
    recent: Mutex<Recent<Bytes>>,
}

impl Film {
    /// Open a camera or a screen, for the user's eyes only.
    #[must_use]
    pub fn start(
        id: u64,
        source: VideoSource,
        device: String,
        video: &Video,
        sight: Arc<dyn Sight>,
        events: mpsc::Sender<AppEvent>,
    ) -> Self {
        let control = Arc::new(Control {
            quality: Mutex::new(video.quality),
            mirrored: AtomicBool::new(video.mirror && source == VideoSource::Camera),
            ..Control::default()
        });
        let work = Work {
            control: control.clone(),
            source,
            events: events.clone(),
        };
        let started = std::thread::Builder::new()
            .name("film".into())
            .spawn(move || {
                if let Err(e) = work.run(&*sight, &device) {
                    let _ = events.blocking_send(AppEvent::FilmLost(id, e.to_string()));
                }
            });
        if let Err(e) = started {
            tracing::error!("fil d'exécution refusé : {e}");
        }
        Self {
            id,
            source,
            control,
        }
    }

    /// What it sees.
    #[must_use]
    pub fn view(&self) -> &Arc<View> {
        &self.control.view
    }

    /// Whether others see it too.
    #[must_use]
    pub fn is_shared(&self) -> bool {
        lock(&self.control.outlet).is_some()
    }

    /// From now on, send it to the others, through a server that takes `limit`
    /// kilobits per second from each of them.
    pub fn share(&self, remote: Remote, limit: u32) {
        // The rest is for the voice, the other film, and packets sent again.
        let percent = match self.source {
            VideoSource::Camera => 30,
            VideoSource::Screen => 55,
        };
        let most = (limit / 100).saturating_mul(percent).max(50);
        *lock(&self.control.outlet) = Some((remote, most));
        self.control.outlet_changed.store(true, Ordering::Relaxed);
    }

    /// Make it better, or lighter.
    pub fn set_quality(&self, quality: Quality) {
        *lock(&self.control.quality) = quality;
    }

    /// Swap left and right, for the user only.
    pub fn set_mirrored(&self, mirrored: bool) {
        self.control.mirrored.store(mirrored, Ordering::Relaxed);
    }

    /// Someone needs a picture that depends on no other.
    pub fn want_key(&self) {
        self.control.key_wanted.store(true, Ordering::Relaxed);
    }

    /// Send these packets again.
    pub fn resend(&self, packets: &[u16]) {
        let Some((remote, _)) = lock(&self.control.outlet).clone() else {
            return;
        };
        let recent = lock(&self.control.recent);
        for packet in packets.iter().filter_map(|n| recent.get(*n)) {
            remote.video().push(packet.clone());
        }
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
    }
}

/// How much to send, according to how well it leaves.
#[derive(Debug)]
struct Pace {
    most: u32,
    now: u32,
    /// When the rate last changed, or could not have been raised.
    since: Instant,
}

impl Pace {
    fn new(most: u32) -> Self {
        Self {
            most,
            now: most,
            since: Instant::now(),
        }
    }

    /// The network is `lag` behind. Returns whether to leave out the next picture.
    fn is_late(&mut self, lag: Duration, now: Instant) -> bool {
        let late = lag > LATE;
        let waited = now.saturating_duration_since(self.since);
        if late {
            if waited > Duration::from_secs(1) {
                self.now = (self.now * 7 / 10).max(self.most / 10).max(50);
                self.since = now;
            }
        } else if waited > Duration::from_secs(4) && self.now < self.most {
            self.now = (self.now * 12 / 10).min(self.most);
            self.since = now;
        }
        late
    }
}

/// A film being sent.
struct Sending {
    /// What it was made for.
    quality: Quality,
    remote: Remote,
    encoder: Encoder,
    cutter: Cutter,
    pace: Pace,
}

struct Work {
    control: Arc<Control>,
    source: VideoSource,
    events: mpsc::Sender<AppEvent>,
}

impl Work {
    fn open(
        &self,
        sight: &dyn Sight,
        device: &str,
        wish: Wish,
    ) -> Result<Box<dyn sight::Film>, MediaError> {
        match self.source {
            VideoSource::Camera => sight.film_camera(device, wish),
            VideoSource::Screen => sight.film_screen(device, wish),
        }
    }

    fn run(&self, sight: &dyn Sight, device: &str) -> Result<(), MediaError> {
        let mut quality = *lock(&self.control.quality);
        let (mut wish, _) = figures(self.source, quality);
        let mut film = Some(self.open(sight, device, wish)?);
        let begun = Instant::now();
        let mut due = Duration::ZERO;
        let mut last: Option<Yuv> = None;
        let mut last_sent = Instant::now();
        let mut sending: Option<Sending> = None;
        while !self.control.stop.load(Ordering::Relaxed) {
            let wanted = *lock(&self.control.quality);
            if wanted != quality {
                quality = wanted;
                (wish, _) = figures(self.source, quality);
                // A camera has to be set again. Not a screen: it is seen whole
                // anyway, and the system might ask the user which one again.
                match self.source {
                    VideoSource::Camera => film = None,
                    VideoSource::Screen => film.iter_mut().for_each(|f| f.set_rate(wish.rate)),
                }
            }
            let film = match &mut film {
                Some(film) => film,
                None => film.insert(self.open(sight, device, wish)?),
            };
            let period = Duration::from_secs(1) / wish.rate;
            let mut picture = None;
            film.next(PATIENCE, &mut |raw| {
                // Cameras often give more than is asked for. Screens keep to it, and
                // may not say again what is left out.
                let now = begun.elapsed();
                if now + period / 4 >= due || self.source == VideoSource::Screen {
                    due = (due + period).max(now);
                    picture = Yuv::from_raw(raw, fitted((raw.width, raw.height), wish.size));
                }
            })?;
            let fresh = picture.is_some();
            last = picture.or(last);
            let view = &self.control.view;
            if let Some(picture) = last.as_ref().filter(|_| fresh || view.is_stale()) {
                let mirrored = self.control.mirrored.load(Ordering::Relaxed);
                view.put(&picture.view(), mirrored, &self.events);
            }
            let Some(sending) = self.sending(&mut sending, quality)? else {
                continue;
            };
            let key = self.control.key_wanted.load(Ordering::Relaxed);
            if let Some(picture) = &last {
                if fresh || key || last_sent.elapsed() >= STILL {
                    self.send(sending, picture, begun.elapsed())?;
                    last_sent = Instant::now();
                }
            }
        }
        Ok(())
    }

    /// Get ready to send, if the film is shared.
    fn sending<'a>(
        &self,
        sending: &'a mut Option<Sending>,
        quality: Quality,
    ) -> Result<Option<&'a mut Sending>, MediaError> {
        let changed = self.control.outlet_changed.swap(false, Ordering::Relaxed);
        if changed || sending.as_ref().is_none_or(|s| s.quality != quality) {
            let Some((remote, most)) = lock(&self.control.outlet).clone() else {
                return Ok(None);
            };
            let (wish, kbps) = figures(self.source, quality);
            let kbps = kbps.min(most);
            let (footage, stream) = match self.source {
                VideoSource::Camera => (Footage::Camera, MediaStream::Camera),
                VideoSource::Screen => (Footage::Screen, MediaStream::Screen),
            };
            // Any number will do to begin with, as long as it is not always the same.
            let first = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |t| t.subsec_micros() as u16);
            *sending = Some(Sending {
                quality,
                remote,
                encoder: Encoder::new(footage, kbps, wish.rate)?,
                cutter: Cutter::new(stream, first),
                pace: Pace::new(kbps),
            });
        }
        Ok(sending.as_mut())
    }

    fn send(&self, to: &mut Sending, picture: &Yuv, at: Duration) -> Result<(), MediaError> {
        let queue = to.remote.video();
        let late = to.pace.is_late(queue.lag(), Instant::now());
        to.encoder.set_rate(to.pace.now);
        if late {
            return Ok(());
        }
        if self.control.key_wanted.swap(false, Ordering::Relaxed) {
            to.encoder.want_key();
        }
        let Some(coded) = to.encoder.encode(picture, at)? else {
            return Ok(());
        };
        let stamp = (at.as_micros() as u64 * CLOCK / 1_000_000) as u32;
        let packets = to.cutter.cut(&coded, stamp);
        let mut recent = lock(&self.control.recent);
        for (number, packet) in packets {
            let packet = Bytes::from(packet);
            recent.keep(number, packet.clone());
            queue.push(packet);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_network_gets_less_and_a_better_one_more_again() {
        let mut pace = Pace::new(1000);
        let mut now = Instant::now();
        let mut rates = Vec::new();
        let (slow, quick) = (Duration::from_millis(400), Duration::from_millis(20));
        for i in 0..600 {
            now += Duration::from_millis(100);
            let lag = if i < 200 { slow } else { quick };
            assert_eq!(pace.is_late(lag, now), i < 200);
            if rates.last() != Some(&pace.now) {
                rates.push(pace.now);
            }
        }
        assert_eq!(rates[..3], [1000, 700, 490]);
        assert!(rates.contains(&100), "{rates:?}");
        assert!(!rates.iter().any(|r| *r < 100), "{rates:?}");
        assert!(*rates.last().unwrap() > 400, "{rates:?}");
        for _ in 0..600 {
            now += Duration::from_millis(100);
            pace.is_late(quick, now);
        }
        assert_eq!(pace.now, 1000);
    }

    #[test]
    fn better_quality_costs_more() {
        for source in [VideoSource::Camera, VideoSource::Screen] {
            let all = [Quality::Econome, Quality::Normale, Quality::Haute];
            let all = all.map(|q| figures(source, q));
            assert!(all.is_sorted_by_key(|(w, kbps)| (w.size.0, *kbps)));
        }
    }
}
