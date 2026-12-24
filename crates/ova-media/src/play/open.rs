//! Finds out how to play a file: here if that can be done, with `ffmpeg` otherwise.

use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::time::Duration;

use ova_core::panics::contain;

use super::film::Film;
use super::mp4::Movie;
use super::music::Contents;
use super::outside::{kind_of, Leash, Outside, PROGRAM};
use super::{Music, Pictures, Tags, UNKNOWN};
use crate::MediaError;

/// Pixels of the largest pictures that are decompressed fast enough here. The other
/// program, when it is there, works on several pictures at a time.
const EASY: u32 = 1920 * 1088;

/// A file, ready to be played.
#[derive(Default)]
pub struct Opened {
    /// Its pictures, if it has some that can be shown.
    pub film: Option<Box<dyn Pictures>>,
    /// Its sound, if it has one that can be heard.
    pub music: Option<Box<dyn Music>>,
    /// What it says of itself.
    pub tags: Tags,
    /// How long it lasts, if that is known.
    pub length: Option<Duration>,
    /// What cannot be shown or heard of it, and why.
    pub missing: Option<String>,
    /// Whether that would be possible with `ffmpeg`.
    pub needs_help: bool,
}

/// A film, or a sound.
enum Part<T> {
    /// There is none.
    Absent,
    /// It can be played.
    Ready(T),
    /// It cannot, being compressed with this.
    Refused(&'static str),
}

impl<T> Part<T> {
    fn new(result: Result<T, MediaError>) -> Self {
        match result {
            Ok(part) => Self::Ready(part),
            Err(MediaError::Unsupported(what)) => Self::Refused(what),
            Err(e) => {
                tracing::info!("fichier difficile à lire : {e}");
                Self::Refused(UNKNOWN)
            }
        }
    }

    fn ready(self) -> Option<T> {
        match self {
            Self::Ready(part) => Some(part),
            _ => None,
        }
    }

    fn refused(&self) -> Option<&'static str> {
        match self {
            Self::Refused(what) => Some(what),
            _ => None,
        }
    }
}

/// Open a file to play it. `leash` stops the programs that help.
///
/// # Errors
/// If nothing of it can be shown nor heard. [`MediaError::Unsupported`] if it could be
/// with `ffmpeg`, which is not there.
pub fn open(path: &Path, leash: &Leash) -> Result<Opened, MediaError> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut head = Vec::new();
    file.by_ref().take(600).read_to_end(&mut head)?;
    file.rewind()?;
    let kind = kind_of(&head);

    let mut opened = Opened::default();
    let mut film: Part<Box<dyn Pictures>> = Part::Absent;
    let mut music: Part<Box<dyn Music>> = Part::Absent;
    let mut is_hard = false;
    let mut is_silent = false;
    let mut is_damaged = false;
    let mut known = None;
    if kind == Some("mov") {
        // If its tables make no sense, there may still be a sound.
        let movie = Movie::read(&mut file, len);
        is_damaged = movie.is_err();
        if let Ok(movie) = movie {
            is_hard = movie.is_montage;
            is_silent = movie.sound.is_none();
            known = movie.sound;
            if let Some(track) = movie.film {
                is_hard |= track.size.0.saturating_mul(track.size.1) > EASY;
                film = Part::new(Film::open(file, track).map(|f| Box::new(f) as _));
            }
        }
    }
    // Others wrote what reads all the rest. If this file makes it panic, there may still be
    // a film to see.
    let contents = contain(|| Contents::read(path, known));
    match contents.unwrap_or_else(|why| Err(MediaError::Decode(why))) {
        Ok(contents) => {
            opened.tags = contents.tags;
            if let (Part::Absent, Some(codec)) = (&film, contents.film) {
                film = Part::Refused(codec);
            }
            match contents.tune {
                Ok(None) => {}
                Ok(Some(tune)) => music = Part::Ready(Box::new(tune)),
                Err(e) => music = Part::new(Err(e)),
            }
        }
        Err(e) if !is_silent => music = Part::new(Err(e)),
        Err(_) => {}
    }

    if is_hard || film.refused().or(music.refused()).is_some() {
        match ask_for_help(path, leash, &mut film, &mut music, &mut opened, is_hard) {
            Ok(()) => {}
            Err(MediaError::Unsupported(PROGRAM)) => {
                // Nobody reads what is not there.
                opened.needs_help = !is_damaged && film.refused().or(music.refused()).is_some();
            }
            Err(e) => tracing::info!("ffmpeg n'y arrive pas non plus : {e}"),
        }
    }

    let why = if opened.needs_help {
        "il faut le programme ffmpeg, qui n'est pas installé"
    } else {
        "il est peut-être abîmé"
    };
    opened.missing = match (&film, &music) {
        (Part::Refused(codec), Part::Ready(_)) => Some(format!("Pas d'images ({codec}) : {why}.")),
        (Part::Ready(_), Part::Refused(codec)) => Some(format!("Pas de son ({codec}) : {why}.")),
        _ => None,
    };
    opened.film = film.ready();
    opened.music = music.ready();
    if opened.film.is_none() && opened.music.is_none() {
        return Err(match (opened.needs_help, is_damaged) {
            (true, _) => MediaError::Unsupported(PROGRAM),
            (_, true) => MediaError::Decode("ce fichier est abîmé, ou incomplet".into()),
            _ => {
                let why = "ce fichier n'est ni un son ni une vidéo que l'on sache lire";
                MediaError::Decode(why.into())
            }
        });
    }
    let film = opened.film.as_ref().map(|f| f.end());
    let music = opened.music.as_ref().and_then(|m| m.length());
    let longest = film.max(music).filter(|l| !l.is_zero());
    opened.length = longest.or(opened.length);
    Ok(opened)
}

/// Have `ffmpeg` do what cannot be done here.
fn ask_for_help(
    path: &Path,
    leash: &Leash,
    film: &mut Part<Box<dyn Pictures>>,
    music: &mut Part<Box<dyn Music>>,
    opened: &mut Opened,
    all: bool,
) -> Result<(), MediaError> {
    let found = Outside::look(path, leash)?;
    if found.has_film && (all || !matches!(film, Part::Ready(_))) {
        match found.clone().film(leash) {
            Ok(pictures) => *film = Part::Ready(Box::new(pictures)),
            Err(e) => tracing::info!("ffmpeg ne lit pas ces images : {e}"),
        }
    } else if !found.has_film && film.refused().is_some() {
        *film = Part::Absent;
    }
    if found.has_sound && (all || !matches!(music, Part::Ready(_))) {
        match found.clone().music(leash) {
            Ok(sound) => *music = Part::Ready(Box::new(sound)),
            Err(e) => tracing::info!("ffmpeg ne lit pas ce son : {e}"),
        }
    } else if !found.has_sound && music.refused().is_some() {
        *music = Part::Absent;
    }
    opened.length = found.length;
    opened.tags.title = opened.tags.title.take().or(found.tags.title);
    opened.tags.artist = opened.tags.artist.take().or(found.tags.artist);
    Ok(())
}
