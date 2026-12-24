//! The voice of a call: one thread between the microphone, the network and the
//! speakers.

use std::collections::{BTreeSet, VecDeque};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ova_media::sound::{Heard, Sound, SoundStream, Wanted};
use ova_media::voice::{Talker, VoiceSettings};
use ova_media::MediaPacket;
use ova_proto::UserId;
use tokio::sync::mpsc;

use super::{lock, open_microphone, open_speakers, LiveEvent, Outlet, Shared};
use crate::app::AppEvent;
use crate::config::Audio;

/// Pieces of sound that may wait: over a second, more than any hiccup of this
/// thread but opening a device.
const PIECES: usize = 256;

/// How often the state of things is told.
const REPORT: Duration = Duration::from_millis(80);

/// How often a device that failed is tried again.
const RETRY: Duration = Duration::from_secs(3);

/// How much later the user hears themselves when testing.
const ECHO: Duration = Duration::from_secs(1);

/// Fewest packets lost in a hundred that are planned for.
const USUAL_LOSS: u8 = 3;

/// Some sound.
enum Piece {
    /// From the microphone.
    Heard(Vec<f32>),
    /// Given to the speakers.
    Played(Vec<f32>),
}

/// How the settings translate for the voice.
fn settings(audio: &Audio) -> VoiceSettings {
    VoiceSettings {
        gain: f32::from(audio.gain) / 100.0,
        echo: audio.echo,
        noise: audio.noise,
        level: audio.level,
        gate: audio.gate,
        ..VoiceSettings::default()
    }
}

/// A device, or why there is none.
#[derive(Default)]
struct Slot {
    stream: Option<SoundStream>,
    /// What was last told of it.
    told: Option<String>,
    /// When to try again.
    again: Option<Instant>,
}

impl Slot {
    /// Whether it must be opened now.
    fn is_due(&mut self) -> bool {
        if self.stream.as_ref().is_some_and(SoundStream::is_lost) {
            self.stream = None;
            self.again = None;
        }
        self.stream.is_none() && self.again.is_none_or(|t| t <= Instant::now())
    }

    /// Take note of an attempt. What to tell the user, if anything new, and whether
    /// it is bad news.
    fn tried(
        &mut self,
        what: &str,
        result: Result<SoundStream, String>,
        other: bool,
    ) -> Option<(String, bool)> {
        let (text, bad) = match result {
            Ok(stream) => {
                self.stream = Some(stream);
                self.again = None;
                let instead = "introuvable : celui du système est utilisé";
                (other.then(|| format!("{what} choisi {instead}")), false)
            }
            Err(why) => {
                self.again = Some(Instant::now() + RETRY);
                (Some(format!("{what} indisponible : {why}")), true)
            }
        };
        if text == self.told {
            return None;
        }
        let recovered = text
            .is_none()
            .then(|| format!("{what} de nouveau disponible"));
        self.told.clone_from(&text);
        text.or(recovered).map(|t| (t, bad))
    }

    /// Use another one.
    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Takes care of the voice of a call.
pub struct Engine {
    id: u64,
    me: UserId,
    outlet: Outlet,
    sound: Arc<dyn Sound>,
    shared: Arc<Shared>,
    events: mpsc::Sender<AppEvent>,

    pieces: SyncSender<Piece>,
    talker: Talker,
    /// The version of the wishes in force.
    version: u64,
    audio: Audio,
    muted: bool,
    metering: bool,
    microphone: Slot,
    speakers: Slot,
    /// Without speakers, up to when the voices were played for nobody.
    unheard_until: Duration,
    /// What the user said, on its way back to them.
    echo: VecDeque<(Duration, MediaPacket)>,

    /// What was last told.
    speaking: Option<BTreeSet<UserId>>,
    warned: bool,
    report_at: Instant,
    /// Packets sent and lost when last looked at.
    traffic: (u64, u64),
    traffic_at: Instant,
}

impl Engine {
    /// Take care of a call until told to stop.
    pub fn start(
        id: u64,
        me: UserId,
        outlet: Outlet,
        sound: Arc<dyn Sound>,
        shared: Arc<Shared>,
        events: mpsc::Sender<AppEvent>,
    ) {
        let run = move || {
            let (pieces, received) = sync_channel(PIECES);
            let audio = lock(&shared.wishes).audio.clone();
            let talker = match Talker::new(settings(&audio)) {
                Ok(talker) => talker,
                Err(e) => return tracing::error!("pas de voix : {e}"),
            };
            let now = Instant::now();
            let engine = Self {
                id,
                me,
                outlet,
                sound,
                shared,
                events,
                pieces,
                talker,
                version: 0,
                audio,
                muted: false,
                metering: false,
                microphone: Slot::default(),
                speakers: Slot::default(),
                unheard_until: Duration::ZERO,
                echo: VecDeque::new(),
                speaking: None,
                warned: false,
                report_at: now,
                traffic: (0, 0),
                traffic_at: now,
            };
            engine.run(&received);
        };
        if let Err(e) = std::thread::Builder::new().name("voix".into()).spawn(run) {
            tracing::error!("pas de voix : {e}");
        }
    }

    fn run(mut self, pieces: &Receiver<Piece>) {
        while self.obey() {
            self.open_devices();
            match pieces.recv_timeout(Duration::from_millis(20)) {
                Ok(Piece::Heard(samples)) => self.hear(&samples),
                Ok(Piece::Played(samples)) => self.talker.play(&samples),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.return_echo();
            self.play_for_nobody();
            if Instant::now() >= self.report_at {
                self.report_at = Instant::now() + REPORT;
                self.report();
            }
        }
        for (person, stats) in lock(&self.shared.mixer).stats() {
            tracing::info!("voix de {person} : {stats:?}");
        }
    }

    /// Do as wished. `false` when it is over.
    fn obey(&mut self) -> bool {
        let mut wishes = lock(&self.shared.wishes);
        if wishes.stop {
            return false;
        }
        if wishes.version == self.version {
            return true;
        }
        self.version = wishes.version;
        self.metering = wishes.metering;
        if wishes.muted != self.muted {
            self.muted = wishes.muted;
            self.warned = false;
            self.talker.set_muted(self.muted);
        }
        let mut mixer = lock(&self.shared.mixer);
        mixer.set_deaf(wishes.deafened);
        mixer.set_volume(f32::from(wishes.audio.volume) / 100.0);
        for (person, percent) in &wishes.volumes {
            mixer.set_volume_of(*person, f32::from(*percent) / 100.0);
        }
        for chime in wishes.chimes.drain(..) {
            mixer.chime(chime.sound());
        }
        drop(mixer);
        if wishes.audio != self.audio {
            let before = std::mem::replace(&mut self.audio, wishes.audio.clone());
            drop(wishes);
            self.talker.set_settings(settings(&self.audio));
            if self.audio.input != before.input {
                self.microphone.reset();
            }
            if self.audio.output != before.output {
                self.speakers.reset();
            }
        }
        true
    }

    fn open_devices(&mut self) {
        if self.microphone.is_due() {
            let heard = || {
                let pieces = self.pieces.clone();
                Box::new(move |samples: &[f32]| {
                    // A thread that cannot keep up catches up by losing some.
                    let _ = pieces.try_send(Piece::Heard(samples.to_vec()));
                }) as Heard
            };
            let (result, other) = open_microphone(&*self.sound, &self.audio.input, heard);
            let news = self.microphone.tried("Micro", result, other);
            self.notice(news);
        }
        if self.speakers.is_due() {
            let fill = || {
                let (shared, pieces) = (self.shared.clone(), self.pieces.clone());
                Box::new(move |samples: &mut [f32]| {
                    lock(&shared.mixer).read(samples, shared.epoch.elapsed());
                    let _ = pieces.try_send(Piece::Played(samples.to_vec()));
                }) as Wanted
            };
            let (result, other) = open_speakers(&*self.sound, &self.audio.output, fill);
            let news = self.speakers.tried("Haut-parleur", result, other);
            self.notice(news);
            self.unheard_until = self.shared.epoch.elapsed();
        }
    }

    fn notice(&self, news: Option<(String, bool)>) {
        if let Some((text, bad)) = news {
            tracing::info!("{text}");
            self.tell(LiveEvent::Notice { text, bad });
        }
    }

    fn tell(&self, event: LiveEvent) -> bool {
        self.events.try_send(AppEvent::Live(self.id, event)).is_ok()
    }

    /// The microphone heard something.
    fn hear(&mut self, samples: &[f32]) {
        let now = self.shared.epoch.elapsed();
        let Self {
            talker,
            outlet,
            echo,
            ..
        } = self;
        talker.hear(samples, now, |packet| match outlet {
            Outlet::Call(remote) => {
                remote.send_media(packet.encode().into());
            }
            Outlet::Myself => echo.push_back((now + ECHO, packet)),
        });
    }

    /// Give the user what they said a moment ago.
    fn return_echo(&mut self) {
        let now = self.shared.epoch.elapsed();
        while let Some((_, packet)) = self.echo.pop_front_if(|(at, _)| *at <= now) {
            let _ = lock(&self.shared.mixer).push(self.me, packet, now);
        }
    }

    /// Without speakers, voices still go by, so that one sees who speaks.
    fn play_for_nobody(&mut self) {
        if self.speakers.stream.is_some() {
            return;
        }
        let mut nowhere = [0.0; 480];
        let piece = Duration::from_millis(10);
        while self.unheard_until + piece <= self.shared.epoch.elapsed() {
            self.unheard_until += piece;
            lock(&self.shared.mixer).read(&mut nowhere, self.unheard_until);
        }
    }

    /// Tell what is new.
    fn report(&mut self) {
        let mut speaking: BTreeSet<UserId> = lock(&self.shared.mixer).speaking().collect();
        if matches!(self.outlet, Outlet::Myself) {
            speaking.clear();
        }
        if self.talker.is_speaking() {
            speaking.insert(self.me);
        }
        if self.speaking.as_ref() != Some(&speaking)
            && self.tell(LiveEvent::Speaking(speaking.clone()))
        {
            self.speaking = Some(speaking);
        }
        if self.metering {
            self.tell(LiveEvent::Level(self.talker.loudness()));
        }
        if self.muted && !self.warned && self.talker.speaks_unheard() {
            self.warned = self.tell(LiveEvent::Unheard);
        }
        self.look_at_traffic();
    }

    /// Repeat more when more gets lost.
    fn look_at_traffic(&mut self) {
        if self.traffic_at.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.traffic_at = Instant::now();
        let Outlet::Call(remote) = &self.outlet else {
            return;
        };
        let Some(stats) = remote.stats() else { return };
        let (sent, lost) = std::mem::replace(&mut self.traffic, (stats.sent, stats.lost));
        // The counts start again with a new connection.
        let sent = stats.sent.saturating_sub(sent);
        let lost = stats.lost.saturating_sub(lost);
        if sent >= 20 {
            let percent = (lost * 100 / sent).min(30) as u8;
            self.talker.expect_loss(percent.max(USUAL_LOSS));
        }
    }
}
