//! Plays a file: its sound and its pictures, together.
//!
//! The speakers set the pace: they ask for sound when they need some, what they were
//! given says how far the file is, and each picture is shown when its time has come.
//! A picture a few hundredths of a second late goes unnoticed; a sound that waits for
//! a picture does not.
//!
//! Nothing of it runs on the thread that asks for it: one thread opens the file and
//! gets its sound ready, one its pictures, a third shows them.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ova_core::panics::contain;

use super::open::{open, Opened};
use super::outside::{Leash, PROGRAM};
use super::{Music, Picture, Pictures, Tags};
use crate::sound::{Sound, SoundStream};
use crate::video::{Colours, YuvView};
use crate::voice::{Limiter, SAMPLE_RATE};
use crate::MediaError;

/// Samples made ready ahead: half a second, for both ears.
const AHEAD: usize = SAMPLE_RATE as usize;

/// Samples without which playing does not begin.
const ENOUGH: usize = SAMPLE_RATE as usize / 10;

/// Pictures made ready ahead.
const PICTURES: usize = 4;

/// How long the sound waits for a picture after a jump.
const PATIENCE: Duration = Duration::from_secs(2);

/// Samples it takes a sound to come or to go: at once, it would click.
const RAMP: usize = SAMPLE_RATE as usize / 200;

/// Speakers are let go after this much silence.
const IDLE: Duration = Duration::from_secs(3);

/// Speakers that ask for nothing for so long do not work.
const STUCK: Duration = Duration::from_millis(1500);

/// When to try speakers again.
const RETRY: Duration = Duration::from_secs(3);

/// How often time goes by without speakers.
const STEP: Duration = Duration::from_millis(10);

/// How often to look at what nobody tells.
const LOOK: Duration = Duration::from_millis(100);

/// Where pictures are shown.
pub trait Screen: Send {
    /// Show this picture, meant to be seen at this `size`.
    fn show(&mut self, picture: &YuvView<'_>, colours: Colours, size: (u32, u32));

    /// Whether the last one must be shown again, its place having changed.
    fn wants_again(&self) -> bool;
}

/// How the playing of a file is going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// It is being opened.
    Opening,
    /// It is heard and seen.
    Playing,
    /// It waits.
    Paused,
    /// It came to its end.
    Ended,
    /// It cannot be played.
    Failed {
        /// Why.
        why: String,
        /// Whether it could be with the program `ffmpeg`, which is not installed.
        needs_ffmpeg: bool,
    },
}

/// What is known of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct About {
    /// How long it lasts, if that is known.
    pub length: Option<Duration>,
    /// What it says of itself.
    pub tags: Tags,
    /// The size of its pictures, if it has some.
    pub size: Option<(u32, u32)>,
    /// What cannot be heard or seen of it, and why.
    pub missing: Option<String>,
    /// Whether that could be with the program `ffmpeg`, which is not installed.
    pub needs_ffmpeg: bool,
    /// Why the speakers cannot be heard, if they cannot.
    pub silent: Option<String>,
}

/// What a thread gets ready ahead.
struct Supply<T> {
    ready: VecDeque<T>,
    /// The jump after which it was made.
    of: Option<u64>,
    /// Nothing comes after it.
    over: bool,
}

impl<T> Default for Supply<T> {
    fn default() -> Self {
        Self {
            ready: VecDeque::new(),
            of: None,
            over: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Opening,
    Open,
    Ended,
    Failed { why: String, needs_ffmpeg: bool },
}

/// Speakers, and which.
type Speakers = (Arc<dyn Sound>, String);

/// Where everything meets. Held for a moment only: the speakers wait for it.
struct Deck {
    stage: Stage,
    about: About,
    closed: bool,
    paused: bool,
    volume: f32,
    /// Speakers to use from now on.
    speakers: Option<Speakers>,

    /// Jumps so far. What was made ready before the last one is of no use.
    jump: u64,
    /// Where the last one leads, and when it was asked for.
    from: Duration,
    jumped: Instant,
    /// Whether what it takes to go on from there was ready.
    begun: bool,
    /// Whether anything was heard or seen since.
    fed: bool,
    /// Frames of sound given since then, the last ones of them at once, and when.
    given: u64,
    last: u64,
    at: Instant,

    sound: Option<Supply<f32>>,
    film: Option<Supply<Picture>>,
    film_end: Duration,

    /// What was heard before a jump, dying away.
    tail: VecDeque<f32>,
    /// How loud it is by now, on its way to the volume wanted or to silence.
    level: f32,
    limiter: Limiter,
}

/// How long so many frames of sound last.
fn lasting(frames: u64) -> Duration {
    Duration::from_micros(frames * 1_000_000 / u64::from(SAMPLE_RATE))
}

impl Deck {
    fn new(speakers: Speakers, volume: f32, now: Instant) -> Self {
        Self {
            stage: Stage::Opening,
            about: About::default(),
            closed: false,
            paused: false,
            volume,
            speakers: Some(speakers),
            jump: 0,
            from: Duration::ZERO,
            jumped: now,
            begun: false,
            fed: false,
            given: 0,
            last: 0,
            at: now,
            sound: None,
            film: None,
            film_end: Duration::ZERO,
            tail: VecDeque::new(),
            level: 0.0,
            limiter: Limiter::default(),
        }
    }

    /// How far the file is.
    fn position(&self, now: Instant) -> Duration {
        let heard = now.saturating_duration_since(self.at);
        self.from + lasting(self.given - self.last) + heard.min(lasting(self.last))
    }

    fn jump_to(&mut self, to: Duration, now: Instant) {
        if let Some(sound) = &mut self.sound {
            self.tail.clear();
            for (i, s) in sound.ready.drain(..).take(2 * RAMP).enumerate() {
                let dying = 1.0 - (i / 2) as f32 / RAMP as f32;
                self.tail.push_back(s * self.level * dying);
            }
            sound.over = false;
        }
        if let Some(film) = &mut self.film {
            film.ready.clear();
            film.over = false;
        }
        self.level = 0.0;
        self.jump += 1;
        (self.from, self.jumped) = (to, now);
        (self.given, self.last, self.at) = (0, 0, now);
        (self.begun, self.fed) = (false, false);
        if self.stage == Stage::Ended {
            self.stage = Stage::Open;
        }
    }

    /// Whether what it takes to go on after the last jump is ready.
    fn is_ready(&self, now: Instant) -> bool {
        let jump = Some(self.jump);
        let sound = self.sound.as_ref();
        let sound = sound.is_none_or(|s| s.of == jump && (s.over || s.ready.len() >= ENOUGH));
        let film = self.film.as_ref().is_none_or(|f| f.of == jump);
        let late = now.saturating_duration_since(self.jumped) > PATIENCE;
        sound && (film || late)
    }

    /// Fill `out` with what is heard next, for both ears.
    fn play(&mut self, out: &mut [f32], now: Instant) {
        out.fill(0.0);
        let dying = self.tail.len().min(out.len());
        for (out, s) in out.iter_mut().zip(self.tail.drain(..dying)) {
            *out = s;
        }
        self.begun |= self.stage == Stage::Open && self.is_ready(now);
        let goes = self.begun && self.stage == Stage::Open && !self.paused && !self.closed;
        let wanted = if goes { self.volume } else { 0.0 };
        let mut count = 0;
        for pair in out.as_chunks_mut::<2>().0 {
            let step = 1.0 / RAMP as f32;
            self.level += (wanted - self.level).clamp(-step, step);
            if !goes && self.level == 0.0 {
                break;
            }
            let both = match &mut self.sound {
                Some(sound) if sound.ready.len() >= 2 => {
                    self.fed = true;
                    [sound.ready.pop_front(), sound.ready.pop_front()]
                        .map(Option::unwrap_or_default)
                }
                // Not ready: time stops.
                Some(sound) if !sound.over => {
                    self.level = 0.0;
                    break;
                }
                _ => [0.0; 2],
            };
            for (out, s) in pair.iter_mut().zip(both) {
                *out += s * self.level;
            }
            count += 1;
        }
        self.given += count;
        (self.last, self.at) = (count, now);
        self.limiter.apply(out);
    }

    /// The picture to show now, if there is a new one. `shown` is the last jump after
    /// which one was.
    fn due(&mut self, now: Instant, shown: &mut Option<u64>) -> Option<Picture> {
        let position = self.position(now);
        let film = self.film.as_mut().filter(|f| f.of == Some(self.jump))?;
        if *shown != film.of {
            // Even while it waits, one sees where one is.
            let first = film.ready.pop_front()?;
            *shown = film.of;
            self.fed |= first.at >= self.from;
            return Some(first);
        }
        let mut due = None;
        while let Some(picture) = film.ready.pop_front_if(|p| p.at <= position) {
            due = Some(picture);
        }
        due
    }

    /// How long until the next picture, at most.
    fn until_next(&self, now: Instant) -> Duration {
        let next = self.film.as_ref().and_then(|f| f.ready.front());
        match next {
            _ if self.paused || self.stage != Stage::Open => LOOK,
            Some(next) if self.begun => {
                let left = next.at.saturating_sub(self.position(now));
                left.clamp(Duration::from_millis(1), LOOK)
            }
            _ => STEP,
        }
    }

    /// Whether all was heard and seen.
    fn is_over(&self, now: Instant) -> bool {
        let sound = self.sound.as_ref();
        let sound = sound.is_none_or(|s| s.over && s.ready.len() < 2);
        let film = self.film.as_ref();
        let film = film.is_none_or(|f| f.over && f.ready.is_empty());
        let is_open = self.begun && self.stage == Stage::Open;
        is_open && sound && film && self.position(now) >= self.film_end
    }
}

struct Shared {
    deck: Mutex<Deck>,
    changed: Condvar,
    /// Stops the programs that help.
    leash: Leash,
    news: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn deck(&self) -> MutexGuard<'_, Deck> {
        self.deck.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, deck: MutexGuard<'a, Deck>, at_most: Duration) -> MutexGuard<'a, Deck> {
        let result = self.changed.wait_timeout(deck, at_most);
        result.unwrap_or_else(PoisonError::into_inner).0
    }

    /// Change something, and wake up those who wait.
    fn change<T>(&self, change: impl FnOnce(&mut Deck) -> T) -> T {
        let result = change(&mut self.deck());
        self.changed.notify_all();
        result
    }
}

/// Do something with a file someone made up: whatever happens is only an error.
fn guard<T>(work: impl FnOnce() -> Result<T, MediaError>) -> Result<T, MediaError> {
    contain(work).unwrap_or_else(|why| {
        tracing::warn!("fichier illisible : {why}");
        Err(MediaError::Decode("fichier abîmé".into()))
    })
}

/// A file being played, until this is dropped.
pub struct Playback {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Playback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Playback")
            .field("state", &self.state())
            .field("position", &self.position())
            .finish_non_exhaustive()
    }
}

impl Playback {
    /// Play this file from its beginning, through the speakers `output` of `sound`,
    /// with its pictures on `screen`. `news` is called whenever [`Self::state`] or
    /// [`Self::about`] change by themselves; it must not take long.
    #[must_use]
    pub fn start(
        path: PathBuf,
        sound: Arc<dyn Sound>,
        output: String,
        volume: f32,
        screen: Box<dyn Screen>,
        news: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        let deck = Deck::new((sound, output), loudness(volume), Instant::now());
        let shared = Arc::new(Shared {
            deck: Mutex::new(deck),
            changed: Condvar::new(),
            leash: Leash::default(),
            news,
        });
        let own = shared.clone();
        spawn("lecture", move || run(own, &path, screen));
        Self { shared }
    }

    /// How it is going.
    #[must_use]
    pub fn state(&self) -> State {
        let deck = self.shared.deck();
        match &deck.stage {
            Stage::Opening => State::Opening,
            Stage::Open if deck.paused => State::Paused,
            Stage::Open => State::Playing,
            Stage::Ended => State::Ended,
            Stage::Failed { why, needs_ffmpeg } => State::Failed {
                why: why.clone(),
                needs_ffmpeg: *needs_ffmpeg,
            },
        }
    }

    /// Whether it should be playing, but is not there yet: a jump takes time in films
    /// whose pictures nearly all depend on others.
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        let deck = self.shared.deck();
        let waits = deck.stage == Stage::Open && !deck.begun && !deck.paused;
        waits && deck.jumped.elapsed() > LOOK
    }

    /// What is known of the file.
    #[must_use]
    pub fn about(&self) -> About {
        self.shared.deck().about.clone()
    }

    /// How far it is.
    #[must_use]
    pub fn position(&self) -> Duration {
        let deck = self.shared.deck();
        let position = deck.position(Instant::now());
        deck.about.length.map_or(position, |l| position.min(l))
    }

    /// Wait, or go on; from the beginning if it is over.
    pub fn toggle(&self) {
        let is_over = self.shared.change(|deck| {
            let is_over = deck.stage == Stage::Ended;
            deck.paused = !deck.paused && !is_over;
            is_over
        });
        if is_over {
            self.seek(Duration::ZERO);
        }
    }

    /// Wait.
    pub fn pause(&self) {
        self.shared.change(|deck| deck.paused = true);
    }

    /// Go to another moment.
    pub fn seek(&self, to: Duration) {
        if matches!(self.shared.deck().stage, Stage::Open | Stage::Ended) {
            self.shared.leash.pull();
        }
        self.shared.change(|deck| {
            let to = deck.about.length.map_or(to, |l| to.min(l));
            deck.jump_to(to, Instant::now());
        });
    }

    /// Go forward by so many seconds, or back if there are less than none.
    pub fn skip(&self, seconds: i32) {
        let by = Duration::from_secs(seconds.unsigned_abs().into());
        let now = self.position();
        self.seek(if seconds < 0 {
            now.saturating_sub(by)
        } else {
            now + by
        });
    }

    /// How loud it is, 1 being as it was recorded.
    pub fn set_volume(&self, volume: f32) {
        self.shared.change(|deck| deck.volume = loudness(volume));
    }

    /// Be heard through other speakers.
    pub fn set_sound(&self, sound: Arc<dyn Sound>, output: String) {
        self.shared
            .change(|deck| deck.speakers = Some((sound, output)));
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.change(|deck| deck.closed = true);
        self.shared.leash.close();
    }
}

fn loudness(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 4.0)
    } else {
        0.0
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(work) {
        tracing::error!("pas de fil pour la {name} : {e}");
    }
}

/// Open the file, then take care of its sound.
fn run(shared: Arc<Shared>, path: &Path, screen: Box<dyn Screen>) {
    let opened = match guard(|| open(path, &shared.leash)) {
        Ok(opened) => opened,
        Err(e) => {
            let needs_ffmpeg = matches!(e, MediaError::Unsupported(PROGRAM));
            let why = if needs_ffmpeg {
                "Ce fichier demande le programme ffmpeg, qui n'est pas installé.".into()
            } else {
                format!("Lecture impossible : {e}.")
            };
            shared.change(|deck| deck.stage = Stage::Failed { why, needs_ffmpeg });
            return (shared.news)();
        }
    };
    let Opened {
        film,
        music,
        tags,
        length,
        missing,
        needs_help,
    } = opened;
    let looks = film.as_ref().map(|f| (f.colours(), f.size()));
    shared.change(|deck| {
        deck.about = About {
            length,
            tags,
            size: looks.map(|(_, size)| size),
            missing,
            needs_ffmpeg: needs_help,
            silent: None,
        };
        deck.film_end = film.as_ref().map_or(Duration::ZERO, |f| f.end());
        // In case there was a jump already.
        deck.from = length.map_or(deck.from, |l| deck.from.min(l));
        deck.film = film.is_some().then(Supply::default);
        deck.sound = music.is_some().then(Supply::default);
        deck.stage = Stage::Open;
    });
    (shared.news)();
    if let (Some(film), Some((colours, size))) = (film, looks) {
        let own = shared.clone();
        spawn("images", move || read_pictures(&own, film));
        let own = shared.clone();
        spawn("écran", move || show_pictures(&own, screen, colours, size));
    }
    SoundKeeper {
        shared,
        music,
        done: 0,
        speakers: None,
        stream: None,
        opened: Instant::now(),
        again: None,
        failures: 0,
        asked: Instant::now(),
        rests: None,
    }
    .run();
}

/// Get pictures ready ahead.
fn read_pictures(shared: &Shared, mut film: Box<dyn Pictures>) {
    let mut done = 0;
    let mut deck = shared.deck();
    while !deck.closed {
        let Some(supply) = &deck.film else { return };
        let jumped = deck.jump != done;
        if !jumped && (supply.over || supply.ready.len() >= PICTURES) {
            deck = shared.wait(deck, IDLE);
            continue;
        }
        done = deck.jump;
        let from = if jumped {
            deck.from
        } else {
            deck.position(Instant::now())
        };
        drop(deck);
        let next = guard(|| {
            if jumped {
                film.seek(from)?;
            }
            film.next(from)
        });
        deck = shared.deck();
        if deck.jump != done {
            continue; // nobody waits for it any more
        }
        let end = match &next {
            Ok(Some(_)) => None,
            Ok(None) => Some(film.end()),
            Err(e) => {
                tracing::info!("images interrompues : {e}");
                Some(Duration::ZERO)
            }
        };
        if let Some(end) = end {
            deck.film_end = end;
        }
        let Some(supply) = &mut deck.film else { return };
        supply.of = Some(done);
        supply.over = end.is_some();
        supply.ready.extend(next.ok().flatten());
        shared.changed.notify_all();
    }
}

/// Show each picture when its time has come.
fn show_pictures(shared: &Shared, mut screen: Box<dyn Screen>, colours: Colours, size: (u32, u32)) {
    let mut last: Option<Picture> = None;
    let mut shown = None;
    let mut deck = shared.deck();
    while !deck.closed {
        let due = deck.due(Instant::now(), &mut shown);
        drop(deck);
        if due.is_some() {
            shared.changed.notify_all(); // there is room for others
            last = due;
        } else if !(last.is_some() && screen.wants_again()) {
            deck = shared.deck();
            let wait = deck.until_next(Instant::now());
            deck = shared.wait(deck, wait);
            continue;
        }
        if let Some(picture) = &last {
            screen.show(&picture.yuv.view(), colours, size);
        }
        deck = shared.deck();
    }
}

/// Gets the sound ready, and keeps the speakers at work.
struct SoundKeeper {
    shared: Arc<Shared>,
    music: Option<Box<dyn Music>>,
    /// The last jump it made.
    done: u64,
    speakers: Option<Speakers>,
    stream: Option<SoundStream>,
    /// When they were opened, and when to try again if they were not.
    opened: Instant,
    again: Option<Instant>,
    /// How many times in a row they stopped as soon as they were opened.
    failures: u32,
    /// Up to when time went by without them.
    asked: Instant,
    /// Since when there is nothing to hear.
    rests: Option<Instant>,
}

impl SoundKeeper {
    fn run(mut self) {
        loop {
            let now = Instant::now();
            let mut deck = self.shared.deck();
            if deck.closed {
                break;
            }
            let others = deck.speakers.take();
            let is_over = deck.is_over(now);
            if is_over {
                deck.stage = Stage::Ended;
                if deck.fed {
                    deck.about.length = Some(deck.position(now));
                }
            }
            let goes = deck.stage == Stage::Open && !deck.paused;
            let jumped = (deck.jump != self.done).then_some(deck.from);
            self.done = deck.jump;
            let supply = deck.sound.as_ref();
            let is_short = supply.is_some_and(|s| !s.over && s.ready.len() < AHEAD);
            let quiet = now.saturating_duration_since(deck.at);
            drop(deck);

            if is_over {
                (self.shared.news)();
            }
            if others.is_some() {
                self.speakers = others;
                (self.stream, self.again) = (None, None);
            }
            self.keep_speakers(goes, quiet);
            if jumped.is_some() || is_short {
                self.read(jumped);
            } else {
                let wait = if goes { STEP } else { LOOK };
                drop(self.shared.wait(self.shared.deck(), wait));
            }
            self.go_on_without_speakers();
        }
        if self.stream.is_some() {
            // The time for what is heard to die away.
            std::thread::sleep(2 * STEP);
        }
    }

    /// Open the speakers when they are needed, and let them go when they are not.
    /// They asked for nothing for the time `quiet`.
    fn keep_speakers(&mut self, goes: bool, quiet: Duration) {
        let now = Instant::now();
        if self.music.is_none() {
            return;
        }
        if goes {
            self.rests = None;
        } else if now.saturating_duration_since(*self.rests.get_or_insert(now)) > IDLE {
            self.stream = None;
            return;
        }
        let is_lost = self.stream.as_ref().is_some_and(SoundStream::is_lost);
        if self.stream.is_some() && (is_lost || quiet > STUCK) {
            self.stream = None;
            // At once if they were unplugged; not over and over if they never work.
            let worked = now.saturating_duration_since(self.opened) > RETRY;
            self.failures = if worked { 0 } else { self.failures + 1 };
            if !is_lost || self.failures > 1 {
                self.again = Some(now + RETRY);
                self.tell(Some("Le haut-parleur ne répond pas.".into()));
            }
        }
        if self.stream.is_some() || !goes || self.again.is_some_and(|t| t > now) {
            return;
        }
        let Some((sound, output)) = &self.speakers else {
            return;
        };
        let fill = || {
            let shared = self.shared.clone();
            Box::new(move |out: &mut [f32]| shared.deck().play(out, Instant::now())) as _
        };
        // If those chosen are not there any more, those of the system.
        let stream = match sound.play(output, 2, fill()) {
            Err(_) if !output.is_empty() => sound.play("", 2, fill()),
            result => result,
        };
        // It may have taken a while.
        self.opened = Instant::now();
        self.asked = self.opened;
        self.shared.deck().at = self.asked;
        match stream {
            Ok(stream) => {
                self.stream = Some(stream);
                self.again = None;
                self.tell(None);
            }
            Err(e) => {
                self.again = Some(self.asked + RETRY);
                self.tell(Some(format!("Pas de haut-parleur : {e}.")));
            }
        }
    }

    /// Say why nothing is heard, or that something is.
    fn tell(&self, silent: Option<String>) {
        let mut deck = self.shared.deck();
        if deck.about.silent != silent {
            deck.about.silent = silent;
            drop(deck);
            (self.shared.news)();
        }
    }

    /// Get more sound ready, from another moment after a jump.
    fn read(&mut self, jumped: Option<Duration>) {
        let Some(music) = &mut self.music else { return };
        let mut more = Vec::new();
        let result = guard(|| {
            if let Some(to) = jumped {
                music.seek(to)?;
            }
            while more.len() < ENOUGH {
                if !music.next(&mut more)? {
                    return Ok(false);
                }
            }
            Ok(true)
        });
        let mut deck = self.shared.deck();
        if deck.jump != self.done {
            return; // nobody waits for it any more
        }
        let Some(supply) = &mut deck.sound else {
            return;
        };
        supply.of = Some(self.done);
        // Some files give samples as they please.
        let tame = |s: f32| {
            if s.is_finite() {
                s.clamp(-8.0, 8.0)
            } else {
                0.0
            }
        };
        supply.ready.extend(more.into_iter().map(tame));
        supply.over = !result.unwrap_or_else(|e| {
            tracing::info!("son interrompu : {e}");
            false
        });
        drop(deck);
        self.shared.changed.notify_all();
    }

    /// Without speakers, or without anything to hear, time goes by all the same.
    fn go_on_without_speakers(&mut self) {
        let now = Instant::now();
        if self.stream.is_some() {
            self.asked = now;
            return;
        }
        let mut nowhere = [0.0; 2 * SAMPLE_RATE as usize / 100];
        while now.saturating_duration_since(self.asked) >= STEP {
            self.asked += STEP;
            self.shared.deck().play(&mut nowhere, self.asked);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sound::{Devices, Heard, Wanted};
    use crate::video::Yuv;

    #[derive(Debug)]
    struct Nowhere;

    impl Sound for Nowhere {
        fn devices(&self) -> Result<Devices, MediaError> {
            Ok(Devices::default())
        }
        fn listen(&self, _: &str, _: Heard) -> Result<SoundStream, MediaError> {
            Err(MediaError::Device("aucun".into()))
        }
        fn play(&self, _: &str, _: u8, _: Wanted) -> Result<SoundStream, MediaError> {
            Err(MediaError::Device("aucun".into()))
        }
    }

    const BLOCK: usize = 480;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn picture(at: u64) -> Picture {
        Picture {
            at: ms(at),
            yuv: Yuv::plain(2, 2, [0; 3]),
        }
    }

    /// Something whose sound and pictures are ready, or not yet.
    struct Bench {
        deck: Deck,
        now: Instant,
        heard: Vec<f32>,
    }

    impl Bench {
        fn new(has_sound: bool, has_film: bool) -> Self {
            let now = Instant::now();
            let mut deck = Deck::new((Arc::new(Nowhere), String::new()), 1.0, now);
            deck.stage = Stage::Open;
            deck.sound = has_sound.then(Supply::default);
            deck.film = has_film.then(Supply::default);
            Self {
                deck,
                now,
                heard: Vec::new(),
            }
        }

        /// The sound of a steady note, which would show the least click.
        fn give_sound(&mut self, frames: usize) {
            let jump = self.deck.jump;
            let sound = self.deck.sound.as_mut().unwrap();
            sound.of = Some(jump);
            for i in 0..frames {
                let s = (i as f32 * 0.05).sin() * 0.5;
                sound.ready.extend([s, s]);
            }
        }

        fn give_pictures(&mut self, times: &[u64]) {
            let jump = self.deck.jump;
            let film = self.deck.film.as_mut().unwrap();
            film.of = Some(jump);
            film.ready.extend(times.iter().map(|at| picture(*at)));
        }

        /// Let the speakers ask for so many blocks of 10 ms.
        fn play(&mut self, blocks: usize) {
            for _ in 0..blocks {
                let mut out = [0.0; 2 * BLOCK];
                self.deck.play(&mut out, self.now);
                self.heard
                    .extend(out.as_chunks::<2>().0.iter().map(|f| f[0]));
                self.now += ms(10);
            }
        }

        fn position(&self) -> u128 {
            self.deck.position(self.now).as_millis()
        }

        /// The largest step from one sample to the next.
        fn jolt(&self) -> f32 {
            let steps = self.heard.windows(2).map(|w| (w[1] - w[0]).abs());
            steps.fold(0.0, f32::max)
        }
    }

    #[test]
    fn what_is_heard_says_how_far_it_is() {
        let mut b = Bench::new(true, false);
        b.play(3);
        assert_eq!(b.position(), 0, "nothing is ready");
        b.give_sound(48_000);
        b.play(10);
        assert_eq!(b.position(), 100);
        // Between two requests, time goes by, but not further than what was given.
        b.now += ms(500);
        assert_eq!(b.position(), 100);
        let last = b.deck.at;
        assert_eq!(b.deck.position(last + ms(4)).as_millis(), 94);
        assert!(b.jolt() < 0.03, "it comes gently: {}", b.jolt());
    }

    #[test]
    fn a_pause_does_not_click_and_loses_nothing() {
        let mut b = Bench::new(true, false);
        b.give_sound(48_000);
        b.play(10);
        b.deck.paused = true;
        b.play(5);
        let at = b.position();
        assert!((100..=110).contains(&at), "{at}");
        assert!(b.heard[b.heard.len() - 2 * BLOCK..]
            .iter()
            .all(|s| *s == 0.0));
        b.deck.paused = false;
        b.play(5);
        assert_eq!(b.position(), at + 50);
        assert!(b.jolt() < 0.03, "{}", b.jolt());
        // Nor does a change of volume, nor silence, during which it goes on.
        b.deck.volume = 0.0;
        b.play(5);
        assert_eq!(b.position(), at + 100);
        assert!(b.jolt() < 0.03, "{}", b.jolt());
    }

    #[test]
    fn a_jump_dies_away_then_waits_for_sound_and_picture() {
        let mut b = Bench::new(true, true);
        b.give_sound(48_000);
        b.give_pictures(&[0]);
        b.play(10);
        b.deck.jump_to(ms(5000), b.now);
        assert_eq!(b.position(), 5000);
        b.play(2);
        assert!(b.jolt() < 0.03, "{}", b.jolt());
        assert_eq!(b.position(), 5000, "nothing is ready");
        b.give_sound(48_000);
        b.play(1);
        assert_eq!(b.position(), 5000, "the picture is not");
        b.give_pictures(&[4990]);
        b.play(1);
        assert_eq!(b.position(), 5010);
        // It does not wait for ever.
        b.deck.jump_to(ms(7000), b.now);
        b.give_sound(48_000);
        b.play(100);
        assert_eq!(b.position(), 7000);
        b.play(110);
        assert!(b.position() > 7000);
    }

    #[test]
    fn time_stops_when_the_sound_is_late() {
        let mut b = Bench::new(true, false);
        b.give_sound(BLOCK * 6);
        b.play(10);
        assert_eq!(b.position(), 60);
        b.give_sound(BLOCK * 6);
        b.play(3);
        assert_eq!(b.position(), 90);
        // Once it is over, nothing is late.
        b.deck.sound.as_mut().unwrap().over = true;
        b.play(10);
        assert_eq!(b.position(), 190);
    }

    #[test]
    fn pictures_are_shown_at_their_time() {
        let mut b = Bench::new(false, true);
        let mut shown = None;
        let mut due = |b: &mut Bench| b.deck.due(b.now, &mut shown).map(|p| p.at.as_millis());
        assert_eq!(due(&mut b), None);
        b.deck.paused = true;
        b.give_pictures(&[0, 40, 80, 120]);
        assert_eq!(due(&mut b), Some(0), "the first, even while it waits");
        b.play(10);
        assert_eq!(due(&mut b), None);
        b.deck.paused = false;
        b.play(3);
        assert_eq!(due(&mut b), None);
        assert_eq!(b.deck.until_next(b.now), ms(10));
        b.play(1);
        assert_eq!(due(&mut b), Some(40));
        b.play(8);
        assert_eq!(due(&mut b), Some(120), "those that are late are left out");
        // After a jump, those made before are forgotten, and the first is shown at once.
        b.give_pictures(&[160]);
        b.deck.jump_to(ms(2000), b.now);
        assert_eq!(due(&mut b), None);
        b.give_pictures(&[1990]);
        assert_eq!(due(&mut b), Some(1990));
    }

    #[test]
    fn it_is_over_when_all_was_heard_and_seen() {
        let mut b = Bench::new(true, true);
        let mut shown = None;
        b.give_sound(BLOCK * 10);
        b.give_pictures(&[0, 100]);
        b.deck.film_end = ms(200);
        b.play(10);
        b.deck.sound.as_mut().unwrap().over = true;
        assert!(!b.deck.is_over(b.now));
        b.deck.film.as_mut().unwrap().over = true;
        while b.deck.due(b.now, &mut shown).is_some() {}
        assert!(!b.deck.is_over(b.now), "the last picture stays a moment");
        b.play(10);
        assert!(b.deck.is_over(b.now));
        b.deck.jump_to(ms(50), b.now);
        assert!(!b.deck.is_over(b.now));
    }

    #[test]
    fn loud_is_not_harsh() {
        let mut b = Bench::new(true, false);
        b.deck.volume = 4.0;
        b.give_sound(48_000);
        b.play(50);
        let peak = b.heard.iter().fold(0.0f32, |a, s| a.max(s.abs()));
        assert!((0.9..=1.0).contains(&peak), "{peak}");
        assert_eq!(loudness(f32::NAN), 0.0);
    }
}
