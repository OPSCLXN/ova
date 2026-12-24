//! Files to watch or to listen to.

mod film;
mod mp4;
mod music;
mod open;
mod outside;
mod player;

use std::time::Duration;

use crate::video::{Colours, Yuv};
use crate::MediaError;

pub use player::{About, Playback, Screen, State};

/// What to call what has no name.
const UNKNOWN: &str = "format inconnu";

/// A picture of a film, and when it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// From the beginning of the film.
    pub at: Duration,
    /// The picture.
    pub yuv: Yuv,
}

/// The pictures of a file, one after the other as they are shown.
pub trait Pictures: Send {
    /// The size to show them at, whatever theirs.
    fn size(&self) -> (u32, u32);

    /// How to find their colours again.
    fn colours(&self) -> Colours;

    /// The next one, or the one on the screen at `from` if that is later. `None` when
    /// there are no more.
    ///
    /// # Errors
    /// If nothing more can be read.
    fn next(&mut self, from: Duration) -> Result<Option<Picture>, MediaError>;

    /// Go to another moment: the next picture is the one on the screen then.
    ///
    /// # Errors
    /// If it cannot be done.
    fn seek(&mut self, to: Duration) -> Result<(), MediaError>;

    /// When the last picture leaves the screen.
    fn end(&self) -> Duration;
}

/// The sound of a file: stereo, at [`SAMPLE_RATE`](crate::voice::SAMPLE_RATE).
pub trait Music: Send {
    /// Add what comes next to `out`. `false` when there is nothing more.
    ///
    /// # Errors
    /// If nothing more can be read.
    fn next(&mut self, out: &mut Vec<f32>) -> Result<bool, MediaError>;

    /// Go to another moment: the next sample is the one heard then.
    ///
    /// # Errors
    /// If it cannot be done.
    fn seek(&mut self, to: Duration) -> Result<(), MediaError>;

    /// How long it lasts, if that is known.
    fn length(&self) -> Option<Duration>;
}

/// What a file says of itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tags {
    /// What it is called.
    pub title: Option<String>,
    /// Who made it.
    pub artist: Option<String>,
    /// A picture that goes with it, compressed.
    pub cover: Option<Vec<u8>>,
}

/// Read a file as playing it would, jumps included, whatever it holds and without telling
/// anything of it: for tests and fuzzers.
#[cfg(any(test, feature = "testing"))]
pub fn read_through(path: &std::path::Path) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let movie = mp4::Movie::read(&mut file, len).unwrap_or_default();
    if let Some(Ok(mut film)) = movie.film.map(|track| film::Film::open(file, track)) {
        for _ in 0..500 {
            if !matches!(film.next(Duration::ZERO), Ok(Some(_))) {
                break;
            }
        }
        let _ = film.seek(Duration::from_millis(900));
        let _ = film.next(Duration::from_millis(900));
    }
    let Ok(contents) = music::Contents::read(path, movie.sound) else {
        return;
    };
    if let Ok(Some(mut tune)) = contents.tune {
        let mut sound = Vec::new();
        for _ in 0..500 {
            sound.clear();
            if !tune.next(&mut sound).unwrap_or(false) {
                break;
            }
        }
        let _ = tune.seek(Duration::from_millis(700));
        let _ = tune.next(&mut sound);
    }
}

#[cfg(test)]
mod tests {
    use super::film::Film;
    use super::mp4::Movie;
    use super::music::{Contents, Tune};
    use super::*;
    use std::fs::File;
    use std::path::{Path, PathBuf};

    const RATE: f64 = crate::voice::SAMPLE_RATE as f64;

    /// A file made for these tests: see `tests/films/fabrique.sh`.
    fn file(name: &str) -> PathBuf {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/films");
        folder.join(name)
    }

    fn movie(path: &Path) -> Movie {
        let mut file = File::open(path).unwrap();
        let len = file.metadata().unwrap().len();
        Movie::read(&mut file, len).unwrap()
    }

    fn film(path: &Path) -> Film {
        Film::open(File::open(path).unwrap(), movie(path).film.unwrap()).unwrap()
    }

    fn contents(path: &Path) -> Contents {
        let mut file = File::open(path).unwrap();
        let len = file.metadata().unwrap().len();
        let known = Movie::read(&mut file, len).ok().and_then(|m| m.sound);
        Contents::read(path, known).unwrap()
    }

    fn tune(path: &Path) -> Tune {
        contents(path).tune.unwrap().unwrap()
    }

    fn all_pictures(film: &mut dyn Pictures) -> Vec<Picture> {
        std::iter::from_fn(|| film.next(Duration::ZERO).unwrap()).collect()
    }

    fn all_sound(tune: &mut dyn Music) -> Vec<f32> {
        let mut all = Vec::new();
        while tune.next(&mut all).unwrap() {}
        all
    }

    /// How light a picture is on the whole.
    fn light(picture: &Picture) -> u64 {
        let y = picture.yuv.view().planes[0].0;
        y.iter().map(|v| u64::from(*v)).sum::<u64>() / y.len() as u64
    }

    /// When pictures become white, in milliseconds.
    fn flashes(pictures: &[Picture]) -> Vec<u128> {
        let is_white = |p: &Picture| light(p) > 180;
        let first = pictures.first().filter(|p| is_white(p));
        let others = pictures
            .windows(2)
            .filter(|w| !is_white(&w[0]) && is_white(&w[1]));
        let all = first.into_iter().chain(others.map(|w| &w[1]));
        all.map(|p| p.at.as_millis()).collect()
    }

    /// When a sound begins after a silence, in milliseconds.
    fn beeps(sound: &[f32]) -> Vec<usize> {
        let (mut beeps, mut quiet) = (Vec::new(), usize::MAX);
        for (i, both) in sound.as_chunks::<2>().0.iter().enumerate() {
            if both[0].abs() < 0.05 {
                quiet = quiet.saturating_add(1);
                continue;
            }
            if quiet > 9600 {
                beeps.push(i / 48);
            }
            quiet = 0;
        }
        beeps
    }

    /// How loud a note is, on one side.
    fn loudness(sound: &[f32], side: usize, hz: f64) -> f64 {
        let frames = sound.as_chunks::<2>().0;
        let (mut c, mut s) = (0.0, 0.0);
        for (i, both) in frames.iter().enumerate() {
            let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / RATE).sin_cos();
            c += f64::from(both[side]) * cos;
            s += f64::from(both[side]) * sin;
        }
        2.0 * (c * c + s * s).sqrt() / frames.len() as f64
    }

    fn near(a: f64, b: f64, by: f64) -> bool {
        (a - b).abs() <= by
    }

    #[test]
    fn films_are_seen_and_heard_as_they_were_made() {
        let path = file("eclairs.mp4");
        let mut film = film(&path);
        assert_eq!(film.size(), (160, 90));
        let pictures = all_pictures(&mut film);
        let times: Vec<_> = pictures.iter().map(|p| p.at.as_millis()).collect();
        assert_eq!(times, (0..75).map(|i| i * 40).collect::<Vec<_>>());
        assert_eq!(flashes(&pictures), [0, 1000, 2000]);
        assert_eq!(film.end(), Duration::from_secs(3));

        let mut tune = tune(&path);
        assert_eq!(tune.length(), Some(Duration::from_secs(3)));
        let sound = all_sound(&mut tune);
        assert!(near(sound.len() as f64 / 2.0 / RATE, 3.0, 0.001));
        for (heard, wanted) in beeps(&sound).into_iter().zip([0, 1000, 2000]) {
            assert!(heard.abs_diff(wanted) <= 3, "{heard} rather than {wanted}");
        }
    }

    #[test]
    fn films_in_pieces_are_read_too() {
        // These say nothing of the run-up of their pictures, nor of their sound.
        let path = file("morceaux.mp4");
        let pictures = all_pictures(&mut film(&path));
        assert_eq!(pictures.len(), 75);
        assert_eq!(flashes(&pictures), [80, 1080, 2080]);
        let sound = all_sound(&mut tune(&path));
        for (heard, wanted) in beeps(&sound).into_iter().zip([80, 1080, 2080]) {
            assert!(heard.abs_diff(wanted) <= 3, "{heard} rather than {wanted}");
        }
    }

    #[test]
    fn what_was_cut_out_is_not_shown() {
        let path = file("rogne.mp4");
        let mut film = film(&path);
        let pictures = all_pictures(&mut film);
        assert_eq!(flashes(&pictures), [600]);
        assert_eq!(film.end(), Duration::from_millis(1400));
        assert_eq!((pictures.len(), pictures[0].at), (32, Duration::ZERO));
        let sound = all_sound(&mut tune(&path));
        let heard = beeps(&sound);
        assert!(heard.len() == 1 && heard[0].abs_diff(600) < 25, "{heard:?}");
    }

    #[test]
    fn films_held_upright_are_shown_upright() {
        let mut film = film(&file("debout.mp4"));
        assert_eq!(film.size(), (90, 160));
        let picture = film.next(Duration::from_millis(500)).unwrap().unwrap();
        assert_eq!((picture.yuv.width(), picture.yuv.height()), (90, 160));
        let rgb = picture.yuv.view().to_rgb(90, 160, film.colours());
        // What is red was at the top on the left, before a quarter turn to the left.
        let is_red = |x: usize, y: usize| {
            let i = (y * 90 + x) * 3;
            rgb[i] > 150 && rgb[i + 2] < 90
        };
        let corners = [(10, 10), (80, 10), (10, 150), (80, 150)];
        assert_eq!(
            corners.map(|(x, y)| is_red(x, y)),
            [false, false, true, false]
        );
    }

    #[test]
    fn jumps_lead_to_what_would_have_been_there() {
        for name in ["eclairs.mp4", "morceaux.mp4", "rogne.mp4"] {
            let path = file(name);
            let mut film = film(&path);
            let all = all_pictures(&mut film);
            for to in [1300, 0, 1000, 999, 40, 5000, 700] {
                let to = Duration::from_millis(to);
                film.seek(to).unwrap();
                let seen = film.next(to).unwrap().unwrap();
                let then = all.iter().rfind(|p| p.at <= to).unwrap_or(&all[0]);
                assert_eq!(seen.at, then.at, "{name}, {to:?}");
                assert_eq!(seen.yuv, then.yuv, "{name}, {to:?}");
            }
            let mut tune = tune(&path);
            let all = all_sound(&mut tune);
            for to in [900, 0, 500, 60_000, 1] {
                tune.seek(Duration::from_millis(to as u64)).unwrap();
                let sound = all_sound(&mut tune);
                let then = &all[(to * 96).min(all.len())..];
                let sizes = (sound.len(), then.len());
                assert!(sizes.0.abs_diff(sizes.1) <= 4, "{name}, {to} : {sizes:?}");
                let gaps = sound.iter().zip(then).map(|(a, b)| (a - b).abs());
                let gap = gaps.fold(0.0, f32::max);
                assert!(gap < 0.01, "{name}, {to} : {gap}");
            }
        }
    }

    #[test]
    fn a_film_that_is_late_skips_pictures() {
        let mut film = film(&file("eclairs.mp4"));
        let next = |film: &mut Film, now: u64| {
            let picture = film.next(Duration::from_millis(now)).unwrap().unwrap();
            picture.at.as_millis()
        };
        assert_eq!([next(&mut film, 0), next(&mut film, 0)], [0, 40]);
        assert_eq!(next(&mut film, 130), 120, "the one on the screen by then");
        // It moves in jerks rather than not at all, up to a picture that stands alone.
        assert_eq!(next(&mut film, 900), 360);
        assert_eq!(next(&mut film, 1900), 1360, "there is one at 1120");
        assert_eq!(next(&mut film, 1300), 1400);
    }

    #[test]
    fn sounds_of_many_kinds_are_heard() {
        for (name, lasts, title) in [
            ("notes.mp3", 2.0, true),
            ("notes.m4a", 2.0, true),
            ("notes.ogg", 2.0, true),
            ("notes.opus", 2.0, true),
            ("notes.flac", 0.4, true),
            ("notes.wav", 0.5, false),
        ] {
            let path = file(name);
            let tags = contents(&path).tags;
            if title {
                assert_eq!(tags.title.as_deref(), Some("Deux notes"), "{name}");
                assert_eq!(tags.artist.as_deref(), Some("Personne"), "{name}");
            }
            let mut tune = tune(&path);
            let said = tune.length().unwrap().as_secs_f64();
            assert!(near(said, lasts, 0.05), "{name} : {said}");
            let sound = all_sound(&mut tune);
            let heard = sound.len() as f64 / 2.0 / RATE;
            assert!(near(heard, lasts, 0.05), "{name} : {heard}");
            for (side, hz, other) in [(0, 440.0, 660.0), (1, 660.0, 440.0)] {
                let (own, other) = (loudness(&sound, side, hz), loudness(&sound, side, other));
                assert!(
                    near(own, 0.2, 0.02) && other < 0.02,
                    "{name} : {own}, {other}"
                );
            }
            // After a jump, the same from there.
            let to = lasts / 2.0;
            tune.seek(Duration::from_secs_f64(to)).unwrap();
            let after = all_sound(&mut tune);
            let then = &sound[(to * RATE) as usize * 2..];
            assert!(after.len().abs_diff(then.len()) < 2000, "{name}");
            let gaps = after.iter().zip(then).map(|(a, b)| (a - b).abs());
            assert!(gaps.fold(0.0, f32::max) < 0.03, "{name}");
        }
    }

    #[test]
    fn six_channels_become_two() {
        let sound = all_sound(&mut tune(&file("six-voies.flac")));
        let (front, aside) = (0.2 / 2.414, 0.2 * 0.707 / 2.414);
        for (hz, left, right) in [
            (300.0, front, 0.0),
            (500.0, 0.0, front),
            (700.0, aside, aside),
            (90.0, 0.0, 0.0),
            (1100.0, aside, 0.0),
            (1300.0, 0.0, aside),
        ] {
            let heard = [0, 1].map(|side| loudness(&sound, side, hz));
            let is_right = near(heard[0], left, 0.006) && near(heard[1], right, 0.006);
            assert!(is_right, "{hz} Hz : {heard:?} rather than {left}, {right}");
        }
    }

    #[test]
    fn songs_come_with_their_cover() {
        let tags = contents(&file("pochette.mp3")).tags;
        let cover = tags.cover.unwrap();
        let picture = crate::Picture::decode(&cover, (32, 32), [0; 3]).unwrap();
        assert_eq!((picture.width, picture.height), (32, 32));
        let pixel = &picture.frames[0].rgb[..3];
        assert!(pixel[0] > 200 && pixel[1] < 60, "{pixel:?}");
    }

    #[test]
    fn what_is_not_read_here_is_named() {
        let path = file("eclairs.webm");
        let found = contents(&path);
        assert_eq!(found.film, Some("VP9"));
        let heard = beeps(&all_sound(&mut found.tune.unwrap().unwrap()));
        assert_eq!(heard.len(), 3, "its sound is: {heard:?}");
    }

    /// Whatever a file holds, it is read or refused: no panic, no endless loop.
    #[test]
    fn damaged_files_do_no_harm() {
        let folder = std::env::temp_dir().join(format!("ova-abimes-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % below.max(1)
        };
        for name in [
            "eclairs.mp4",
            "morceaux.mp4",
            "rogne.mp4",
            "notes.mp3",
            "notes.ogg",
        ] {
            let whole = std::fs::read(file(name)).unwrap();
            // Where the tables are, an error matters more.
            let tables = whole
                .windows(4)
                .position(|w| w == b"mdat")
                .unwrap_or(0)
                .max(64);
            for i in 0..60 {
                let mut data = whole.clone();
                match i % 3 {
                    0 => data.truncate(random(whole.len())),
                    1 => (0..=random(6)).for_each(|_| data[random(tables)] = random(256) as u8),
                    _ => (0..=random(30)).for_each(|_| {
                        let at = random(whole.len());
                        data[at] = random(256) as u8;
                    }),
                }
                let path = folder.join(name);
                std::fs::write(&path, &data).unwrap();
                read_through(&path);
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Reads all the files of a folder, and tells what is in them.
    #[test]
    #[ignore = "lit les fichiers du dossier OVA_FILMS"]
    fn real_files() {
        let folder = PathBuf::from(std::env::var_os("OVA_FILMS").unwrap());
        let entries = std::fs::read_dir(folder).unwrap();
        let mut paths: Vec<_> = entries.map(|e| e.unwrap().path()).collect();
        paths.sort();
        for path in paths.iter().filter(|p| p.is_file()) {
            println!("{}", path.display());
            let clock = std::time::Instant::now();
            let opened = match super::open::open(path, &super::outside::Leash::default()) {
                Ok(opened) => opened,
                Err(e) => {
                    println!("  {e}");
                    continue;
                }
            };
            let tags = opened.tags;
            println!(
                "  ouvert en {:.0?}, {:?}, {:?} {:?} {:?}, {:?}",
                clock.elapsed(),
                opened.length,
                tags.title,
                tags.artist,
                tags.cover.map(|c| c.len()),
                opened.missing
            );
            if let Some(mut film) = opened.film {
                let clock = std::time::Instant::now();
                let pictures = all_pictures(&mut *film);
                assert!(pictures.is_sorted_by_key(|p| p.at));
                let each = clock.elapsed() / pictures.len() as u32;
                println!(
                    "  {} images {:?} {:?}, fin {:?}, {each:.1?} chacune, éclairs {:?}",
                    pictures.len(),
                    film.size(),
                    film.colours(),
                    film.end(),
                    flashes(&pictures)
                );
                for to in [2.5, 0.5] {
                    let clock = std::time::Instant::now();
                    let to = Duration::from_secs_f64(to);
                    film.seek(to).unwrap();
                    let at = film.next(to).unwrap().map(|p| p.at);
                    println!("    saut à {to:?} : {at:?} en {:.0?}", clock.elapsed());
                }
            }
            if let Some(mut tune) = opened.music {
                let clock = std::time::Instant::now();
                let sound = all_sound(&mut *tune);
                let hz = [90, 300, 440, 500, 660, 700, 1100, 1300].map(f64::from);
                let notes = [0, 1].map(|side| {
                    let part = &sound[..sound.len().min(96_000)];
                    let loud = hz.map(|hz| (hz, (loudness(part, side, hz) * 1000.0).round()));
                    loud.into_iter()
                        .filter(|(_, l)| *l > 5.0)
                        .collect::<Vec<_>>()
                });
                println!(
                    "  {:.3} s de son en {:.0?}, bips {:?}, {notes:?}",
                    sound.len() as f64 / 2.0 / RATE,
                    clock.elapsed(),
                    beeps(&sound)
                );
                for to in [2.5, 0.5] {
                    let clock = std::time::Instant::now();
                    tune.seek(Duration::from_secs_f64(to)).unwrap();
                    let mut after = Vec::new();
                    while after.len() < 9600 && tune.next(&mut after).unwrap() {}
                    let then = &sound[((to * RATE) as usize * 2).min(sound.len())..];
                    let gaps = after.iter().zip(then).map(|(a, b)| (a - b).abs());
                    let gap = gaps.fold(0.0, f32::max);
                    println!(
                        "    saut à {to} s : écart {gap:.3} en {:.0?}",
                        clock.elapsed()
                    );
                }
            }
        }
    }
}
