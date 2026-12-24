//! Files played from one end to the other, through speakers and on a screen made up for
//! that, which take note of what they get and when.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ova_media::play::{Playback, Screen, State};
use ova_media::sound::{Devices, Heard, Sound, SoundStream, Wanted};
use ova_media::video::{Colours, YuvView};
use ova_media::MediaError;

fn file(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/films");
    folder.join(name)
}

/// Speakers that ask for ten milliseconds of sound every ten milliseconds.
#[derive(Debug, Default)]
struct Speakers {
    /// What they were given: when, and how loud it was.
    heard: Arc<Mutex<Vec<(Instant, f32)>>>,
    opened: AtomicUsize,
    /// They stop by themselves.
    lost: Arc<AtomicBool>,
}

/// Stops them.
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Sound for Speakers {
    fn devices(&self) -> Result<Devices, MediaError> {
        Ok(Devices::default())
    }

    fn listen(&self, _: &str, _: Heard) -> Result<SoundStream, MediaError> {
        Err(MediaError::Device("aucun micro".into()))
    }

    fn play(
        &self,
        output: &str,
        channels: u8,
        mut fill: Wanted,
    ) -> Result<SoundStream, MediaError> {
        if output == "débranché" {
            return Err(MediaError::Device("introuvable".into()));
        }
        assert_eq!(channels, 2);
        self.opened.fetch_add(1, Ordering::Relaxed);
        self.lost.store(false, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let (heard, lost, over) = (self.heard.clone(), self.lost.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut next = Instant::now();
            while !over.load(Ordering::Relaxed) && !lost.load(Ordering::Relaxed) {
                let mut block = [0.0; 960];
                fill(&mut block);
                let now = Instant::now();
                let mut heard = heard.lock().unwrap();
                heard.extend(
                    block
                        .as_chunks::<96>()
                        .0
                        .iter()
                        .enumerate()
                        .map(|(i, part)| {
                            let peak = part.iter().fold(0.0f32, |a, s| a.max(s.abs()));
                            (now + Duration::from_millis(i as u64), peak)
                        }),
                );
                drop(heard);
                next += Duration::from_millis(10);
                std::thread::sleep(next.saturating_duration_since(now));
            }
        });
        Ok(SoundStream::new(Stop(stop), self.lost.clone()))
    }
}

impl Speakers {
    /// When beeps began.
    fn beeps(&self) -> Vec<Instant> {
        let heard = self.heard.lock().unwrap();
        let (mut beeps, mut quiet) = (Vec::new(), 1000);
        for (at, peak) in &*heard {
            if *peak < 0.05 {
                quiet += 1;
                continue;
            }
            if quiet > 200 {
                beeps.push(*at);
            }
            quiet = 0;
        }
        beeps
    }
}

/// What was shown: when, how light it was, and at what size.
type Shown = Arc<Mutex<Vec<(Instant, bool, (u32, u32))>>>;

#[derive(Default)]
struct Wall {
    shown: Shown,
    again: Arc<AtomicBool>,
}

impl Screen for Wall {
    fn show(&mut self, picture: &YuvView<'_>, _: Colours, size: (u32, u32)) {
        let y = picture.planes[0].0;
        let light = y.iter().map(|v| u64::from(*v)).sum::<u64>() / y.len() as u64;
        self.again.store(false, Ordering::Relaxed);
        self.shown
            .lock()
            .unwrap()
            .push((Instant::now(), light > 180, size));
    }

    fn wants_again(&self) -> bool {
        self.again.load(Ordering::Relaxed)
    }
}

struct Trial {
    playback: Playback,
    speakers: Arc<Speakers>,
    shown: Shown,
    again: Arc<AtomicBool>,
    news: Arc<AtomicUsize>,
}

fn play(name: &str) -> Trial {
    play_through(name, "")
}

fn play_through(name: &str, output: &str) -> Trial {
    play_file(file(name), output)
}

fn play_file(path: PathBuf, output: &str) -> Trial {
    let (speakers, wall) = (Arc::new(Speakers::default()), Wall::default());
    let (shown, again) = (wall.shown.clone(), wall.again.clone());
    let news = Arc::new(AtomicUsize::new(0));
    let told = news.clone();
    let playback = Playback::start(
        path,
        speakers.clone(),
        output.into(),
        1.0,
        Box::new(wall),
        Box::new(move || {
            told.fetch_add(1, Ordering::Relaxed);
        }),
    );
    Trial {
        playback,
        speakers,
        shown,
        again,
        news,
    }
}

impl Trial {
    #[track_caller]
    fn wait_until(&self, what: &str, is_so: impl Fn(&Self) -> bool) {
        let limit = Instant::now() + Duration::from_secs(20);
        while !is_so(self) {
            assert!(Instant::now() < limit, "{what} : {:?}", self.playback);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn is_past(&self, ms: u64) -> bool {
        self.playback.position() >= Duration::from_millis(ms)
    }

    /// When the screen became white.
    fn flashes(&self) -> Vec<Instant> {
        let shown = self.shown.lock().unwrap();
        let first = shown.first().filter(|s| s.1);
        let others = shown.windows(2).filter(|w| !w[0].1 && w[1].1);
        let all = first.into_iter().chain(others.map(|w| &w[1]));
        all.map(|s| s.0).collect()
    }
}

/// How much later `a` is than `b`, in milliseconds.
fn later(a: Instant, b: Instant) -> i128 {
    let late = a.saturating_duration_since(b).as_millis() as i128;
    late - b.saturating_duration_since(a).as_millis() as i128
}

#[test]
fn sound_and_pictures_go_together() {
    let t = play("eclairs.mp4");
    t.wait_until("fini", |t| t.playback.state() == State::Ended);
    let (flashes, beeps) = (t.flashes(), t.speakers.beeps());
    assert_eq!((flashes.len(), beeps.len()), (3, 3));
    // The first picture is shown before there is anything to hear.
    let mut gaps = [1, 2].map(|i| later(flashes[i], beeps[i]));
    gaps.sort_by_key(|g| g.abs());
    assert!(gaps[0].abs() < 40, "{gaps:?}");
    let apart = later(beeps[2], beeps[1]);
    assert!((900..1100).contains(&apart), "in real time: {apart}");

    let about = t.playback.about();
    assert_eq!(about.size, Some((160, 90)));
    assert_eq!((about.missing, about.silent), (None, None));
    let length = about.length.unwrap().as_millis();
    assert!((2990..3050).contains(&length), "{length}");
    assert_eq!(t.playback.position(), about.length.unwrap());
    assert!(t.news.load(Ordering::Relaxed) >= 2);
    let pictures = t.shown.lock().unwrap().len();
    assert!(pictures > 60, "{pictures} of 75 pictures were shown");
}

#[test]
fn it_waits_and_goes_on_and_jumps() {
    let t = play("eclairs.mp4");
    t.wait_until("en route", |t| t.is_past(200));
    t.playback.toggle();
    assert_eq!(t.playback.state(), State::Paused);
    std::thread::sleep(Duration::from_millis(100));
    let (at, count) = (t.playback.position(), t.shown.lock().unwrap().len());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(t.playback.position(), at);
    assert_eq!(t.shown.lock().unwrap().len(), count, "nothing moves");
    // The window changes: the same picture again.
    t.again.store(true, Ordering::Relaxed);
    t.wait_until("remontrée", |t| t.shown.lock().unwrap().len() == count + 1);

    // While it waits, one sees where one goes.
    t.playback.seek(Duration::from_millis(1020));
    t.wait_until("montrée", |t| t.shown.lock().unwrap().len() == count + 2);
    assert!(t.shown.lock().unwrap().last().unwrap().1, "white at 1.02 s");
    assert_eq!(t.playback.position(), Duration::from_millis(1020));
    assert_eq!(t.playback.state(), State::Paused);

    // Many jumps in a row lead to the last one.
    for _ in 0..20 {
        t.playback.skip(1);
        t.playback.skip(-1);
    }
    t.playback.skip(-60);
    assert_eq!(t.playback.position(), Duration::ZERO);
    t.playback.skip(2);
    t.playback.toggle();
    t.wait_until("fini", |t| t.playback.state() == State::Ended);
    // Then from the beginning, or from wherever one goes.
    t.playback.toggle();
    assert_eq!(t.playback.state(), State::Playing);
    t.wait_until("reparti", |t| t.is_past(100) && !t.is_past(1000));
    t.playback.skip(3600);
    t.wait_until("fini", |t| t.playback.state() == State::Ended);
    t.playback.skip(-1);
    t.wait_until("reparti", |t| t.playback.state() == State::Playing);
    let at = t.playback.position().as_millis();
    assert!((1900..2300).contains(&at), "{at}");
}

#[test]
fn without_speakers_a_film_is_still_seen() {
    let t = play_through("eclairs.mp4", "débranché");
    t.wait_until("en route", |t| t.is_past(300));
    assert_eq!(t.speakers.opened.load(Ordering::Relaxed), 1, "the system's");
    // Unplugged, then nowhere to be found: time goes by all the same.
    t.playback.set_sound(Arc::new(Deaf), String::new());
    t.wait_until("silence", |t| t.playback.about().silent.is_some());
    let at = t.playback.position();
    t.wait_until("en route", |t| {
        t.playback.position() > at + Duration::from_millis(300)
    });
    t.playback.set_sound(t.speakers.clone(), String::new());
    t.wait_until("son", |t| t.playback.about().silent.is_none());
    t.wait_until("fini", |t| t.playback.state() == State::Ended);
    assert_eq!(t.flashes().len(), 3);
}

/// Speakers that are not there.
#[derive(Debug)]
struct Deaf;

impl Sound for Deaf {
    fn devices(&self) -> Result<Devices, MediaError> {
        Err(MediaError::Device("aucun".into()))
    }

    fn listen(&self, _: &str, _: Heard) -> Result<SoundStream, MediaError> {
        Err(MediaError::Device("aucun".into()))
    }

    fn play(&self, _: &str, _: u8, _: Wanted) -> Result<SoundStream, MediaError> {
        Err(MediaError::Device("aucun".into()))
    }
}

#[test]
fn speakers_that_go_come_back() {
    let t = play("notes.mp3");
    t.wait_until("en route", |t| t.is_past(200));
    assert_eq!(t.playback.about().tags.title.as_deref(), Some("Deux notes"));
    assert_eq!(t.playback.about().size, None);
    t.speakers.lost.store(true, Ordering::Relaxed);
    t.wait_until("rouvert", |t| {
        t.speakers.opened.load(Ordering::Relaxed) == 2
    });
    t.wait_until("fini", |t| t.playback.state() == State::Ended);
    assert!(t.shown.lock().unwrap().is_empty());
}

#[test]
fn nothing_goes_on_once_it_is_dropped() {
    let t = play("eclairs.mp4");
    t.wait_until("en route", |t| t.is_past(100));
    let Trial {
        playback,
        shown,
        speakers,
        ..
    } = t;
    // The screen is stuck, and so is whoever shows the pictures: to wait for them would be
    // to wait for ever.
    let stuck = shown.lock().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let (gone, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(playback);
        gone.send(())
    });
    let done = done.recv_timeout(Duration::from_secs(20));
    drop(stuck);
    done.expect("it does not wait");
    // What was under way ends. Then nothing moves, long before the last beep.
    let count = || {
        let heard = speakers.heard.lock().unwrap().len();
        (shown.lock().unwrap().len(), heard)
    };
    let mut before = None;
    while before != Some(count()) {
        before = Some(count());
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(speakers.beeps().len() < 3, "it went on to the end");
}

fn has_ffmpeg() -> bool {
    let run = |program| Command::new(program).arg("-version").output();
    run("ffmpeg").is_ok() && run("ffprobe").is_ok()
}

#[test]
fn another_program_helps_or_is_missed() {
    let t = play("eclairs.webm");
    t.wait_until("ouvert", |t| t.playback.state() != State::Opening);
    let about = t.playback.about();
    if !has_ffmpeg() {
        assert!(about.needs_ffmpeg && about.size.is_none());
        assert!(about.missing.unwrap().contains("VP9"));
        // Its sound is heard all the same.
        t.wait_until("fini", |t| t.playback.state() == State::Ended);
        assert_eq!(t.speakers.beeps().len(), 3);
        return;
    }
    assert_eq!((about.missing, about.size), (None, Some((160, 90))));
    t.wait_until("fini", |t| t.playback.state() == State::Ended);
    let (flashes, beeps) = (t.flashes(), t.speakers.beeps());
    assert_eq!((flashes.len(), beeps.len()), (3, 3));
    let mut gaps = [1, 2].map(|i| later(flashes[i], beeps[i]));
    gaps.sort_by_key(|g| g.abs());
    assert!(gaps[0].abs() < 40, "{gaps:?}");
    t.playback.pause();
    t.playback.seek(Duration::from_millis(1020));
    let count = t.shown.lock().unwrap().len();
    t.wait_until("montrée", |t| t.shown.lock().unwrap().len() > count);
    assert!(t.shown.lock().unwrap().last().unwrap().1, "white at 1.02 s");
}

/// Found by a fuzzer: what this file says of its first sample makes the library that reads
/// it look for something it did not keep, and panic. Anyone could send such a file.
#[test]
fn a_trap_is_only_a_damaged_file() {
    let t = play("piege.mp4");
    let is_over = |t: &Trial| matches!(t.playback.state(), State::Ended | State::Failed { .. });
    t.wait_until("fini", is_over);

    // The same trap in a film that is whole: it is played, by what we wrote ourselves.
    let mut data = std::fs::read(file("morceaux.mp4")).unwrap();
    let runs: Vec<usize> = (0..data.len() - 20)
        .filter(|&i| data[i..].starts_with(b"trun\x00\x00\x0a\x05"))
        .collect();
    assert!(!runs.is_empty());
    for run in runs {
        data[run + 19] |= 4;
    }
    let path = std::env::temp_dir().join(format!("ova-piege-{}.mp4", std::process::id()));
    std::fs::write(&path, data).unwrap();
    let t = play_file(path.clone(), "");
    t.wait_until("fini", is_over);
    std::fs::remove_file(path).unwrap();
    assert_eq!(t.playback.state(), State::Ended);
    assert_eq!(t.playback.about().missing, None);
    assert!(!t.shown.lock().unwrap().is_empty());
}

#[test]
fn what_is_not_a_film_is_refused() {
    let t = play("fabrique.sh");
    t.wait_until("refusé", |t| t.playback.state() != State::Opening);
    let State::Failed { why, .. } = t.playback.state() else {
        panic!("{:?}", t.playback);
    };
    assert!(!why.is_empty());
    t.playback.toggle();
    t.playback.skip(5);
    assert!(matches!(t.playback.state(), State::Failed { .. }));
    let t = play("absent.mp4");
    t.wait_until("refusé", |t| t.playback.state() != State::Opening);
    assert!(matches!(t.playback.state(), State::Failed { .. }));
}
